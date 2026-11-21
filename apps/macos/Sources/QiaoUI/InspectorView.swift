import QiaoKit
import SwiftUI

struct InspectorView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState

    var body: some View {
        if let task = store.selectedTask, let snapshot = store.snapshot {
            TaskInspector(store: store, ui: ui, task: task, snapshot: snapshot)
                .id(task.id)
                .id(store.selectedRunID)
        } else if let run = store.selectedRun {
            RunInspector(store: store, ui: ui, run: run)
        } else {
            Text("选择一次运行")
                .font(.callout)
                .foregroundStyle(.tertiary)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }
}

// MARK: - Task Inspector

private struct TaskInspector: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let task: TaskWire
    let snapshot: SnapshotWire

    @State private var feedback = ""
    @State private var reviseChoice: ModelSelectionChoice = .inherit
    @State private var retryChoice: ModelSelectionChoice = .inherit
    @State private var queuedChoice: ModelSelectionChoice = .nativeDefault
    @State private var isPromptExpanded = false
    @State private var showRawPrompt = false
    @State private var copiedPrompt = false

    private var liveWork: LiveTaskWorkSnapshot? {
        store.liveTaskWork[task.id]
    }

    private var hasAnyDiffOrLog: Bool {
        if task.isReviewableGitTask { return true }
        if let liveWork {
            return !liveWork.liveDiff.isEmpty || (liveWork.checkLog?.isEmpty == false)
        }
        return false
    }

    private var tabs: [InspectorTab] {
        hasAnyDiffOrLog ? InspectorTab.allCases : [.overview, .history]
    }

    private var tab: InspectorTab {
        tabs.contains(ui.inspectorTab) ? ui.inspectorTab : .overview
    }

    private var runIsLive: Bool {
        snapshot.status != "cancelled" && snapshot.approval == nil
    }

    private var activeAttempt: AttemptWire? {
        guard let last = store.taskAttempts[task.id]?.last, last.status == task.status else { return nil }
        return last
    }

    var body: some View {
        VStack(spacing: 0) {
            header
                .padding(.horizontal, 18)
                .padding(.top, 16)
                .padding(.bottom, 12)

            Picker("面板", selection: $ui.inspectorTab) {
                ForEach(tabs) { Text($0.rawValue).tag($0) }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .padding(.horizontal, 18)
            .padding(.bottom, 12)

            Divider()

            ScrollView {
                VStack(alignment: .leading, spacing: 22) {
                    switch tab {
                    case .overview: overview
                    case .changes: changes
                    case .history: history
                    }
                }
                .padding(18)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .task(id: task.id) {
            if task.isReviewableGitTask {
                await store.loadReview(taskID: task.id)
            }
            await store.refreshLiveWorkSnapshot(for: task)
        }
        .onChange(of: activeAttempt, initial: true) { _, attempt in
            if let model = attempt?.requestedModel {
                queuedChoice = .specific(model)
            } else {
                queuedChoice = .nativeDefault
            }
        }
    }

    // MARK: Header

    private var header: some View {
        HStack(alignment: .top, spacing: 12) {
            RoleGlyph(agent: task.agent, size: 38)
            VStack(alignment: .leading, spacing: 4) {
                Text(NodeNaming.title(for: task))
                    .font(.title3.weight(.semibold))
                Text("\(RoleStyle.name(task.agent)) · \(RoleStyle.kind(task.adapterKind)) · #\(task.id)")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                HStack(spacing: 8) {
                    StatusPill(status: task.status)
                    if task.status == "claimed", let since = store.lastChange(for: task.id) {
                        ElapsedBadge(since: since)
                    } else if store.attemptCount(for: task.id) > 1 {
                        Text("第 \(store.attemptCount(for: task.id)) 次尝试")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
                .padding(.top, 2)
            }
            Spacer(minLength: 4)
            Button {
                withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                    ui.dismissInspector(in: store)
                }
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.secondary)
                    .frame(width: 24, height: 24)
                    .background(Palette.well, in: Circle())
            }
            .buttonStyle(.plain)
            .help("关闭面板 (Esc 或点击空白处)")
        }
    }

    // MARK: Overview

    @ViewBuilder
    private var overview: some View {
        decisionBanner
        workProgressSection
        manualPromptSection
        revise
    }

    /// Actionable decisions that require user intervention right now (retry, model choice, stranded claim).
    @ViewBuilder
    private var decisionBanner: some View {
        if task.status == "failed" && runIsLive {
            VStack(alignment: .leading, spacing: 12) {
                Callout(tint: .red, symbol: "exclamationmark.triangle.fill") {
                    Text("执行失败")
                        .font(.callout.weight(.semibold))
                    Text(task.result ?? "没有记录原因。")
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                        .lineLimit(10)
                }
                if task.isCodingRole { modelCatalogStatus }
                HStack {
                    if task.isCodingRole {
                        ModelMenu(title: "模型", models: models, selection: $retryChoice, allowInherit: true)
                    }
                    Spacer()
                    Button("重试") {
                        guard let runID = store.selectedRunID, let number = activeAttempt?.number else { return }
                        Task {
                            guard store.selectedRunID == runID, store.selectedTaskID == task.id else { return }
                            await store.retryTask(
                                task.id,
                                expectedAttempt: number,
                                choice: task.isCodingRole ? retryChoice : .inherit
                            )
                        }
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(activeAttempt == nil || store.isPerformingAction)
                }
            }
        } else if task.status == "queued" && task.isCodingRole && runIsLive {
            VStack(alignment: .leading, spacing: 12) {
                Callout(tint: .orange, symbol: "cpu") {
                    Text(isAwaitingModel ? "等待你选择模型" : "执行模型")
                        .font(.callout.weight(.semibold))
                    Text(requestedModelLabel.map { "该次尝试已选择\($0)。" }
                         ?? (store.modelPolicy?.requireChoice == true ? "领取任务前需要选定模型。" : "可以在任务被领取前指定本次模型。"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                modelCatalogStatus
                HStack {
                    ModelMenu(title: "模型", models: models, selection: $queuedChoice, allowInherit: false)
                    Spacer()
                    Button("确认") {
                        guard let runID = store.selectedRunID, let number = activeAttempt?.number else { return }
                        Task {
                            guard store.selectedRunID == runID, store.selectedTaskID == task.id else { return }
                            await store.selectModelForTask(taskID: task.id, expectedAttempt: number, choice: queuedChoice)
                        }
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(activeAttempt == nil || store.isPerformingAction || !queuedModelAvailable)
                }
            }
        }
    }

    // MARK: Work Progress / Output (Shown Regardless of Completion)

    @ViewBuilder
    private var workProgressSection: some View {
        switch task.status {
        case "claimed":
            claimedLiveWorkView
        case "queued":
            queuedWorkPreview
        case "completed":
            completedWorkView
        default:
            stoppedOrFailedWorkView
        }
    }

    @ViewBuilder
    private var claimedLiveWorkView: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                SectionLabel("正在进行的工作")
                if task.isCodingRole || task.isIntegrator {
                    Button {
                        Task { await store.refreshSelectedTaskDetails() }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.plain)
                    .help("刷新实时工作树状态")
                }
            }

            VStack(alignment: .leading, spacing: 12) {
                // Live Headline
                HStack(spacing: 8) {
                    ProgressView()
                        .controlSize(.small)
                        .scaleEffect(0.8)
                    Text("任务已领取，等待交付")
                        .font(.callout.weight(.medium))
                    Spacer(minLength: 4)
                    if let wt = liveWork?.worktreePath, liveWork?.worktreeExists == true {
                        worktreeButtons(path: wt)
                    }
                }

                if let model = requestedModelLabel {
                    Label(model, systemImage: "cpu")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .labelStyle(CompactLabelStyle())
                }

                // Role-specific live work details
                if task.isCodingRole {
                    if let liveWork, !liveWork.touchedFiles.isEmpty {
                        Divider().opacity(0.6)
                        Text("已触碰 \(liveWork.touchedFiles.count) 个文件")
                            .font(.caption.weight(.medium))
                            .foregroundStyle(.secondary)
                        LiveTouchedFileList(files: liveWork.touchedFiles)

                        if !liveWork.liveDiff.isEmpty {
                            Button("展开实时代码差异") {
                                ui.inspectorTab = .changes
                            }
                            .buttonStyle(.link)
                            .font(.callout)
                        }
                    } else {
                        let base = snapshot.project?.shortBase ?? "HEAD"
                        Text(liveWork?.worktreeExists == true
                             ? "工作目录中尚未观察到相对基线 \(base) 的改动。"
                             : "尚未找到本次尝试的工作目录。")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                } else if task.isIntegrator {
                    if let cmd = (store.savedRunConfig?.check ?? store.selectedRun?.checkCommand), !cmd.isEmpty {
                        Text(PipelinePresets.displayCommand(cmd))
                            .font(.system(size: 11.5, design: .monospaced))
                            .foregroundStyle(.secondary)
                    }
                    if let log = liveWork?.checkLog, !log.isEmpty {
                        LogBox(text: log, height: 180)
                    } else {
                        Text("尚未读取到集成测试日志。")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                } else {
                    let online = store.sessions.filter { $0.agent == task.agent }
                    Text(online.isEmpty
                         ? "任务已被领取，正在等待外部代理回传结果（当前未检测到在线会话）。"
                         : "\(online.map(\.clientName).joined(separator: "、")) 已领取该任务，正在思考并生成结果…")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .padding(12)
            .tileSurface(cornerRadius: 11)

            if runIsLive, let runID = store.selectedRunID, let attempt = activeAttempt {
                ClaimRecoveryView(store: store, runID: runID, task: task, attempt: attempt)
                    .id(attempt.number)
                    .id(runID)
            }
        }
    }

    @ViewBuilder
    private var queuedWorkPreview: some View {
        let parents = parentTasks
        let unfinishedParents = parents.filter { $0.status != "completed" }

        VStack(alignment: .leading, spacing: 10) {
            SectionLabel("当前工作状态")

            VStack(alignment: .leading, spacing: 10) {
                if !unfinishedParents.isEmpty {
                    Text("正在等待上游任务完成：")
                        .font(.callout.weight(.medium))
                    VStack(alignment: .leading, spacing: 6) {
                        ForEach(parents) { parent in
                            Button {
                                ui.selectAgent(parent.id, in: store)
                            } label: {
                                HStack(spacing: 8) {
                                    RoleGlyph(agent: parent.agent, size: 20)
                                    Text(NodeNaming.title(for: parent))
                                        .font(.callout)
                                        .foregroundStyle(.primary)
                                    Spacer()
                                    StatusPill(status: parent.status)
                                }
                                .padding(.vertical, 3)
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                        }
                    }
                } else if task.adapterKind == "mcp" {
                    let online = store.sessions.filter { $0.agent == task.agent }
                    HStack(spacing: 8) {
                        Circle()
                            .fill(online.isEmpty ? Color.orange : Color.green)
                            .frame(width: 7, height: 7)
                        Text(online.isEmpty ? "就绪，等待 \(RoleStyle.name(task.agent)) 代理连接并领取" : "\(online.map(\.clientName).joined(separator: "、")) 在线，等待领取")
                            .font(.callout.weight(.medium))
                    }
                    Text("在代理会话中调用一次 qiao-work 技能即可开始执行。")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    Button("复制 MCP 连接命令") {
                        if let command = store.mcpCommandString(forRole: task.agent) {
                            Platform.copy(command)
                        }
                    }
                    .buttonStyle(.link)
                    .font(.caption)
                } else {
                    let driverActive = ["running", "starting"].contains(store.driverStatus?.state ?? "idle")
                    Text(driverActive ? "上游已就绪，即将分配隔离工作树开始执行…" : "上游已就绪，启动后台执行器后将立即运行。")
                        .font(.callout.weight(.medium))
                    Text(plannedTaskSummary)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .padding(12)
            .background(Palette.well, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
    }

    @ViewBuilder
    private var completedWorkView: some View {
        let parsed = ParsedTaskResult.parse(raw: task.result, agent: task.agent, status: task.status)
        switch parsed {
        case .gitChange(let change):
            VStack(alignment: .leading, spacing: 10) {
                SectionLabel(task.isIntegrator ? "集成结果与候选提交" : "完成的工作")
                CommitCard(task: task, change: change, review: store.taskReviews[task.id]) {
                    ui.inspectorTab = .changes
                }
            }
        case .dispatchPlan(let plan):
            VStack(alignment: .leading, spacing: 12) {
                SectionLabel("完成的拆分方案")
                RichText(plan.summary)
                    .font(.callout)
                    .lineSpacing(3)
                    .textSelection(.enabled)
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(Array(plan.tasks.enumerated()), id: \.offset) { index, item in
                        if index > 0 { Divider().padding(.leading, 34) }
                        HStack(alignment: .top, spacing: 12) {
                            RoleGlyph(agent: item.agent, size: 22)
                            Text(item.instruction)
                                .font(.callout)
                                .textSelection(.enabled)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        .padding(.vertical, 9)
                    }
                }
                .padding(.horizontal, 12)
                .background(Palette.well, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            }
        case .text(let text):
            VStack(alignment: .leading, spacing: 10) {
                SectionLabel("完成的工作内容")
                RichText(text)
                    .font(.callout)
                    .lineSpacing(3.5)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Palette.well, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            }
        case .none:
            EmptyView()
        }
    }

    @ViewBuilder
    private var stoppedOrFailedWorkView: some View {
        VStack(alignment: .leading, spacing: 10) {
            SectionLabel("工作现场")

            if task.status == "blocked" {
                Callout(tint: .secondary, symbol: "pause.circle") {
                    Text(NodeNaming.humanize(task.result ?? "任务未执行"))
                        .font(.callout.weight(.medium))
                    Text(ParsedTaskInstruction.parse(task.instruction).displaySubtitle)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            if let liveWork, liveWork.worktreeExists {
                VStack(alignment: .leading, spacing: 10) {
                    HStack {
                        Text("保留的工作树现场")
                            .font(.callout.weight(.medium))
                        Spacer()
                        if let wt = liveWork.worktreePath {
                            worktreeButtons(path: wt)
                        }
                    }

                    if !liveWork.touchedFiles.isEmpty {
                        LiveTouchedFileList(files: liveWork.touchedFiles)
                        if !liveWork.liveDiff.isEmpty {
                            Button("查看现场改动差异") {
                                ui.inspectorTab = .changes
                            }
                            .buttonStyle(.link)
                            .font(.callout)
                        }
                    } else if liveWork.checkLog == nil {
                        Text("工作树中未留下未提交的文件改动。")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }

                    if let log = liveWork.checkLog, !log.isEmpty {
                        TestOutcomeRow(outcome: TestOutcome.parse(log))
                        LogBox(text: log, height: 180)
                    }
                }
                .padding(12)
                .background(Palette.well, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            }
        }
    }

    // MARK: Manual Prompt Viewer ("并且可以手动查看他的提示词")

    private var manualPromptSection: some View {
        let prompt = EffectiveAgentPrompt.build(for: task, in: snapshot)
        let shape = RoundedRectangle(cornerRadius: 10, style: .continuous)

        return VStack(alignment: .leading, spacing: 8) {
            SectionLabel("提示词")

            VStack(alignment: .leading, spacing: 0) {
                HStack(spacing: 8) {
                    Button {
                        withAnimation(.snappy(duration: 0.2)) {
                            isPromptExpanded.toggle()
                        }
                    } label: {
                        HStack(spacing: 8) {
                            Image(systemName: "chevron.right")
                                .font(.system(size: 10, weight: .bold))
                                .foregroundStyle(.tertiary)
                                .rotationEffect(.degrees(isPromptExpanded ? 90 : 0))
                            Text(isPromptExpanded ? "收起提示词" : "查看提示词")
                                .font(.callout.weight(.medium))
                                .foregroundStyle(.primary)
                            Text(promptMetaSummary(prompt))
                                .font(.caption)
                                .foregroundStyle(.tertiary)
                                .lineLimit(1)
                            Spacer(minLength: 4)
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)

                    Button {
                        Platform.copy(prompt.rawPrompt)
                        copiedPrompt = true
                        Task {
                            try? await Task.sleep(for: .seconds(1.5))
                            copiedPrompt = false
                        }
                    } label: {
                        Text(copiedPrompt ? "已复制" : "复制")
                            .font(.caption)
                            .foregroundStyle(copiedPrompt ? .green : .secondary)
                    }
                    .buttonStyle(.plain)
                    .help("复制发送给该 Agent 的完整提示词")
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 10)

                if isPromptExpanded {
                    Divider().opacity(0.6)

                    VStack(alignment: .leading, spacing: 14) {
                        HStack {
                            Picker("格式", selection: $showRawPrompt) {
                                Text("分段").tag(false)
                                Text("完整原文").tag(true)
                            }
                            .pickerStyle(.segmented)
                            .labelsHidden()
                            .controlSize(.small)
                            .frame(width: 130)
                            Spacer()
                        }

                        if showRawPrompt {
                            ScrollView([.vertical, .horizontal]) {
                                Text(prompt.rawPrompt)
                                    .font(.system(size: 11.5, design: .monospaced))
                                    .foregroundStyle(.primary)
                                    .textSelection(.enabled)
                                    .fixedSize(horizontal: false, vertical: true)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }
                            .frame(maxHeight: 280)
                            .padding(10)
                            .background(Palette.canvas, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        } else {
                            promptBlock("角色指令", text: prompt.parsed.coreInstruction)

                            if let req = prompt.parsed.userRequest {
                                promptBlock("用户需求", text: req)
                            }

                            if prompt.parsed.isDispatchPlanner, let hint = prompt.parsed.dispatchRangeHint {
                                promptBlock("动态派发契约", text: hint, mono: true)
                            }

                            if !prompt.upstreamInputs.isEmpty {
                                VStack(alignment: .leading, spacing: 6) {
                                    Text("上游传入上下文 (\(prompt.upstreamInputs.count))")
                                        .font(.caption.weight(.medium))
                                        .foregroundStyle(.secondary)
                                    ForEach(prompt.upstreamInputs) { up in
                                        VStack(alignment: .leading, spacing: 3) {
                                            HStack(spacing: 6) {
                                                RoleGlyph(agent: up.agent, size: 16)
                                                Text("#\(up.taskID) \(RoleStyle.name(up.agent))")
                                                    .font(.caption.weight(.medium))
                                                Spacer()
                                                Text(StatusStyle.of(up.status).label)
                                                    .font(.caption2)
                                                    .foregroundStyle(.tertiary)
                                            }
                                            if let delivered = up.deliveredText {
                                                Text(NodeNaming.plain(delivered))
                                                    .font(.caption)
                                                    .foregroundStyle(.secondary)
                                                    .lineLimit(4)
                                                    .textSelection(.enabled)
                                            } else {
                                                Text("（上游尚未产出结果，领取时将自动注入）")
                                                    .font(.caption)
                                                    .foregroundStyle(.tertiary)
                                            }
                                        }
                                        .padding(8)
                                        .background(Palette.canvas, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                                    }
                                }
                            }

                            if !prompt.parsed.feedbacks.isEmpty {
                                VStack(alignment: .leading, spacing: 6) {
                                    Text("返工修改意见")
                                        .font(.caption.weight(.medium))
                                        .foregroundStyle(.secondary)
                                    ForEach(prompt.parsed.feedbacks) { entry in
                                        HStack(alignment: .top, spacing: 8) {
                                            RoundedRectangle(cornerRadius: 1)
                                                .fill(Color.orange)
                                                .frame(width: 2)
                                            VStack(alignment: .leading, spacing: 2) {
                                                Text("第 \(entry.attempt) 次尝试后")
                                                    .font(.caption2)
                                                    .foregroundStyle(.tertiary)
                                                Text(entry.feedback)
                                                    .font(.callout)
                                                    .textSelection(.enabled)
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    .padding(12)
                }
            }
            .background(Palette.well, in: shape)
        }
    }

    private func promptBlock(_ label: String, text: String, mono: Bool = false) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label)
                .font(.caption.weight(.medium))
                .foregroundStyle(.secondary)
            Text(text)
                .font(mono ? .system(size: 11.5, design: .monospaced) : .callout)
                .foregroundStyle(.primary)
                .lineSpacing(2.5)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private func promptMetaSummary(_ prompt: EffectiveAgentPrompt) -> String {
        var tags: [String] = []
        if prompt.parsed.userRequest != nil { tags.append("含需求") }
        if !prompt.upstreamInputs.isEmpty { tags.append("\(prompt.upstreamInputs.count) 项上游") }
        if !prompt.parsed.feedbacks.isEmpty { tags.append("\(prompt.parsed.feedbacks.count) 条批注") }
        return tags.joined(separator: " · ")
    }

    // MARK: Revise

    @ViewBuilder
    private var revise: some View {
        if canRevise, let expected = store.taskReviews[task.id]?.attempt {
            let affected = DAGLayoutEngine.affectedDescendants(of: task.id, edges: snapshot.edges)
            let chain = snapshot.tasks.filter { affected.contains($0.id) }

            VStack(alignment: .leading, spacing: 10) {
                SectionLabel("请求修改")
                TextField("哪里需要调整？", text: $feedback, axis: .vertical)
                    .lineLimit(3...8)
                    .textFieldStyle(.roundedBorder)
                    .onChange(of: feedback) { _, value in
                        let active = !value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                        ui.revisePreviewTaskID = active ? task.id : nil
                    }
                HStack(spacing: 6) {
                    Text("将重新执行")
                        .foregroundStyle(.secondary)
                    ForEach(chain) { item in
                        HStack(spacing: 4) {
                            RoleGlyph(agent: item.agent, size: 15)
                            Text(NodeNaming.title(for: item))
                        }
                    }
                }
                .font(.caption)
                modelCatalogStatus
                HStack {
                    ModelMenu(title: "模型", models: models, selection: $reviseChoice, allowInherit: true)
                    Spacer()
                    Button("退回修改") {
                        guard let runID = store.selectedRunID else { return }
                        Task {
                            guard store.selectedRunID == runID, store.selectedTaskID == task.id else { return }
                            do {
                                try await store.reviseCodingTask(
                                    taskID: task.id,
                                    expectedAttempt: expected,
                                    feedback: feedback,
                                    choice: reviseChoice
                                )
                                feedback = ""
                                ui.revisePreviewTaskID = nil
                            } catch {
                                store.bannerErrorMessage = error.localizedDescription
                            }
                        }
                    }
                    .disabled(feedback.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || store.isPerformingAction)
                }
            }
        }
    }

    // MARK: Changes (Completed Review OR Live Worktree Diff/Log)

    @ViewBuilder
    private var changes: some View {
        if let review = store.taskReviews[task.id] {
            let files = DiffParser.parse(review.diff)
            VStack(alignment: .leading, spacing: 12) {
                HStack(spacing: 8) {
                    Text("\(files.count) 个文件")
                        .font(.callout.weight(.medium))
                    DiffStatLabel(
                        insertions: files.reduce(0) { $0 + $1.added },
                        deletions: files.reduce(0) { $0 + $1.removed }
                    )
                    Spacer()
                    Button {
                        if let runID = store.selectedRunID {
                            ui.diffSheet = DiffSheetItem(id: task.id, runID: runID)
                        }
                    } label: {
                        Label("在窗口中查看", systemImage: "arrow.up.left.and.arrow.down.right")
                    }
                    .buttonStyle(.borderless)
                    .labelStyle(.iconOnly)
                    .help("在窗口中查看完整差异")
                }
                DiffFileList(files: files, wraps: true, lineBudget: 500)
                if review.diffTruncated {
                    Text("差异超过 256 KiB，只显示前半部分。")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }

            if let log = review.checkLog {
                VStack(alignment: .leading, spacing: 10) {
                    SectionLabel("测试日志")
                    TestOutcomeRow(outcome: TestOutcome.parse(log))
                    LogBox(text: log)
                    if review.logTruncated {
                        Text("日志超过 256 KiB，已截断。")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
            }
        } else if let liveWork, (!liveWork.liveDiff.isEmpty || liveWork.checkLog != nil) {
            if !liveWork.liveDiff.isEmpty {
                let files = DiffParser.parse(liveWork.liveDiff)
                VStack(alignment: .leading, spacing: 12) {
                    HStack(spacing: 8) {
                        Text(task.status == "claimed" ? "实时工作树改动 (\(files.count) 个文件)" : "工作树现场差异 (\(files.count) 个文件)")
                            .font(.callout.weight(.medium))
                        Spacer()
                        Button {
                            Task { await store.refreshLiveWorkSnapshot(for: task) }
                        } label: {
                            Image(systemName: "arrow.clockwise")
                        }
                        .buttonStyle(.borderless)
                        .help("刷新实时差异")
                    }
                    DiffFileList(files: files, wraps: true, lineBudget: 500)
                }
            }
            if let log = liveWork.checkLog, !log.isEmpty {
                VStack(alignment: .leading, spacing: 10) {
                    SectionLabel("测试日志")
                    TestOutcomeRow(outcome: TestOutcome.parse(log))
                    LogBox(text: log)
                }
            }
        } else {
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text("正在读取差异与测试记录…")
                    .font(.callout)
                    .foregroundStyle(.secondary)
            }
            .frame(maxWidth: .infinity, alignment: .center)
            .padding(.top, 40)
        }
    }

    // MARK: History

    @ViewBuilder
    private var history: some View {
        let attempts = store.taskAttempts[task.id] ?? []
        if attempts.isEmpty {
            Text("正在读取尝试记录…")
                .font(.callout)
                .foregroundStyle(.secondary)
        } else {
            VStack(alignment: .leading, spacing: 0) {
                ForEach(Array(attempts.reversed().enumerated()), id: \.element.number) { index, attempt in
                    AttemptRow(task: task, attempt: attempt, isLast: index == attempts.count - 1)
                }
            }
        }
    }

    // MARK: Helpers

    private var plannedTaskSummary: String {
        if task.isIntegrator { return "合并全部上游编码候选提交并运行集成校验命令。" }
        return ParsedTaskInstruction.parse(task.instruction).displaySubtitle
    }

    private var requestedModelLabel: String? {
        guard let latest = store.taskAttempts[task.id]?.last else { return nil }
        if let m = latest.requestedModel { return m }
        if latest.modelSelected == true { return "CLI 默认模型" }
        return nil
    }

    private var parentTasks: [TaskWire] {
        let byID = Dictionary(uniqueKeysWithValues: snapshot.tasks.map { ($0.id, $0) })
        return snapshot.edges
            .filter { $0.to == task.id }
            .map(\.from)
            .sorted()
            .compactMap { byID[$0] }
    }

    @ViewBuilder
    private func worktreeButtons(path: String) -> some View {
        HStack(spacing: 4) {
            Button {
                Platform.reveal(path)
            } label: {
                Image(systemName: "folder")
                    .font(.system(size: 11.5))
                    .frame(width: 22, height: 22)
            }
            .buttonStyle(.borderless)
            .foregroundStyle(.secondary)
            .help("在访达中打开工作树")

            Button {
                Platform.openTerminal(at: path)
            } label: {
                Image(systemName: "terminal")
                    .font(.system(size: 11.5))
                    .frame(width: 22, height: 22)
            }
            .buttonStyle(.borderless)
            .foregroundStyle(.secondary)
            .help("在终端中打开工作树")
        }
    }

    private var models: [String] {
        store.modelCatalogs[task.agent]?.models ?? []
    }

    private var queuedModelAvailable: Bool {
        if case .specific(let model) = queuedChoice { return models.contains(model) }
        return true
    }

    private var isAwaitingModel: Bool {
        store.modelPolicy?.awaiting.contains { $0.taskID == task.id } ?? false
    }

    @ViewBuilder
    private var modelCatalogStatus: some View {
        if let error = store.modelCatalogErrors[task.agent] {
            Text(error).font(.caption).foregroundStyle(.red).textSelection(.enabled)
        }
        HStack {
            if let source = store.modelCatalogs[task.agent]?.source {
                Text("目录来源 · \(source)").font(.caption).foregroundStyle(.secondary)
            }
            Button("刷新模型目录") {
                Task { await store.refreshModelCatalog(for: task.agent) }
            }
            .buttonStyle(.link)
            .font(.caption)
        }
    }

    private var canRevise: Bool {
        guard task.isCodingRole, task.status == "completed", runIsLive else { return false }
        let descendants = DAGLayoutEngine.affectedDescendants(of: task.id, edges: snapshot.edges)
        let byID = Dictionary(uniqueKeysWithValues: snapshot.tasks.map { ($0.id, $0) })
        return descendants.contains { byID[$0]?.isIntegrator == true }
            && descendants.allSatisfy { byID[$0]?.status != "claimed" }
    }
}

// MARK: - Supporting Subviews

private struct ClaimRecoveryView: View {
    @Bindable var store: WorkbenchStore
    let runID: UUID
    let task: TaskWire
    let attempt: AttemptWire
    @State private var confirmed = false

    var body: some View {
        DisclosureGroup("回收第 \(attempt.number) 次领取") {
            VStack(alignment: .leading, spacing: 10) {
                if let process = attempt.nativeProcess {
                    NativeLaunchDetails(process: process)
                    if let live = store.liveTaskWork[task.id], live.attempt == attempt.number,
                       live.worktreePath == process.cwd, let head = live.headCommit, !head.isEmpty {
                        Text("工作目录 HEAD · \(head)")
                            .font(.caption.monospaced()).textSelection(.enabled)
                    }
                }
                if task.isCodingRole && attempt.nativeProcess == nil {
                    Text("本次尝试尚无原生启动记录。后端会保留领取，等待原执行者交付。")
                } else {
                    Text(task.isCodingRole
                         ? "提交后，后端会核对原执行者、原生 CLI 与子进程。有进程存活或身份无法确认时，会保留本次领取。"
                         : "请先核对旧执行者已经停止。回收成功后，旧领取凭据失效，任务重新排队。")
                    Toggle("我已核对任务 #\(task.id) 的第 \(attempt.number) 次尝试", isOn: $confirmed)
                        .toggleStyle(.checkbox)
                    Button("回收并重试", role: .destructive) {
                        Task {
                            guard store.selectedRunID == runID, store.selectedTaskID == task.id,
                                  store.taskAttempts[task.id]?.last == attempt else { return }
                            await store.retryTask(task.id, abandonClaim: true, expectedAttempt: attempt.number)
                        }
                    }
                    .disabled(!confirmed || store.isPerformingAction)
                }
            }
            .fixedSize(horizontal: false, vertical: true)
            .padding(.top, 8)
        }
        .font(.caption)
        .foregroundStyle(.secondary)
    }
}

private struct NativeLaunchDetails: View {
    let process: NativeProcessWire

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text("启动时 PID · Qiao 工作进程 \(String(process.workerPID)) · 原生 CLI \(String(process.nativePID))")
            Text("工作目录 · \(process.cwd)")
        }
        .font(.caption.monospaced())
        .foregroundStyle(.secondary)
        .textSelection(.enabled)
    }
}

private struct ElapsedBadge: View {
    let since: Date

    var body: some View {
        TimelineView(.periodic(from: .now, by: 1.0)) { context in
            let elapsed = max(0, Int(context.date.timeIntervalSince(since)))
            let mins = elapsed / 60
            let secs = elapsed % 60
            Text(String(format: "%02d:%02d", mins, secs))
                .font(.system(size: 11, weight: .medium, design: .monospaced))
                .foregroundStyle(.secondary)
        }
    }
}

private struct LiveTouchedFileList: View {
    let files: [LiveTouchedFile]

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            ForEach(files.prefix(12)) { file in
                HStack(spacing: 7) {
                    Text(badge(file.kind).text)
                        .font(.system(size: 10.5, weight: .bold, design: .monospaced))
                        .foregroundStyle(badge(file.kind).color)
                        .frame(width: 14)
                    Text(file.path)
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                    Spacer(minLength: 0)
                }
            }
            if files.count > 12 {
                Text("还有 \(files.count - 12) 个文件…")
                    .font(.caption2)
                    .foregroundStyle(.tertiary)
            }
        }
    }

    private func badge(_ kind: LiveTouchedFile.ChangeKind) -> (text: String, color: Color) {
        switch kind {
        case .added, .untracked: return ("+", .green)
        case .modified: return ("M", .accentColor)
        case .deleted: return ("−", .red)
        case .conflict: return ("!", .orange)
        }
    }
}

private struct CommitCard: View {
    let task: TaskWire
    let change: GitChangeRecord
    let review: ReviewWire?
    let showChanges: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 8) {
                CommitChip(commit: change.commit)
                if let stat = DiffStat.parse(change.diffstat) {
                    DiffStatLabel(insertions: stat.insertions, deletions: stat.deletions)
                    Text("\(stat.files) 个文件")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                iconButton("doc.on.doc", help: "复制完整提交号") { Platform.copy(change.commit) }
                iconButton("folder", help: "在访达中显示工作树") { Platform.reveal(change.worktree) }
                iconButton("terminal", help: "在终端中打开工作树") { Platform.openTerminal(at: change.worktree) }
            }

            if task.isIntegrator {
                if let log = review?.checkLog {
                    TestOutcomeRow(outcome: TestOutcome.parse(log))
                }
            } else if !change.summary.isEmpty {
                RichText(change.summary)
                    .font(.callout)
                    .lineSpacing(3)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }

            Button("查看变更", action: showChanges)
                .buttonStyle(.link)
                .font(.callout)
        }
        .padding(12)
        .background(Palette.well, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }

    private func iconButton(_ symbol: String, help: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 12))
                .frame(width: 22, height: 22)
                .contentShape(Rectangle())
        }
        .buttonStyle(.borderless)
        .foregroundStyle(.secondary)
        .help(help)
    }
}

private struct AttemptRow: View {
    let task: TaskWire
    let attempt: AttemptWire
    let isLast: Bool

    var body: some View {
        let style = StatusStyle.of(attempt.status)
        let parsed = ParsedTaskResult.parse(raw: attempt.result, agent: task.agent, status: attempt.status)
        HStack(alignment: .top, spacing: 12) {
            VStack(spacing: 0) {
                StatusGlyph(status: attempt.status, size: 14)
                    .padding(.top, 1)
                Rectangle()
                    .fill(isLast ? Color.clear : Palette.hairline)
                    .frame(width: 1)
                    .frame(maxHeight: .infinity)
                    .padding(.top, 4)
            }
            VStack(alignment: .leading, spacing: 5) {
                HStack(spacing: 6) {
                    Text("第 \(attempt.number) 次")
                        .font(.callout.weight(.semibold))
                    Text(style.label)
                        .font(.caption)
                        .foregroundStyle(style.tint)
                }
                if let model = attempt.requestedModel {
                    Label(model, systemImage: "cpu")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .labelStyle(CompactLabelStyle())
                } else if attempt.modelSelected == true {
                    Label("CLI 默认模型", systemImage: "cpu")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .labelStyle(CompactLabelStyle())
                }
                if case .gitChange(let change) = parsed {
                    CommitChip(commit: change.commit)
                } else if let brief = parsed.briefSummary {
                    Text(NodeNaming.humanize(brief))
                        .font(.callout)
                        .foregroundStyle(.secondary)
                        .lineLimit(3)
                        .textSelection(.enabled)
                }
                if let process = attempt.nativeProcess {
                    NativeLaunchDetails(process: process)
                }
            }
            .padding(.bottom, 20)
            Spacer(minLength: 0)
        }
        .fixedSize(horizontal: false, vertical: true)
    }
}

struct ModelMenu: View {
    let title: String
    let models: [String]
    @Binding var selection: ModelSelectionChoice
    let allowInherit: Bool

    var body: some View {
        Picker(title, selection: $selection) {
            if allowInherit {
                Text("沿用上次").tag(ModelSelectionChoice.inherit)
            }
            Text("CLI 默认").tag(ModelSelectionChoice.nativeDefault)
            if case .specific(let model) = selection, !models.contains(model) {
                Text("\(model)（已记录）").tag(selection).disabled(true)
            }
            if !models.isEmpty {
                Divider()
                ForEach(models, id: \.self) { model in
                    Text(model).tag(ModelSelectionChoice.specific(model))
                }
            }
        }
        .pickerStyle(.menu)
        .fixedSize()
    }
}

// MARK: - Run Inspector (When Panel Opened Without Selecting a Specific Agent)

private struct RunInspector: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let run: RunRecord

    @State private var copied: String?

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 24) {
                HStack(alignment: .top) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("运行概览")
                            .font(.title3.weight(.semibold))
                        Text("点击流程图中的任一节点可查看它的实时工作与提示词。")
                            .font(.callout)
                            .foregroundStyle(.secondary)
                    }
                    Spacer(minLength: 8)
                    Button {
                        withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                            ui.dismissInspector(in: store)
                        }
                    } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(.secondary)
                            .frame(width: 24, height: 24)
                            .background(Palette.well, in: Circle())
                    }
                    .buttonStyle(.plain)
                    .help("关闭面板 (Esc)")
                }

                Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: 14, verticalSpacing: 9) {
                    if let project = store.snapshot?.project {
                        row("仓库", project.repoName, help: project.root)
                        row("分支", project.displayBranch)
                        row("基线", project.shortBase, mono: true, help: project.base)
                    }
                    if let snapshot = store.snapshot {
                        row("状态", RunStatusStyle.of(status: snapshot.status, approved: snapshot.approval != nil).label)
                    }
                    if let driver = store.driverStatus {
                        row("执行器", driverLabel(driver))
                    }
                    if !run.checkCommand.isEmpty {
                        row("测试命令", PipelinePresets.displayCommand(run.checkCommand), mono: true)
                    }
                    row("工作目录", run.workDirPath.abbreviatingHome, mono: true, help: run.workDirPath)
                }
                .font(.callout)

                HStack(spacing: 8) {
                    Button("显示数据库") { Platform.reveal(run.databasePath) }
                    Button("显示工作目录") { Platform.reveal(run.workDirPath) }
                }
                .controlSize(.small)

                VStack(alignment: .leading, spacing: 10) {
                    SectionLabel("外部代理")
                    if store.sessions.isEmpty {
                        Text("没有代理连接。把 AGY 或其他 MCP 宿主指向这次运行，然后运行 qiao-work 技能。")
                            .font(.callout)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    } else {
                        ForEach(store.sessions) { session in
                            HStack(spacing: 10) {
                                RoleGlyph(agent: session.agent, size: 22)
                                VStack(alignment: .leading, spacing: 1) {
                                    Text(session.clientName)
                                        .font(.callout.weight(.medium))
                                    Text("\(session.agent) · 已连接 \(TimeFormat.relative(Date(timeIntervalSince1970: Double(session.connectedAtMs) / 1000)))")
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                }
                                Spacer()
                                Circle().fill(.green).frame(width: 6, height: 6)
                            }
                        }
                    }
                    HStack(spacing: 8) {
                        Button(copied == "cmd" ? "已复制" : "复制命令") {
                            if let command = store.mcpCommandString(forRole: "agy") {
                                Platform.copy(command)
                                flash("cmd")
                            }
                        }
                        Button(copied == "json" ? "已复制" : "复制 JSON 配置") {
                            if let json = store.mcpServerJSONSnippet(forRole: "agy") {
                                Platform.copy(json)
                                flash("json")
                            }
                        }
                    }
                    .controlSize(.small)
                }

                if let policy = store.modelPolicy, store.snapshot?.status != "cancelled" {
                    VStack(alignment: .leading, spacing: 8) {
                        SectionLabel("模型")
                        Toggle(isOn: Binding(
                            get: { policy.requireChoice },
                            set: { value in Task { await store.setRunModelPolicy(requireChoice: value) } }
                        )) {
                            VStack(alignment: .leading, spacing: 2) {
                                Text("编码前由我选择模型")
                                Text("关闭时使用各 CLI 的默认模型。")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        .toggleStyle(.switch)
                        .controlSize(.small)
                    }
                }
            }
            .padding(18)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func row(_ label: String, _ value: String, mono: Bool = false, help: String? = nil) -> some View {
        GridRow {
            Text(label)
                .foregroundStyle(.secondary)
                .gridColumnAlignment(.trailing)
            Text(value)
                .font(mono ? .system(size: 11.5, design: .monospaced) : .callout)
                .lineLimit(2)
                .truncationMode(.middle)
                .textSelection(.enabled)
                .help(help ?? value)
        }
    }

    private func driverLabel(_ driver: DriverStatusWire) -> String {
        switch driver.state {
        case "running": return driver.pid.map { "运行中 · PID \($0)" } ?? "运行中"
        case "starting": return "正在启动"
        case "idle": return "未启动"
        case "completed": return "已结束"
        case "failed": return "已停止（出错）"
        case "interrupted": return "意外中断"
        case "cancelled": return "已取消"
        case "released": return "前台已释放"
        default: return driver.state
        }
    }

    private func flash(_ key: String) {
        copied = key
        Task {
            try? await Task.sleep(for: .seconds(1.6))
            if copied == key { copied = nil }
        }
    }
}
