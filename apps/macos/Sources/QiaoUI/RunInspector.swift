import QiaoKit
import SwiftUI

extension RunUsageWire {
    var standardSummary: String {
        // The backend includes queued attempts. Only reported attempts confirm an assistant ran.
        let reported = agents.reduce(Decimal.zero) { $0 + Decimal($1.reportedAttempts) }
        guard reported > 0 else { return "AI 助手用量尚未上报" }
        let allReported = agents.allSatisfy { $0.reportedAttempts == $0.attempts }
        let calls = allReported ? "本次共调用 \(reported) 次 AI 助手" : "已有 \(reported) 次 AI 助手调用上报用量"
        let counts = agents.flatMap { [$0.tokens.inputTokens, $0.tokens.outputTokens].compactMap { $0 } }
        guard !counts.isEmpty else { return "\(calls) · token 数量未知" }

        // Cache reads and writes are already included in input tokens.
        let total = counts.reduce(Decimal.zero) { $0 + Decimal($1) }
        let formatted = total.formatted(.number.notation(.compactName).locale(Locale(identifier: "en_US_POSIX")))
        let complete = agents.allSatisfy { agent in
            guard agent.tokens.inputTokens != nil, agent.tokens.outputTokens != nil else { return false }
            guard let coverage = agent.fieldAttempts else { return agent.attempts == 1 && agent.reportedAttempts == 1 }
            return coverage.inputTokens == agent.attempts && coverage.outputTokens == agent.attempts
        }
        let prefix = complete ? "约" : "已上报约"
        return "\(calls) · \(prefix) \(formatted) tokens"
    }
}

struct RerunDestination: Equatable {
    let store: WorkbenchStore
    let ui: UIState
    let opensMainWindow: Bool

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.store === rhs.store && lhs.ui === rhs.ui && lhs.opensMainWindow == rhs.opensMainWindow
    }
}

extension EnvironmentValues {
    @Entry var rerunDestination: RerunDestination?
}

extension View {
    public func rerunDestination(store: WorkbenchStore, ui: UIState, opensMainWindow: Bool = false) -> some View {
        environment(\.rerunDestination, RerunDestination(store: store, ui: ui, opensMainWindow: opensMainWindow))
    }
}

