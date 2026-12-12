import QiaoKit
import SwiftUI

private extension EnvironmentValues {
    @Entry var showsNativeLaunchDetails = true
}

struct TaskInspector: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let task: TaskWire
    let snapshot: SnapshotWire

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.openSettings) private var openSettings
    @Environment(\.questionPaneIsActive) private var questionPaneIsActive
    @AppStorage("io.qiao.reduceFlowMotion") private var appReduceMotion = false
    @State private var retryFeedback = ""
    @State private var persistentGuidance = ""
    @State private var reviseChoice: ModelSelectionChoice = .inherit
    @State private var retryChoice: ModelSelectionChoice = .inherit
    @State private var queuedChoice: ModelSelectionChoice = .nativeDefault
    @State private var queuedEffort: ModelSelectionChoice = .inherit
    @State private var isPromptExpanded = false
    @State private var showRawPrompt = false
    @State private var webPreview: WebPreviewSource?

    private var liveWork: LiveTaskWorkSnapshot? {
        store.liveTaskWork[task.id]
    }

    private var checkLogStream: CheckLogStreamState? {
        guard store.backendCapabilities.contains(.checkLog),
              let stream = store.taskCheckLogStreams[task.id],
              stream.availability != .loading else {
            return nil
        }
        return stream
    }

    private var hasAnyDiffOrLog: Bool {
        if store.failedConflictResolutions[task.id] != nil { return true }
        if task.isReviewableGitTask { return true }
        if checkLogStream != nil { return true }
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

    var standardFailureDiagnostic: FriendlyDiagnostic? {
        guard !store.developerMode, task.status == "failed" else { return nil }
        return FriendlyDiagnostics.explain(task.result ?? activeAttempt?.result ?? "")
    }

    var body: some View {
        VStack(spacing: 0) {
            header
                .padding(.horizontal, Space.l)
                .padding(.top, Space.l)
                .padding(.bottom, Space.m)

            Picker("面板", selection: $ui.inspectorTab) {
                ForEach(tabs) { Text($0.rawValue).tag($0) }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .padding(.horizontal, Space.l)
            .padding(.bottom, Space.m)

            Divider()

            ScrollViewReader { scroll in
                let pendingQuestionIDs = snapshot.activePendingQuestions
                    .filter { $0.taskID == task.id }
                    .map(\.id)
                ScrollView {
                    VStack(alignment: .leading, spacing: Space.l) {
                        switch tab {
                        case .overview:
                            overview(scroll: scroll)
                        case .changes:
                            InspectorChangesSection(store: store, ui: ui, task: task)
                        case .history:
                            history
                                .environment(\.showsNativeLaunchDetails, store.developerMode)
                        }
                    }
                    .padding(Space.l)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .id("task-inspector-top")
                }
                .onChange(of: pendingQuestionIDs) { oldIDs, newIDs in
                    guard !oldIDs.isEmpty || !newIDs.isEmpty else { return }
                    DispatchQueue.main.async {
                        scroll.scrollTo("task-inspector-top", anchor: .top)
                    }
                }
            }
        }
        .transaction { transaction in
            if reduceMotion || appReduceMotion {
                transaction.animation = nil
                transaction.disablesAnimations = true
            }
        }
        .findWebPreview(WebPreviewSource(store: store, task: task), available: $webPreview)
        .task(id: task.id) {
            if task.isReviewableGitTask {
                await store.loadReview(taskID: task.id)
            }
            await store.refreshSelectedTaskDetails()
        }
        .onChange(of: activeAttempt, initial: true) { _, attempt in
            let preference = RoleModelPreference.load(for: task.agent)
            if let model = attempt?.requestedModel ?? (attempt?.modelSelected == true ? nil : preference.model) {
                queuedChoice = .specific(model)
            } else {
                queuedChoice = .nativeDefault
            }
            queuedEffort = (attempt?.requestedReasoningEffort ?? preference.effort).map(ModelSelectionChoice.specific) ?? .inherit
        }
    }

    @ViewBuilder
    private var history: some View {
        let attempts = store.taskAttempts[task.id] ?? []
        answeredQuestions
        if !store.developerMode, attempts.contains(where: { $0.status == "failed" }) {
            VStack(alignment: .leading, spacing: 0) {
                ForEach(Array(attempts.reversed())) { attempt in
                    let failed = attempt.status == "failed"
                    let verdict = task.role == "review" ? store.reviewVerdicts.first {
                        $0.taskID == task.id && $0.attempt == attempt.number
                    } : nil
                    AttemptRow(task: task, attempt: failed ? attempt.withoutResult : attempt,
                               isLast: attempt.number == attempts.first?.number, verdict: verdict)
                    if failed {
                        FriendlyErrorCard(diagnostic: FriendlyDiagnostics.explain(attempt.result ?? ""))
                            .padding(.bottom, Space.m)
                    }
                }
            }
        } else {
            InspectorHistorySection(store: store, task: task)
        }
    }

    // MARK: Header

    private var header: some View {
        HStack(alignment: .top, spacing: 12) {
            RoleGlyph(agent: task.agent, size: 38)
            VStack(alignment: .leading, spacing: 4) {
                Text(store.nodeTitle(for: task))
                    .font(.title3.weight(.semibold))
                Text(headerSubtitle)
                    .font(.callout)
                    .foregroundStyle(.secondary)
                HStack(spacing: 8) {
                    if store.isStalledByDriver(task) {
                        Label("执行器已停止", systemImage: "pause.circle.fill")
                            .labelStyle(CompactLabelStyle())
                            .font(.caption.weight(.medium))
                            .foregroundStyle(.orange)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 3)
                            .background(Color.orange.opacity(Tint.fill), in: Capsule())
                    } else {
                        StatusPill(status: task.status)
                    }
                    if task.status == "claimed", !store.isStalledByDriver(task), let since = store.lastChange(for: task.id) {
                        ElapsedBadge(
                            since: since,
                            frozenNow: store.isPreview ? store.events.last.flatMap { TimeFormat.date($0.timestamp) } : nil
                        )
                    } else if store.attemptCount(for: task.id) > 1 {
                        Text("第 \(store.attemptCount(for: task.id)) 次尝试")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
                .padding(.top, 2)
                if let remote = task.remoteWorker {
                    HStack(spacing: 6) {
                        let osIcon = WorkerOS(rawValue: remote.workerOS)?.symbol ?? "server.rack"
                        let osTitle = WorkerOS(rawValue: remote.workerOS)?.title ?? remote.workerOS
                        Label("\(remote.workerName) · \(osTitle)/\(remote.workerArch)", systemImage: osIcon)
                            .labelStyle(CompactLabelStyle())
                            .font(.caption.weight(.medium))
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 3)
                            .background(Palette.well, in: Capsule())
                            .help("远端工作节点 \(remote.workerNodeID) · Job \(remote.hubJobID)")
                        if let receipt = remote.checkReceipt {
                            let passed = receipt.exitCode == 0
                            Label(passed ? "跨端验证通过" : "跨端验证失败 (\(receipt.exitCode))",
                                  systemImage: passed ? "checkmark.seal.fill" : "xmark.seal.fill")
                                .labelStyle(CompactLabelStyle())
                                .font(.caption.weight(.medium))
                                .foregroundStyle(passed ? Color.green : Color.red)
                                .padding(.horizontal, 8)
                                .padding(.vertical, 3)
                                .background((passed ? Color.green : Color.red).opacity(Tint.fill), in: Capsule())
                        }
                    }
                    .padding(.top, 2)
                }
            }
            Spacer(minLength: Space.xs)
            if store.developerMode, task.status == "claimed", runIsLive, let runID = store.selectedRunID {
                Menu {
                    Button("停止此任务", role: .destructive) {
                        let number = activeAttempt?.number
                        Task {
                            guard store.selectedRunID == runID, store.selectedTaskID == task.id,
                                  store.selectedTask?.status == "claimed",
                                  store.taskAttempts[task.id]?.last?.number == number else { return }
                            await store.cancelTask(task.id)
                        }
                    }
                    .disabled(store.isPerformingAction)
                } label: {
                    Label("更多任务操作", systemImage: "ellipsis.circle").labelStyle(.iconOnly)
                }
                .menuStyle(.borderlessButton)
                .menuIndicator(.hidden)
                .fixedSize()
                .help("更多任务操作")
            }
            Button {
                withAnimation(reduceMotion || appReduceMotion ? nil : .snappy(duration: 0.22, extraBounce: 0)) {
                    ui.dismissInspector(in: store)
                }
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: Typo.Size.caption, weight: .semibold))
                    .foregroundStyle(.secondary)
                    .frame(width: 24, height: 24)
                    .background(Palette.well, in: Circle())
            }
            .buttonStyle(.plain)
            .help("关闭面板 (Esc 或点击空白处)")
        }
    }

    // MARK: Overview

    private var answeredQuestions: some View {
        ForEach(store.answeredQuestions(for: task.id)) { card in
            AnsweredQuestionSummaryCard(card: card)
        }
    }

    var headerSubtitle: String {
        if store.developerMode {
            return "\(RoleStyle.name(task.agent)) · \(task.isAGYCodingRole ? "编码 / MCP" : RoleStyle.kind(task.adapterKind)) · #\(task.id)"
        }
        return "\(StandardModeCopy.assistantName(for: task.agent)) · \(StandardModeCopy.stageLabel(for: task))"
    }

    @ViewBuilder
    private func overview(scroll: ScrollViewProxy) -> some View {
        let contract = store.contractPresentation(for: task)
        let contractWarning = contract.hasPathViolation || contract.redUnexpectedlyPassed
        ForEach(snapshot.activePendingQuestions.filter { $0.taskID == task.id }) { card in
            AgentQuestionCard(store: store, card: card, agent: task.agent, presentation: ui.questionPresentation,
                              enablesSubmitShortcut: questionPaneIsActive && ui.inspectorHandlesQuestionShortcut(card, in: store))
        }
        answeredQuestions
        if hasRadarWarning { collisionRadar }
        if contractWarning { ContractLockView(evidence: contract) }
        decisionBanner
        if let verdict = store.currentVerdict(for: task) {
            ReviewVerdictView(record: verdict)
        } else {
            workProgressSection
        }
        followUp
        if let status = store.healStatus, status.isVisible {
            AutoHealStatusView(status: status, tasks: snapshot.tasks)
        }
        codingActivitySection

        if !hasRadarWarning { collisionRadar }
        if !contractWarning { ContractLockView(evidence: contract) }
        if canSelectModel && !isAwaitingModel {
            DisclosureGroup("执行模型") { modelSelectionControls }
                .font(Typo.callout)
                .padding(Space.m)
                .tileSurface(cornerRadius: Radius.card)
        }
        SteeringTakeoverView(store: store, ui: ui, task: task, snapshot: snapshot,
                             attempt: activeAttempt, persistentGuidance: $persistentGuidance) {
            scroll.scrollTo(SteeringTakeoverView.guidanceAnchor, anchor: .top)
        }
        claimRecovery
        if store.developerMode, let path = worktreePath { worktreeRow(path: path) }

        PromptInspectorCard(
            ui: ui,
            task: task,
            snapshot: snapshot,
            isExpanded: $isPromptExpanded,
            showRawPrompt: $showRawPrompt
        )
        revise
    }

    var hasRadarWarning: Bool {
        guard let report = store.collisionReport else { return false }
        return report.unreadableTasks.contains(task.id) || !report.overlaps(for: task.id).isEmpty
    }

    private var collisionRadar: some View {
        CollisionRadarView(store: store, ui: ui, taskID: task.id)
    }

    @ViewBuilder
    private var codingActivitySection: some View {
        if task.isNative,
           store.backendCapabilities.contains(.activity),
           let stream = store.taskActivityStreams[task.id],
           (!stream.events.isEmpty || task.status == "claimed") {
            AgentActivityTimeline(stream: stream, attempt: store.taskAttempts[task.id]?.first { $0.number == stream.attempt },
                                  developerMode: store.developerMode)
                .id("\(task.id)-\(stream.attempt)")
        }
    }

    private var integrationConflict: ConflictPresentation? {
        task.status == "failed" ? store.conflictPresentation(for: task) : nil
    }

    @ViewBuilder
    private var decisionBanner: some View {
        if let conflict = integrationConflict, let runID = store.selectedRunID {
            ConflictResolverView(store: store, ui: ui, runID: runID, task: task, conflict: conflict, canResolve: runIsLive)
                .id(conflict.expectedAttempt)
        } else if let diagnostic = standardFailureDiagnostic {
            if diagnostic.recommendedAction == .openSettings {
                FriendlyErrorCard(diagnostic: diagnostic, action: {
                    ui.requestedSettingsCategory = .agents
                    openSettings()
                })
            } else if runIsLive, [.resumeDriver, .retryTask].contains(diagnostic.recommendedAction) {
                FriendlyErrorCard(diagnostic: diagnostic, action: retryFailedTask, actionKind: .retryTask,
                                  actionDisabled: activeAttempt == nil || store.isPerformingAction)
            } else {
                FriendlyErrorCard(diagnostic: diagnostic)
            }
            if runIsLive {
                DisclosureGroup("重试选项") {
                    VStack(alignment: .leading, spacing: Space.m) { retryControls }
                }
                .font(Typo.callout)
            }
        } else if task.status == "failed" && runIsLive {
            VStack(alignment: .leading, spacing: 12) {
                Callout(tint: .red, symbol: "exclamationmark.triangle.fill") {
                    Text("执行失败")
                        .font(.callout.weight(.semibold))
                    Text(task.result ?? "没有记录原因。")
                        .font(.system(size: Typo.Size.callout, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                        .lineLimit(10)
                }
                retryControls
            }
            .padding(Space.m)
            .tileSurface(cornerRadius: Radius.card)
        } else if canSelectModel && isAwaitingModel {
            VStack(alignment: .leading, spacing: Space.m) {
                Callout(tint: .orange, symbol: "cpu") {
                    Text("等待你选择模型").font(.callout.weight(.semibold))
                    Text("领取任务前需要选定模型。").font(.caption).foregroundStyle(.secondary)
                }
                modelSelectionControls
            }
            .padding(Space.m)
            .tileSurface(cornerRadius: Radius.card)
        }
    }

    @ViewBuilder
    private var retryControls: some View {
        TextField("本次重试反馈（可选）", text: $retryFeedback, axis: .vertical)
            .textFieldStyle(.roundedBorder)
            .lineLimit(1...5)
        if task.isNative { modelCatalogStatus }
        HStack {
            if task.isNative {
                ModelMenu(title: "模型", models: models, selection: $retryChoice, allowInherit: true)
            }
            Spacer()
            Button(retryFeedbackText.isEmpty ? "重试" : "带反馈重试", action: retryFailedTask)
                .buttonStyle(.borderedProminent)
                .disabled(activeAttempt == nil || store.isPerformingAction)
        }
    }

    private func retryFailedTask() {
        guard let runID = store.selectedRunID, let number = activeAttempt?.number else { return }
        let submitted = retryFeedbackText
        Task {
            guard store.selectedRunID == runID, store.selectedTaskID == task.id else { return }
            let accepted = await store.retryTask(task.id, expectedAttempt: number,
                                                 choice: task.isNative ? retryChoice : .inherit,
                                                 feedback: submitted.isEmpty ? nil : submitted)
            if accepted, retryFeedbackText == submitted { retryFeedback = "" }
        }
    }

    private var canSelectModel: Bool {
        task.status == "queued" && task.isNative && runIsLive
    }

    private var modelSelectionControls: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            if let requestedModelLabel {
                Text("该次尝试已选择\(requestedModelLabel)。")
                    .font(.caption).foregroundStyle(.secondary)
            }
            modelCatalogStatus
            ModelMenu(title: "推理深度", models: RoleModelPreference.efforts(for: task.agent),
                      selection: $queuedEffort, allowInherit: true, inheritTitle: "沿用节点设置")
            HStack {
                ModelMenu(title: "模型", models: models, selection: $queuedChoice, allowInherit: false)
                Spacer()
                Button("确认") {
                    guard let runID = store.selectedRunID, let number = activeAttempt?.number else { return }
                    Task {
                        guard store.selectedRunID == runID, store.selectedTaskID == task.id else { return }
                        await store.selectModelForTask(taskID: task.id, expectedAttempt: number, choice: queuedChoice, effort: queuedEffort)
                    }
                }
                .buttonStyle(.borderedProminent)
                .disabled(activeAttempt == nil || store.isPerformingAction || !queuedModelAvailable)
            }
        }
    }

    private var retryFeedbackText: String {
        retryFeedback.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    // MARK: Work Progress / Output

    @ViewBuilder
    private var workProgressSection: some View {
        switch task.status {
        case "claimed":
            claimedLiveWorkView
        case "queued":
            queuedWorkPreview
        case "completed":
            if webPreview != nil {
                WebPreviewButton(store: store, task: task, available: $webPreview)
            }
            completedWorkView
        case "failed" where !store.developerMode:
            if liveWork?.worktreeExists == true || (task.isIntegrator && checkLogStream != nil) {
                DisclosureGroup("查看工作现场与检查日志") { stoppedOrFailedWorkView }
                    .font(Typo.callout)
            }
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
                            .font(.system(size: Typo.Size.caption))
                            .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.plain)
                    .help("刷新实时工作树状态")
                }
            }

            VStack(alignment: .leading, spacing: 12) {
                HStack(spacing: 8) {
                    ProgressView()
                        .controlSize(.small)
                        .scaleEffect(0.8)
                    Text("任务已领取，等待交付")
                        .font(.callout.weight(.medium))
                    Spacer(minLength: 4)
                }

                if let model = requestedModelLabel {
                    Label(model, systemImage: "cpu")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .labelStyle(CompactLabelStyle())
                }

                if task.isNativeCodingRole {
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
                        let noChanges = store.developerMode ? "工作目录中尚未观察到相对基线 \(base) 的改动。" : "还没有文件改动。"
                        Text(liveWork?.worktreeExists == true ? noChanges : "尚未找到本次尝试的工作目录。")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                } else if task.isIntegrator {
                    if let cmd = (store.savedRunConfig?.check ?? store.selectedRun?.checkCommand), !cmd.isEmpty {
                        Text(PipelinePresets.displayCommand(cmd))
                            .font(.system(size: Typo.Size.callout, design: .monospaced))
                            .foregroundStyle(.secondary)
                    }
                    if let stream = checkLogStream {
                        CheckLogStreamContentView(
                            store: store,
                            stream: stream,
                            height: 180,
                            followsTail: true,
                            showsOutcome: false
                        )
                    } else if let log = liveWork?.checkLog, !log.isEmpty {
                        LogBox(text: log, height: 180, followsTail: true)
                    } else {
                        Text("尚未读取到集成测试日志。")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                } else if task.isDesktop {
                    Text("正在等待 \(RoleStyle.name(task.agent)) 通过 Qiao 接单服务回传结果。")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                } else if task.isNative {
                    Text("后台正在运行 \(RoleStyle.name(task.agent))，完成后将在这里显示文本结果。")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                } else if task.isAGYCodingRole {
                    Text("AGY 已领取这次编码任务，等待它通过 finish_code 交付隔离工作树里的改动。")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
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
            .padding(Space.m)
            .tileSurface(cornerRadius: Radius.card)
        }
    }

    @ViewBuilder
    private var claimRecovery: some View {
        if showsClaimRecovery, let runID = store.selectedRunID, let attempt = activeAttempt {
            if let claim = store.reclaimedWorktrees[task.id], claim.task.attempt == attempt.number {
                Button("复制新领取凭据和工作树") {
                    if let data = try? JSONEncoder().encode(claim) {
                        ui.copy(String(decoding: data, as: UTF8.self), feedback: "已复制第 \(attempt.number) 次领取凭据")
                    }
                }
                .help("外部编码代理可在保留的工作树继续，使用新凭据调用 finish_code")
            }
            ClaimRecoveryView(store: store, runID: runID, task: task, attempt: attempt)
                .id(attempt.number)
                .id(runID)
        }
    }

    var showsClaimRecovery: Bool {
        store.developerMode && task.status == "claimed" && runIsLive && store.selectedRunID != nil && activeAttempt != nil
    }

    @ViewBuilder
    private var queuedWorkPreview: some View {
        let parents = parentTasks
        let readiness = store.queuedTaskReadiness.flatMap { $0.id == task.id ? $0 : nil }
        let unfinishedParents = parents.filter { $0.status != "completed" }
        let queuedState = QueuedLocalState(task: task, waitingOnDependencies: snapshot.tasksWaitingOnDependencies, driverHalted: store.isDriverHalted)

        VStack(alignment: .leading, spacing: 10) {
            SectionLabel("当前工作状态")

            VStack(alignment: .leading, spacing: 10) {
                if snapshot.status == "cancelled" {
                    Text("运行已取消。")
                } else if case .cooldown(let wait) = queuedState {
                    Callout(tint: .orange, symbol: "clock.arrow.circlepath") {
                        Text(wait.label).font(.callout.weight(.semibold))
                        Text(wait.details).font(.callout).textSelection(.enabled)
                        if store.isDriverHalted {
                            Text("执行器已停止，恢复后才能继续重试。").font(.callout)
                        }
                    }
                } else if !unfinishedParents.isEmpty {
                    Text("正在等待上游任务完成：")
                        .font(.callout.weight(.medium))
                    VStack(alignment: .leading, spacing: 6) {
                        ForEach(unfinishedParents) { parent in
                            Button {
                                ui.selectAgent(parent.id, in: store)
                            } label: {
                                HStack(spacing: 8) {
                                    RoleGlyph(agent: parent.agent, size: 20)
                                    Text(store.nodeTitle(for: parent))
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
                } else if queuedState == .halted {
                    Label("执行器已停止，恢复后将继续处理此任务。", systemImage: "pause.circle")
                        .font(.callout.weight(.medium))
                        .foregroundStyle(.orange)
                } else if readiness?.awaitingModel ?? isAwaitingModel {
                    Text("等待选择执行模型。")
                } else if readiness?.nextForRole == false && !task.isAGYCodingRole {
                    Text("已进入 \(RoleStyle.name(task.agent)) 的队列，等待轮到此任务。")
                } else if task.isAGYCodingRole, let run = store.selectedRun, runIsLive {
                    Text("已就绪，等待 AGY 领取此编码任务")
                        .font(.callout.weight(.medium))
                    Text("首次使用时将 MCP 配置加入 AGY。随后把本次提示贴到 AGY；它只领取这一个任务，并在 Qiao 指定的隔离工作树里修改代码。")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                    VStack(alignment: .leading, spacing: 6) {
                        if let config = store.agyCodingMCPConfig(for: run) {
                            Button("复制 AGY 编码 MCP 配置") { ui.copy(config, feedback: "已复制 AGY 编码配置") }
                            if let attempt = activeAttempt?.number,
                               let prompt = store.agyCodingPrompt(for: run, task: task, attempt: attempt) {
                                Button("复制本次 AGY 任务提示") { ui.copy(prompt, feedback: "已复制本次 AGY 任务提示") }
                            } else {
                                Text("正在读取尝试编号…").foregroundStyle(.secondary)
                            }
                        } else {
                            Text("此运行未配置工作目录，无法生成 AGY 编码连接。")
                                .foregroundStyle(.secondary)
                        }
                    }
                    .buttonStyle(.link)
                    .font(.caption)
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
                            ui.copy(command, feedback: "已复制 MCP 连接命令")
                        }
                    }
                    .buttonStyle(.link)
                    .font(.caption)
                } else {
                    Text(queuedState?.label ?? "排队等待执行")
                        .font(.callout.weight(.medium))
                    Text(plannedTaskSummary)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .padding(Space.m)
            .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
        }
    }

    @ViewBuilder
    var completedWorkView: some View {
        let parsed = ParsedTaskResult.parse(raw: task.result, agent: task.agent, status: task.status, role: task.role)
        switch parsed {
        case .gitChange(let change):
            VStack(alignment: .leading, spacing: 10) {
                SectionLabel(task.isIntegrator && store.developerMode ? "集成结果与候选提交" : "完成的工作")
                CommitCard(store: store, ui: ui, task: task, change: change, review: store.taskReviews[task.id]) {
                    ui.inspectorTab = .changes
                }
            }
        case .dispatchPlan(let recorded):
            let published = store.dispatchPlans[task.id]
            let plan = published ?? recorded
            let assignments = published?.tasks.sorted { ($0.stage ?? 0) < ($1.stage ?? 0) } ?? recorded.tasks
            VStack(alignment: .leading, spacing: 12) {
                SectionLabel("完成的拆分方案")
                RichText(plan.summary)
                    .font(.callout)
                    .lineSpacing(3)
                    .textSelection(.enabled)
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(Array(assignments.enumerated()), id: \.offset) { index, item in
                        if index > 0 { Divider().padding(.leading, 34) }
                        HStack(alignment: .top, spacing: 12) {
                            RoleGlyph(agent: item.agent, size: 22)
                            VStack(alignment: .leading, spacing: 3) {
                                if published != nil, let stage = item.stage {
                                    HStack {
                                        Text("第 \(stage) 阶段")
                                        if let id = item.id { Text(id) }
                                        if let target = item.taskID {
                                            Button("查看 #\(target)") { ui.selectAgent(target, in: store) }
                                                .buttonStyle(.link)
                                        }
                                    }
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    if let needs = item.needs, !needs.isEmpty {
                                        Text("依赖 " + needs.joined(separator: "、"))
                                            .font(.caption)
                                            .foregroundStyle(.secondary)
                                    }
                                }
                                Text(item.instruction)
                                    .font(.callout)
                                    .textSelection(.enabled)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                        }
                        .padding(.vertical, 9)
                    }
                }
                .padding(.horizontal, Space.m)
                .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
            }
        case .text(let text) where task.role == "report" || task.nodeKey == "report":
            ReportCard(report: ReportPresentation(markdown: text), ui: ui, readerActions: true)
                .id(task.id)
        case .text(let text):
            VStack(alignment: .leading, spacing: 10) {
                MarkdownResultHeader(title: "完成的工作内容", markdown: text, ui: ui)
                MarkdownDocumentView(text)
                    .padding(Space.m)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
            }
        case .none:
            EmptyView()
        }
    }

    @ViewBuilder
    var followUp: some View {
        if snapshot.canContinueConversation == true,
           task.id == snapshot.tasks.filter({ $0.status == "completed" }).map(\.id).max() {
            VStack(alignment: .leading, spacing: Space.s) {
                SectionLabel("继续追问")
                ConversationReplyField(store: store, taskID: task.id, canSend: true)
            }
            .id(task.id)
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
                    } else if liveWork.checkLog == nil && checkLogStream == nil {
                        Text("工作树中未留下未提交的文件改动。")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }

                    if task.isIntegrator, let stream = checkLogStream {
                        CheckLogStreamContentView(
                            store: store,
                            stream: stream,
                            height: 180,
                            followsTail: false,
                            showsOutcome: true
                        )
                    } else if let log = liveWork.checkLog, !log.isEmpty {
                        TestOutcomeRow(outcome: TestOutcome.parse(log))
                        LogBox(text: log, height: 180)
                    }
                }
                .padding(Space.m)
                .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
            } else if task.isIntegrator, let stream = checkLogStream {
                VStack(alignment: .leading, spacing: 10) {
                    CheckLogStreamContentView(
                        store: store,
                        stream: stream,
                        height: 180,
                        followsTail: false,
                        showsOutcome: true
                    )
                }
                .padding(Space.m)
                .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
            }
        }
    }

    // MARK: Revise

    @ViewBuilder
    private var revise: some View {
        if let runID = store.selectedRunID, snapshot.canRevise(task), let expected = store.taskReviews[task.id]?.attempt {
            let feedback = ui.reviseDraft(for: DiffSheetItem(id: task.id, runID: runID))
            let affected = DAGLayoutEngine.affectedDescendants(of: task.id, edges: snapshot.edges)
            let chain = snapshot.tasks.filter { affected.contains($0.id) }

            VStack(alignment: .leading, spacing: 10) {
                SectionLabel("请求修改")
                TextField("哪里需要调整？", text: feedback, axis: .vertical)
                    .lineLimit(3...8)
                    .textFieldStyle(.roundedBorder)
                    .onChange(of: feedback.wrappedValue, initial: true) { _, value in
                        let active = !value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                        ui.revisePreviewTaskID = active ? task.id : nil
                    }
                HStack(spacing: 6) {
                    Text("将重新执行")
                        .foregroundStyle(.secondary)
                    ForEach(chain) { item in
                        HStack(spacing: 4) {
                            RoleGlyph(agent: item.agent, size: 15)
                            Text(store.nodeTitle(for: item))
                        }
                    }
                }
                .font(.caption)
                if task.isNative { modelCatalogStatus }
                HStack {
                    if task.isNative {
                        ModelMenu(title: "模型", models: models, selection: $reviseChoice, allowInherit: true)
                    }
                    Spacer()
                    Button("退回修改") {
                        let submitted = feedback.wrappedValue
                        Task {
                            guard store.selectedRunID == runID, store.selectedTaskID == task.id else { return }
                            do {
                                try await store.reviseCodingTask(
                                    taskID: task.id,
                                    expectedAttempt: expected,
                                    feedback: submitted,
                                    choice: task.isNative ? reviseChoice : .inherit
                                )
                                if feedback.wrappedValue == submitted { feedback.wrappedValue = "" }
                                if store.selectedRunID == runID, ui.revisePreviewTaskID == task.id {
                                    ui.revisePreviewTaskID = nil
                                }
                            } catch {
                                store.bannerErrorMessage = error.localizedDescription
                            }
                        }
                    }
                    .disabled(feedback.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || store.isPerformingAction)
                }
            }
            .padding(Space.m)
            .tileSurface(cornerRadius: Radius.card)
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

    var worktreePath: String? {
        if task.status == "completed",
           case .gitChange(let change) = ParsedTaskResult.parse(raw: task.result, agent: task.agent, status: task.status, role: task.role) {
            return change.worktree
        }
        guard let liveWork, liveWork.taskID == task.id, liveWork.worktreeExists,
              liveWork.attempt == (store.taskAttempts[task.id]?.last?.number ?? 1) else { return nil }
        return liveWork.worktreePath
    }

    private func worktreeRow(path: String) -> some View {
        HStack(spacing: Space.s) {
            Image(systemName: "folder").accessibilityHidden(true)
            Text(verbatim: path.abbreviatingHome)
                .font(Typo.mono)
                .lineLimit(1)
                .truncationMode(.middle)
                .frame(maxWidth: .infinity, alignment: .leading)
                .help(path)
                .accessibilityLabel("工作树路径")
                .accessibilityValue(path)
            Button { Platform.reveal(path) } label: {
                Label("在 Finder 中显示工作树", systemImage: "arrow.up.forward.square")
            }
            .help("在 Finder 中显示工作树")
            Button { ui.copy(path, feedback: "已复制工作区路径") } label: {
                Label("复制路径", systemImage: "doc.on.doc")
            }
            .help("复制完整路径")
            Button { Platform.openTerminal(at: path) } label: {
                Label("在终端中打开工作树", systemImage: "terminal")
            }
            .help("在终端中打开工作树")
        }
        .foregroundStyle(.secondary)
        .labelStyle(.iconOnly)
        .buttonStyle(.borderless)
        .controlSize(.small)
        .padding(Space.m)
        .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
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

}

// MARK: - Supporting Subviews

private extension AttemptWire {
    /// The history row keeps its measurements and verdict. The adjacent card presents the failure text once.
    var withoutResult: AttemptWire {
        AttemptWire(number: number, status: status, requestedModel: requestedModel,
                    requestedReasoningEffort: requestedReasoningEffort, modelSelected: modelSelected,
                    nativeProcess: nativeProcess, usage: usage, startedAtMs: startedAtMs, endedAtMs: endedAtMs,
                    worktree: worktree, conflict: conflict)
    }
}

struct ClaimRecoveryView: View {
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
                if task.isNative && attempt.nativeProcess == nil {
                    Text("本次尝试尚无原生启动记录。后端会保留领取，等待原执行者交付。")
                } else {
                    Text(task.isNative
                         ? "提交后，后端会核对原执行者、原生 CLI 与子进程。有进程存活或身份无法确认时，会保留本次领取。"
                         : "请先核对旧执行者已经停止。回收并重试会重新排队。保留工作树时，外部编码代理可凭新凭据继续。")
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
                    if task.adapterKind == "mcp", task.isCodingRole, attempt.worktree != nil {
                        Button("回收并保留工作树") {
                            Task {
                                guard store.selectedRunID == runID, store.selectedTaskID == task.id,
                                      store.taskAttempts[task.id]?.last == attempt else { return }
                                await store.reclaimKeepingWorktree(taskID: task.id, expectedAttempt: attempt.number)
                            }
                        }
                        .help("替换领取凭据，保留已暂存和未暂存的改动")
                        .disabled(!confirmed || store.isPerformingAction)
                    }
                }
            }
            .fixedSize(horizontal: false, vertical: true)
            .padding(.top, 8)
        }
        .font(.caption)
        .foregroundStyle(.secondary)
    }
}

struct NativeLaunchDetails: View {
    let process: NativeProcessWire
    @Environment(\.showsNativeLaunchDetails) private var showsNativeLaunchDetails

    var body: some View {
        if showsNativeLaunchDetails {
            VStack(alignment: .leading, spacing: 3) {
                Text("启动时 PID · Qiao 工作进程 \(String(process.workerPID)) · 原生 CLI \(String(process.nativePID))")
                Text("工作目录 · \(process.cwd)")
            }
            .font(.caption.monospaced())
            .foregroundStyle(.secondary)
            .textSelection(.enabled)
        }
    }
}

struct ElapsedBadge: View {
    let since: Date
    var frozenNow: Date? = nil

    var body: some View {
        if let frozenNow {
            badgeText(for: frozenNow)
        } else {
            TimelineView(.periodic(from: .now, by: 1.0)) { context in
                badgeText(for: context.date)
            }
        }
    }

    private func badgeText(for referenceDate: Date) -> some View {
        let elapsed = max(0, Int(referenceDate.timeIntervalSince(since)))
        let mins = elapsed / 60
        let secs = elapsed % 60
        return Text(String(format: "%02d:%02d", mins, secs))
            .font(.system(size: Typo.Size.caption, weight: .medium, design: .monospaced))
            .foregroundStyle(.secondary)
    }
}

struct LiveTouchedFileList: View {
    let files: [LiveTouchedFile]

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            ForEach(files.prefix(12)) { file in
                HStack(spacing: 7) {
                    Text(badge(file.kind).text)
                        .font(.system(size: Typo.Size.caption, weight: .bold, design: .monospaced))
                        .foregroundStyle(badge(file.kind).color)
                        .frame(width: 14)
                    Text(file.path)
                        .font(.system(size: Typo.Size.callout, design: .monospaced))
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

struct CommitCard: View {
    let store: WorkbenchStore
    let ui: UIState
    let task: TaskWire
    let change: GitChangeRecord
    let review: ReviewWire?
    let showChanges: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            let stat = DiffStat.parse(change.diffstat)
            if store.developerMode || stat != nil {
                HStack(spacing: 8) {
                    if store.developerMode { CommitChip(commit: change.commit) }
                    if let stat {
                        if store.developerMode { DiffStatLabel(insertions: stat.insertions, deletions: stat.deletions) }
                        Text("\(stat.files) 个文件")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    if store.developerMode {
                        iconButton("doc.on.doc", help: "复制完整提交号") { ui.copy(change.commit, feedback: "已复制完整提交号") }
                    }
                }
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
        .padding(Space.m)
        .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
    }

    private func iconButton(_ symbol: String, help: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: Typo.Size.callout))
                .frame(width: 22, height: 22)
                .contentShape(Rectangle())
        }
        .buttonStyle(.borderless)
        .foregroundStyle(.secondary)
        .help(help)
    }
}

struct ModelMenu: View {
    let title: String
    let models: [String]
    @Binding var selection: ModelSelectionChoice
    let allowInherit: Bool
    var defaultTitle = "CLI 默认"
    var inheritTitle = "沿用上次"
    var fillsWidth = false

    var body: some View {
        Picker(title, selection: $selection) {
            if allowInherit {
                Text(inheritTitle).tag(ModelSelectionChoice.inherit)
            }
            Text(defaultTitle).tag(ModelSelectionChoice.nativeDefault)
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
        .fixedSize(horizontal: !fillsWidth, vertical: true)
    }
}