struct RunInspector: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let run: RunRecord
    @Environment(\.rerunDestination) private var rerunDestination
    @Environment(\.openWindow) private var openWindow
    @Environment(\.openSettings) private var openSettings

    @State private var copied: String?
    @State private var evidence: ReviewCandidate?
    @State private var showsUsageDetails = false
    @State private var isDriverLogExpanded = false
    @State private var didAutoExpandLog = false

    var standardDriverDiagnostic: FriendlyDiagnostic? {
        guard !store.developerMode, let driver = store.driverStatus else { return nil }
        if let error = driver.error, !error.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return FriendlyDiagnostics.explain(error)
        }
        guard ["failed", "interrupted"].contains(driver.state) else { return nil }
        return FriendlyDiagnostic(category: .unknown, title: "后台运行已中断", explanation: "Qiao 没有收到具体的停止原因。",
                                  suggestion: "请查看运行状态，再继续未完成的工作。", recommendedAction: .resumeDriver,
                                  technicalDetails: "")
    }

    var canResumeDriver: Bool {
        guard store.savedRunConfig != nil, let driver = store.driverStatus else { return false }
        return store.snapshot?.hasResumableLocalQueue == true || ["failed", "interrupted"].contains(driver.state)
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Space.m) {
                HStack(alignment: .top) {
                    VStack(alignment: .leading, spacing: Space.xs) {
                        Text("运行概览")
                            .font(Typo.title)
                        Text("点击流程图中的任一节点可查看它的实时工作与提示词。")
                            .font(Typo.callout)
                            .foregroundStyle(.secondary)
                    }
                    Spacer(minLength: Space.s)
                    Button {
                        withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                            ui.dismissInspector(in: store)
                        }
                    } label: {
                        Image(systemName: "xmark")
                            .font(Typo.caption.weight(.semibold))
                            .foregroundStyle(.secondary)
                            .frame(width: 24, height: 24)
                            .background(Palette.well, in: Circle())
                    }
                    .buttonStyle(.plain)
                    .help("关闭面板 (Esc)")
                }

                if let snapshot = store.snapshot, let message = store.driverStatus?.retryBanner(for: snapshot) {
                    Callout(tint: .orange, symbol: "clock.arrow.circlepath") {
                        Text(message).font(.callout).fixedSize(horizontal: false, vertical: true)
                    }
                }

                if let diagnostic = standardDriverDiagnostic {
                    if diagnostic.recommendedAction == .openSettings {
                        FriendlyErrorCard(diagnostic: diagnostic, action: {
                            ui.requestedSettingsCategory = .agents
                            openSettings()
                        })
                        if canResumeDriver {
                            Button("恢复运行") { Task { await store.resumeDriver() } }
                                .disabled(store.isPerformingAction)
                        }
                    } else {
                        FriendlyErrorCard(diagnostic: diagnostic,
                                          action: canResumeDriver ? { Task { await store.resumeDriver() } } : nil,
                                          actionKind: .resumeDriver, actionDisabled: store.isPerformingAction)
                    }
                } else if store.developerMode, let driver = store.driverStatus,
                   let errorText = driver.error?.trimmingCharacters(in: .whitespacesAndNewlines),
                   !errorText.isEmpty {
                    Callout(tint: .red, symbol: "exclamationmark.octagon.fill") {
                        HStack {
                            Text("后台执行器异常停止")
                                .font(.callout.weight(.semibold))
                            Spacer()
                            Button(copied == "drv-err" ? "已复制" : "复制") {
                                Platform.copy(errorText)
                                flash("drv-err")
                            }
                            .buttonStyle(.link)
                            .font(.caption)
                        }
                        Text(errorText)
                            .font(.system(size: 12, design: .monospaced))
                            .foregroundStyle(.primary)
                            .textSelection(.enabled)
                            .fixedSize(horizontal: false, vertical: true)
                        if driver.state == "failed", store.savedRunConfig != nil, store.snapshot?.hasResumableLocalQueue == true {
                            Button("恢复") { Task { await store.resumeDriver() } }
                                .disabled(store.isPerformingAction)
                        }
                    }
                }

                metadataSection

                CollisionRadarView(store: store, ui: ui)

                if let driver = store.driverStatus, !driver.log.isEmpty {
                    driverLogSection(driver: driver)
                }

                if store.backendCapabilities.contains(.usage),
                   let usage = store.effectiveRunUsage,
                   !usage.agents.isEmpty {
                    runUsageSection(usage: usage)
                }

                if store.developerMode,
                   let role = store.snapshot?.tasks.first(where: { $0.adapterKind == "mcp" })?.agent ?? store.sessions.first?.agent {
                    inspectorCard {
                        SectionLabel("外部代理")
                        if store.sessions.isEmpty {
                            Text("没有代理连接。把 MCP 宿主指向这次运行，然后运行 qiao-work 技能。")
                                .font(Typo.callout)
                                .foregroundStyle(.secondary)
                                .fixedSize(horizontal: false, vertical: true)
                        } else {
                            ForEach(store.sessions) { session in
                                HStack(spacing: Space.s) {
                                    RoleGlyph(agent: session.agent, size: 22)
                                    VStack(alignment: .leading, spacing: 1) {
                                        Text(session.clientName)
                                            .font(Typo.callout.weight(.medium))
                                        let referenceNow = store.isPreview
                                            ? Date(timeIntervalSince1970: Double(session.lastSeenMs) / 1000)
                                            : Date()
                                        Text("\(session.agent) · 已连接 \(TimeFormat.relative(Date(timeIntervalSince1970: Double(session.connectedAtMs) / 1000), now: referenceNow))")
                                            .font(Typo.caption)
                                            .foregroundStyle(.secondary)
                                    }
                                    Spacer()
                                    Circle().fill(.green).frame(width: 6, height: 6)
                                }
                            }
                        }
                        HStack(spacing: Space.s) {
                            Button(copied == "cmd" ? "已复制" : "复制命令") {
                                if let command = store.mcpCommandString(forRole: role) {
                                    Platform.copy(command)
                                    flash("cmd")
                                }
                            }
                            Button(copied == "json" ? "已复制" : "复制 JSON 配置") {
                                if let json = store.mcpServerJSONSnippet(forRole: role) {
                                    Platform.copy(json)
                                    flash("json")
                                }
                            }
                        }
                        .controlSize(.small)
                    }
                }

                if let policy = store.modelPolicy, store.snapshot?.status != "cancelled" {
                    inspectorCard {
                        SectionLabel("模型")
                        Toggle(isOn: Binding(
                            get: { policy.requireChoice },
                            set: { value in Task { await store.setRunModelPolicy(requireChoice: value) } }
                        )) {
                            VStack(alignment: .leading, spacing: Space.xs) {
                                Text("执行前由我选择模型")
                                    .font(Typo.body)
                                Text("关闭时使用各 CLI 的默认模型。")
                                    .font(Typo.caption)
                                    .foregroundStyle(.secondary)
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                        }
                        .toggleStyle(.switch)
                        .controlSize(.small)
                    }
                }

                if let snapshot = store.snapshot, !snapshot.tasks.isEmpty {
                    inspectorCard {
                        SectionLabel(store.developerMode ? "管线复用" : "复用此工作流")
                        ViewThatFits(in: .horizontal) {
                            HStack(alignment: .firstTextBaseline, spacing: Space.s) { workflowActions }
                            VStack(alignment: .leading, spacing: Space.s) { workflowActions }
                        }
                        .controlSize(.small)
                        Text(store.developerMode
                             ? "将本次运行的任务图拓扑与通用指令提取为可编辑模板。"
                             : "保存这次运行的步骤和指令，下次可以直接使用。")
                            .font(Typo.caption)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
            }
            .padding(.horizontal, Space.l)
            .padding(.top, Space.l)
            .padding(.bottom, Space.xxl)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .sheet(item: $evidence) {
            EvidencePRSheet(store: store, candidate: $0, initialBranch: store.snapshot?.approval?.targetBranch ?? "")
        }
        .onAppear {
            autoExpandDriverLogIfNeeded()
            store.isShowingRunOverviewLog = isDriverLogExpanded
        }
        .onDisappear {
            store.isShowingRunOverviewLog = false
        }
        .onChange(of: store.driverStatus?.state) { _, _ in
            autoExpandDriverLogIfNeeded()
        }
        .onChange(of: store.developerMode) { _, developerMode in
            if developerMode {
                autoExpandDriverLogIfNeeded()
            } else {
                isDriverLogExpanded = false
                didAutoExpandLog = false
            }
        }
        .task(id: store.driverStatus?.log) {
            if isDriverLogExpanded {
                await store.refreshDriverLogTail(force: true)
            }
        }
    }

    private func inspectorCard(@ViewBuilder _ content: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: Space.s, content: content)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, Space.m)
            .padding(.vertical, Space.s)
            .tileSurface(cornerRadius: Radius.card)
    }

    private var metadataSection: some View {
        inspectorCard {
            Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: Space.m, verticalSpacing: Space.s) {
                if let project = store.snapshot?.project {
                    row(project.workspaceKind == .folder ? "普通文件夹" : "仓库", project.repoName, help: project.root)
                    if project.workspaceKind == .git && store.developerMode {
                        row("分支", project.displayBranch)
                        row("基线", project.shortBase, mono: true, help: project.base)
                    }
                }
                if let snapshot = store.snapshot {
                    let status = store.developerMode
                        ? RunStatusStyle.of(status: snapshot.status, approved: snapshot.approval != nil).label
                        : snapshot.standardStatusLabel(events: store.events)
                    row("状态", store.isDriverHalted ? "已中断（执行器停止）" : status)
                }
                if let driver = store.driverStatus {
                    row("执行器", driverLabel(driver))
                }
                if store.developerMode {
                    if !run.checkCommand.isEmpty {
                        row("测试命令", PipelinePresets.displayCommand(run.checkCommand), mono: true)
                    }
                    row("工作目录", run.workDirPath.abbreviatingHome, mono: true, help: run.workDirPath)
                }
            }
            .font(Typo.callout)

            FlowLayout(spacing: Space.s) {
                if store.developerMode {
                    Button("显示数据库") { Platform.reveal(run.databasePath) }
                    Button("显示工作目录") { Platform.reveal(run.workDirPath) }
                } else if let path = run.projectPath {
                    Button("查看项目文件夹") { Platform.reveal(path) }
                }
                if let url = run.pullRequestURL { Link("查看草稿 PR", destination: url) }
                if store.developerMode, let candidate = ReviewCandidate(approvedBranchIn: store), store.backendCapabilities.contains(.prDraft) {
                    Button("证据链 PR 预览…") { evidence = candidate }
                }
            }
            .controlSize(.small)
        }
    }

    @ViewBuilder
    private var workflowActions: some View {
        Button {
            if rerunDestination?.opensMainWindow == true { openWindow(id: "main") }
            (rerunDestination?.ui ?? ui).openRerun(run, in: rerunDestination?.store ?? store)
        } label: {
            Label("以此运行为起点新建…", systemImage: "plus.square.on.square")
        }
        Button {
            ui.openTemplateExtractor(for: run, in: store)
        } label: {
            Label(store.developerMode ? "存为管线模板…" : "存为\(StandardModeCopy.workflowTemplate)…",
                  systemImage: "point.3.connected.trianglepath.dotted")
        }
    }

    private func autoExpandDriverLogIfNeeded() {
        guard store.developerMode, !didAutoExpandLog,
              let state = store.driverStatus?.state,
              ["failed", "interrupted"].contains(state) else { return }
        didAutoExpandLog = true
        isDriverLogExpanded = true
        store.isShowingRunOverviewLog = true
    }

    @ViewBuilder
    private func runUsageSection(usage: RunUsageWire) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            SectionLabel("用量")
            if store.developerMode {
                usageDetails(usage)
            } else {
                Text(usage.standardSummary).font(.callout)
                DisclosureGroup("查看用量明细", isExpanded: $showsUsageDetails) {
                    usageDetails(usage)
                    if showsUsageDetails, let snapshot = store.snapshot {
                        let tasks = snapshot.tasks.filter(\.isNative)
                        VStack(alignment: .leading, spacing: Space.s) {
                            ForEach(tasks) { task in
                                ForEach(store.taskAttempts[task.id] ?? [], id: \.number) { attempt in
                                    if let tokens = attempt.usage, tokens.hasAnyReportedField {
                                        Text("\(store.nodeTitle(for: task)) · 第 \(attempt.number) 次 · \(UsageFormatter.attemptSummary(tokens))")
                                            .font(Typo.caption)
                                            .foregroundStyle(.secondary)
                                    }
                                }
                            }
                        }
                        .task(id: snapshot.cursor) {
                            for task in tasks {
                                guard !Task.isCancelled, store.selectedRunID == run.id else { return }
                                await store.loadActivityAttempts(taskID: task.id)
                            }
                        }
                    }
                }
                .font(.callout)
            }
        }
    }

    private func usageDetails(_ usage: RunUsageWire) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(Array(usage.agents.enumerated()), id: \.element.agent) { index, agent in
                if index > 0 {
                    Divider().padding(.leading, 34)
                }
                let inputFormatted = UsageFormatter.formatFieldWithCoverage(
                    value: agent.tokens.inputTokens,
                    coveredAttempts: agent.fieldAttempts?.inputTokens,
                    totalAttempts: agent.attempts
                )
                let outputFormatted = UsageFormatter.formatFieldWithCoverage(
                    value: agent.tokens.outputTokens,
                    coveredAttempts: agent.fieldAttempts?.outputTokens,
                    totalAttempts: agent.attempts
                )
                VStack(alignment: .leading, spacing: 5) {
                    HStack(spacing: 10) {
                        RoleGlyph(agent: agent.agent, size: 22)
                        Text(RoleStyle.name(agent.agent))
                            .font(.callout.weight(.medium))
                        Spacer()
                        Text("\(agent.reportedAttempts)/\(agent.attempts) 次上报")
                            .font(.caption)
                            .monospacedDigit()
                            .foregroundStyle(.secondary)
                    }
                    HStack(spacing: 12) {
                        Text("输入 \(inputFormatted)")
                        Text("输出 \(outputFormatted)")
                    }
                    .font(.system(size: 12, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .padding(.leading, 32)

                    if agent.tokens.cacheReadTokens != nil || agent.tokens.cacheWriteTokens != nil {
                        Text("缓存读 \(UsageFormatter.formatCount(agent.tokens.cacheReadTokens)) · 写 \(UsageFormatter.formatCount(agent.tokens.cacheWriteTokens))（已含于输入）")
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(.tertiary)
                            .padding(.leading, 32)
                    }
                }
                .padding(.vertical, 9)
                .help(UsageFormatter.cacheBreakdownTooltip(agent.tokens))
            }
        }
        .padding(.horizontal, 12)
        .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
    }

    @ViewBuilder
    private func driverLogSection(driver: DriverStatusWire) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            DisclosureGroup(isExpanded: $isDriverLogExpanded) {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 8) {
                        if let tail = store.driverLogTail {
                            if tail.isTruncated {
                                Text("仅显示末尾 128 KiB")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            } else if let updated = tail.updatedAt {
                                Text("更新于 \(TimeFormat.clock(updated))")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        Spacer()
                        Button {
                            Task { await store.refreshDriverLogTail(force: true) }
                        } label: {
                            Label("刷新", systemImage: "arrow.clockwise")
                        }
                        .buttonStyle(.borderless)
                        .font(.caption)
                        .help("刷新执行器日志")

                        Button("在访达中定位日志") {
                            Platform.reveal(driver.log)
                        }
                        .buttonStyle(.link)
                        .font(.caption)
                    }
                    .padding(.top, 6)

                    LogBox(
                        text: store.driverLogTail?.content ?? "",
                        height: 220,
                        followsTail: driver.state == "running"
                    )
                }
            } label: {
                HStack(spacing: 6) {
                    Text("执行器日志")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(.secondary)
                    if ["failed", "interrupted"].contains(driver.state) {
                        Circle()
                            .fill(driver.state == "failed" ? Color.red : Color.orange)
                            .frame(width: 6, height: 6)
                    }
                }
            }
        }
        .onChange(of: isDriverLogExpanded) { _, expanded in
            store.isShowingRunOverviewLog = expanded
            if expanded {
                Task { await store.refreshDriverLogTail(force: true) }
            }
        }
    }

    private func row(_ label: String, _ value: String, mono: Bool = false, help: String? = nil) -> some View {
        GridRow {
            Text(label)
                .foregroundStyle(.secondary)
                .gridColumnAlignment(.trailing)
            Text(value)
                .font(mono ? .system(size: Typo.Size.callout, design: .monospaced) : Typo.callout)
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
