import AppKit
import QiaoKit
import SwiftUI

struct HomeLaunchDraft {
    var request = ""
    private(set) var projectPath: String?
    private(set) var suggestion = RepositoryCheckSuggestion()
    var checkMode: CheckMode = .auto
    var checkCommand = ""
    var dispatch = DispatchWire.autoDefaults

    @MainActor mutating func selectProject(_ path: String, in store: WorkbenchStore) {
        projectPath = path
        suggestion = store.checkSuggestion(forProjectPath: path)
        checkCommand = suggestion.command
        checkMode = .auto
    }

    fileprivate var project: String? { projectPath.flatMap { $0.isEmpty ? nil : $0 } }
    private var arguments: [String] { project == nil ? [] : checkMode.arguments(checkCommand) }
    var launchIssue: String? {
        if request.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return "先描述你要完成的事情。" }
        if project != nil && dispatch.agents.isEmpty { return "请在派发设置中至少选择一个编码助手。" }
        if project != nil && checkMode.commandIsMissing(checkCommand) {
            return "请填写自定义命令，或选择自动检查。"
        }
        return nil
    }

    @MainActor func launch(in store: WorkbenchStore) async throws {
        if let launchIssue { throw QiaoAPIError(code: "incomplete_draft", message: launchIssue) }
        try await store.createAutoOrchestratedRun(title: "", request: request, projectPath: project,
                                                 dispatch: dispatch.overrideForAutoRun(hasProject: project != nil),
                                                 checkCommand: arguments, checkMode: checkMode, autoStartDriver: true)
    }

    @MainActor func customize(in ui: UIState) {
        ui.openComposer(forProjectPath: project, initialRequest: request, initialMode: "custom",
                        initialCheck: checkMode == .custom ? arguments : nil, checkMode: checkMode)
    }
}

/// Qiao Homepage: quick goal launcher + automatic read-only discovery of existing local
/// Codex, Claude Code, and Antigravity (AGY) projects & sessions.
struct HomeDashboardView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    @Environment(\.openSettings) private var openSettings
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @AppStorage("io.qiao.reduceFlowMotion") private var appReduceMotion = false

    @State private var draft = HomeLaunchDraft()
    @State private var hasCustomizedDispatch = false
    @State private var showsAdvancedVerification = false
    @State private var isLaunching = false
    @State private var launchError: String?
    @State private var agentFilter: String = "all"
    @State private var expandedProjects: Set<String> = []
    @State private var showROI = false
    private enum LaunchField: Hashable { case request, check }
    @FocusState private var focusedField: LaunchField?

    private var availableProjectPaths: [String] {
        var seen = Set<String>()
        var result: [String] = []
        for ext in store.externalAgentProjects {
            if seen.insert(ext.projectPath).inserted {
                result.append(ext.projectPath)
            }
        }
        for run in store.runs {
            if let p = run.projectPath, !p.isEmpty, seen.insert(p).inserted {
                result.append(p)
            }
        }
        return result
    }

    private var filteredExternalProjects: [ExternalAgentProject] {
        guard agentFilter != "all" else { return store.externalAgentProjects }
        return store.externalAgentProjects.compactMap { proj in
            let matching = proj.sessions.filter { $0.agent == agentFilter }
            guard !matching.isEmpty else { return nil }
            return ExternalAgentProject(
                projectPath: proj.projectPath,
                projectName: proj.projectName,
                agents: proj.agents,
                latestBranch: proj.latestBranch,
                lastActiveAt: matching[0].updatedAt,
                sessions: matching,
                localQiaoDatabasePath: proj.localQiaoDatabasePath
            )
        }
    }

    private var totalSessionCount: Int {
        store.externalAgentProjects.reduce(0) { $0 + $1.sessions.count }
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 28) {
                environmentBar
                heroHeader
                quickLaunchCard
                externalSessionsSection
            }
            .padding(.horizontal, 36)
            .padding(.top, 30)
            .padding(.bottom, 48)
            .frame(maxWidth: 1020, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
        .background(Palette.canvas)
        .sheet(isPresented: $showROI) {
            if let project = draft.project { ROIDashboardView(store: store, project: project) }
        }
        .onAppear {
            if !store.isPreview && !hasCustomizedDispatch {
                draft.dispatch.agents = AgentEnablementConfiguration.load().defaultDispatchAgents()
            }
            if store.developerMode, draft.projectPath == nil, let first = availableProjectPaths.first {
                draft.selectProject(first, in: store)
            }
        }
        .onReceive(NotificationCenter.default.publisher(for: AgentEnablementConfiguration.didChangeNotification)) { _ in
            if !store.isPreview && !hasCustomizedDispatch {
                draft.dispatch.agents = AgentEnablementConfiguration.load().defaultDispatchAgents()
            }
        }
        .onChange(of: store.externalAgentProjects) { _, updated in
            if store.developerMode, draft.projectPath == nil, let first = updated.first?.projectPath {
                draft.selectProject(first, in: store)
            }
        }
        .onChange(of: draft.projectPath) {
            launchError = nil
        }
        .onChange(of: draft.request) {
            if launchError != nil { launchError = nil }
        }
    }

    struct EnvironmentStatusItem: Identifiable, Equatable {
        let id: String
        let name: String
        let status: String
        let ready: Bool
        let category: QiaoSettingsCategory
    }

    static func environmentStatuses(for store: WorkbenchStore) -> [EnvironmentStatusItem] {
        let inventory = store.isPreview ? store.inventory : (store.environmentInventory ?? store.inventory)
        var items: [EnvironmentStatusItem] = [
            EnvironmentStatusItem(
                id: "qiao",
                name: "qiao",
                status: store.resolvedExecutableURL == nil ? "未找到" : (store.backendVersion == nil ? "待检测" : "可用"),
                ready: store.backendVersion != nil,
                category: .general
            )
        ]

        for role in ["agy-cli", "claude", "codex"] {
            let tool = inventory?.agents.first { $0.id == role }
            let found = store.discoveredTools.first { $0.id == role }
            let ready = tool?.executable != nil || found?.executable != nil
            let status = ready ? "可用" : (tool == nil && found == nil ? "待检测" : "未找到")
            items.append(
                EnvironmentStatusItem(
                    id: role,
                    name: RoleStyle.name(role),
                    status: status,
                    ready: ready,
                    category: .agents
                )
            )
        }

        let mcpAgents = inventory?.agents.filter { $0.adapter == "mcp" } ?? []
        let onlineMCPSessions = mcpAgents.reduce(0) { $0 + $1.sessions.count }
        let mcpStatus: String = {
            guard inventory != nil else { return "待检测" }
            if onlineMCPSessions > 1 { return "在线 · \(onlineMCPSessions)" }
            return onlineMCPSessions == 1 ? "在线" : "待连接"
        }()
        items.append(
            EnvironmentStatusItem(
                id: "mcp",
                name: "外部 MCP",
                status: mcpStatus,
                ready: onlineMCPSessions > 0,
                category: .agents
            )
        )
        return items
    }

    /// Items that actually block work. The external MCP slot is optional, and "待检测" means the
    /// probe has not answered yet; neither deserves a banner.
    static func environmentProblems(in items: [EnvironmentStatusItem]) -> [EnvironmentStatusItem] {
        items.filter { $0.id != "mcp" && !$0.ready && $0.status == "未找到" }
    }

    @ViewBuilder
    private var environmentBar: some View {
        let problems = Self.environmentProblems(in: Self.environmentStatuses(for: store))
        if !problems.isEmpty {
            HStack(spacing: 8) {
                Image(systemName: "exclamationmark.triangle.fill")
                    .foregroundStyle(.orange)
                Text("\(problems.count) 项需要配置").font(.callout.weight(.medium))
                ForEach(problems) { item in
                    environmentItem(item.name, status: item.status, ready: item.ready, category: item.category)
                }
                Spacer(minLength: 0)
                Button {
                    store.refreshExecutableLocation()
                    Task { await store.refreshEnvironmentDiagnostics() }
                } label: {
                    Image(systemName: "arrow.clockwise")
                }
                .help("重新检测环境")
                .accessibilityLabel("重新检测环境")
            }
            .buttonStyle(.plain)
            .padding(.horizontal, Space.m)
            .padding(.vertical, 10)
            .background(Color.orange.opacity(Tint.subtle), in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
        }
    }

    private func environmentItem(_ name: String, status: String, ready: Bool, category: QiaoSettingsCategory) -> some View {
        Button {
            ui.requestedSettingsCategory = category
            openSettings()
        } label: {
            HStack(spacing: 4) {
                Circle().fill(ready ? Color.green : Color.orange).frame(width: 6, height: 6)
                Text(name).fontWeight(.medium)
                Text(status).foregroundStyle(.secondary)
            }
            .font(.caption)
            .padding(.horizontal, 7)
            .padding(.vertical, 4)
            .background(Palette.tile, in: Capsule())
        }
        .help("打开「\(category.rawValue)」设置")
    }

    // MARK: - 1. Hero Header with Horizontal Pipeline Strip

    var showsPipelineEmblem: Bool { store.runs.isEmpty && store.externalAgentProjects.isEmpty }

    private var heroHeader: some View {
        HStack(spacing: Space.l) {
            VStack(alignment: .leading, spacing: Space.xs) {
                Text("把一次改动交给一个团队")
                    .font(Typo.display)
                Text("直接描述目标由程序自主设计编排，或在下方接续本机已有的 Codex、Claude 与 AGY 项目会话。")
                    .font(Typo.callout)
                    .foregroundStyle(.secondary)
            }
            if showsPipelineEmblem {
                Spacer(minLength: 0)
                horizontalPipelineEmblem
                    .accessibilityHidden(true)
            }
        }
    }

    private var horizontalPipelineEmblem: some View {
        HStack(spacing: 8) {
            emblemPill("规划", agent: "agy-cli")
            Image(systemName: "arrow.right")
                .font(.system(size: 10, weight: .semibold))
                .foregroundStyle(.tertiary)
            HStack(spacing: 4) {
                RoleGlyph(agent: "claude", size: 20)
                RoleGlyph(agent: "codex", size: 20)
                Text("并行")
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(.secondary)
            }
            .padding(.horizontal, 9)
            .padding(.vertical, 5)
            .background(Palette.well, in: Capsule())
            Image(systemName: "arrow.right")
                .font(.system(size: 10, weight: .semibold))
                .foregroundStyle(.tertiary)
            emblemPill("集成", agent: "integrator")
            Image(systemName: "arrow.right")
                .font(.system(size: 10, weight: .semibold))
                .foregroundStyle(.tertiary)
            HStack(spacing: 5) {
                Image(systemName: "checkmark.seal")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.secondary)
                Text("合入")
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(.secondary)
            }
            .padding(.horizontal, 9)
            .padding(.vertical, 5)
            .background(Palette.well, in: Capsule())
        }
    }

    private func emblemPill(_ label: String, agent: String) -> some View {
        HStack(spacing: 5) {
            RoleGlyph(agent: agent, size: 20)
            Text(label)
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(.secondary)
        }
        .padding(.horizontal, 9)
        .padding(.vertical, 5)
        .background(Palette.well, in: Capsule())
    }

    // MARK: - 2. Quick Goal Launcher Card

    private var startsConversation: Bool { draft.project == nil && !store.developerMode }

    private var quickLaunchCard: some View {
        VStack(alignment: .leading, spacing: Space.m) {
            TextField(
                startsConversation ? StandardModeCopy.planningPlaceholder :
                    "描述你要完成的事情（例如：重构鉴权中间件并补齐集成测试），可直接交由程序自主设计编排…",
                text: $draft.request,
                axis: .vertical
            )
            .lineLimit(2...5)
            .textFieldStyle(.plain)
            .font(.system(size: 14))
            .focused($focusedField, equals: .request)
            .padding(.horizontal, Space.xs)
            .padding(.top, 2)

            Divider().opacity(0.6)

            planningGuidance
            if draft.project != nil {
                AutoDispatchSettings(dispatch: Binding(
                    get: { draft.dispatch },
                    set: {
                        draft.dispatch = $0
                        hasCustomizedDispatch = true
                    }
                ))

                if store.developerMode {
                    verificationOptions
                } else {
                    DisclosureGroup("高级验证选项", isExpanded: $showsAdvancedVerification) { verificationOptions }
                }
            }
            if let launchError {
                Label(launchError, systemImage: "exclamationmark.circle")
                    .labelStyle(CompactLabelStyle())
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            ViewThatFits(in: .horizontal) {
                HStack(spacing: Space.m) {
                    projectControls
                    Spacer(minLength: 0)
                    launchActions
                }
                VStack(alignment: .leading, spacing: Space.s) {
                    projectControls
                    launchActions.frame(maxWidth: .infinity, alignment: .trailing)
                }
            }
            .controlSize(.regular)
        }
        .disabled(isLaunching)
        .padding(Space.l)
        .tileSurface(cornerRadius: Radius.panel)
    }

    @ViewBuilder
    var planningGuidance: some View {
        if startsConversation {
            VStack(alignment: .leading, spacing: Space.s) {
                Text("未选择文件夹：将直接进入自由规划对话（支持多轮追问）。想修改真实文件请先选文件夹，想搭团队流程可点「自定义编排」。")
                    .font(Typo.callout)
                    .foregroundStyle(.secondary)
                HStack(spacing: Space.s) {
                    Button("选择文件夹", action: chooseProject)
                    Button("搭工作流") { draft.customize(in: ui) }
                }
                .controlSize(.small)
            }
            .padding(Space.m)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.row))
        }
    }

    private var verificationOptions: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            VerificationModePicker(selection: $draft.checkMode)
            if draft.checkMode == .custom {
                CustomCheckField(command: $draft.checkCommand).focused($focusedField, equals: .check)
            }
        }
    }

    private var projectControls: some View {
        HStack(spacing: Space.s) {
            Menu {
                Button("不选择项目文件夹（独立运行）") { draft.selectProject("", in: store) }
                if !availableProjectPaths.isEmpty {
                    Divider()
                    ForEach(availableProjectPaths, id: \.self) { path in
                        Button(URL(fileURLWithPath: path).lastPathComponent + "  (\(path.abbreviatingHome))") {
                            draft.selectProject(path, in: store)
                        }
                    }
                }
                Divider()
                Button("选择项目文件夹…", action: chooseProject)
            } label: {
                Label(
                    draft.project.map { URL(fileURLWithPath: $0).lastPathComponent } ?? ProjectFolderPicker.title,
                    systemImage: draft.project == nil ? "tray" : "folder"
                )
                .font(Typo.callout)
                .lineLimit(1)
                .truncationMode(.middle)
            }
            .frame(maxWidth: 220, alignment: .leading)
            .fixedSize(horizontal: true, vertical: false)
            .help(draft.project?.abbreviatingHome ?? ProjectFolderPicker.message)

            if draft.project != nil, store.backendCapabilities.contains(.analytics) {
                Button { showROI = true } label: { Image(systemName: "chart.bar.xaxis") }
                    .buttonStyle(.borderless)
                    .help("查看此项目的投入产出（ROI）")
                    .accessibilityLabel("项目 ROI")
            }
        }
    }

    var launchActions: some View {
        HStack(spacing: Space.s) {
            if !startsConversation {
                Button { draft.customize(in: ui) } label: {
                    Label("自定义编排…", systemImage: "point.3.connected.trianglepath.dotted")
                }
            }
            Button(action: launchAutonomous) {
                Label {
                    Text(startsConversation ? StandardModeCopy.planningAction : "自主编排")
                } icon: {
                    if isLaunching { ProgressView().controlSize(.mini) }
                    else { Image(systemName: "wand.and.stars") }
                }
            }
            .buttonStyle(.borderedProminent)
            .keyboardShortcut(.return, modifiers: .command)
            .disabled(store.isPerformingAction)
            .help(startsConversation ? "开始自由规划对话 (⌘↩)" : "让程序自主设计编排并立即开始 (⌘↩)")
        }
        .fixedSize()
    }

    private func chooseProject() {
        if let url = ProjectFolderPicker.choose() { draft.selectProject(url.path(percentEncoded: false), in: store) }
    }

    private func launchAutonomous() {
        guard !isLaunching else { return }
        if let issue = draft.launchIssue {
            launchError = issue
            if draft.request.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                focusedField = .request
            } else if !draft.dispatch.agents.isEmpty {
                focusedField = .check
            }
            return
        }
        isLaunching = true
        launchError = nil
        let submitted = draft
        Task {
            defer { isLaunching = false }
            do {
                try await submitted.launch(in: store)
            } catch { launchError = error.localizedDescription }
        }
    }

    // MARK: - 3. Discovered Local Agent Projects & Sessions

    private var externalSessionsSection: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 10) {
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 8) {
                        Text("本机已有 Agent 项目与会话")
                            .font(.headline)
                        if !store.externalAgentProjects.isEmpty {
                            Text("\(store.externalAgentProjects.count) 个项目 · \(totalSessionCount) 条会话")
                                .font(.caption)
                                .monospacedDigit()
                                .foregroundStyle(.secondary)
                                .padding(.horizontal, 8)
                                .padding(.vertical, 2)
                                .background(Palette.well, in: Capsule())
                        }
                    }
                    Text("点选会话可在 Qiao 中查看并留言；悬停可在原 Agent 继续或交给团队开工。")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }

                Spacer(minLength: 12)

                HStack(spacing: 4) {
                    filterPill(id: "all", label: "全部")
                    filterPill(id: "agy", label: "AGY")
                    filterPill(id: "claude", label: "Claude")
                    filterPill(id: "codex", label: "Codex")
                }
                .padding(3)
                .background(Palette.well, in: Capsule())

                Button {
                    Task { await store.refreshExternalAgentProjects() }
                } label: {
                    if store.isScanningExternalAgents {
                        ProgressView().controlSize(.mini)
                            .frame(width: 24, height: 24)
                    } else {
                        Image(systemName: "arrow.clockwise")
                            .font(.system(size: 12, weight: .medium))
                            .frame(width: 24, height: 24)
                    }
                }
                .buttonStyle(.borderless)
                .help("重新扫描本机 Agent 项目与会话")
            }

            if filteredExternalProjects.isEmpty {
                emptyDiscoveryCard
            } else {
                VStack(spacing: 14) {
                    ForEach(filteredExternalProjects) { project in
                        externalProjectCard(project)
                    }
                }
            }
        }
    }

    private func filterPill(id: String, label: String) -> some View {
        let active = agentFilter == id
        return Button {
            withAnimation(reduceMotion || appReduceMotion ? nil : .snappy(duration: 0.16)) {
                agentFilter = id
            }
        } label: {
            Text(label)
                .font(.system(size: 12, weight: active ? .semibold : .regular))
                .foregroundStyle(active ? .primary : .secondary)
                .padding(.horizontal, 10)
                .padding(.vertical, 4)
                .background(active ? Palette.tile : Color.clear, in: Capsule())
        }
        .buttonStyle(.plain)
    }

    private var emptyDiscoveryCard: some View {
        let enabled = UserDefaults.standard.object(forKey: WorkbenchStore.externalDiscoveryEnabledKey) as? Bool ?? true
        return HStack(spacing: 12) {
            Image(systemName: enabled ? "sparkle.magnifyingglass" : "eye.slash")
                .font(.system(size: 18))
                .foregroundStyle(.secondary)
            VStack(alignment: .leading, spacing: 2) {
                Text(enabled ? "暂未读取到匹配的本机 Agent 会话" : "已在设置中关闭本机 Agent 会话自动读取")
                    .font(.callout.weight(.medium))
                Text(enabled ? "当你在本机使用 Codex、Claude Code 或 AGY 打开项目后，对应工作区与近期对话会自动呈现在这里。" : "可在「设置 → 会话发现」中重新开启。")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Spacer()
        }
        .padding(18)
        .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
    }

    private func externalProjectCard(_ project: ExternalAgentProject) -> some View {
        let shape = RoundedRectangle(cornerRadius: Radius.card, style: .continuous)
        let isExpanded = expandedProjects.contains(project.id)
        let visibleSessions = isExpanded ? project.sessions : Array(project.sessions.prefix(3))
        let referenceNow = store.isPreview ? (project.sessions.first?.updatedAt.addingTimeInterval(600) ?? Date()) : Date()

        return VStack(alignment: .leading, spacing: 0) {
            // Project Header Row
            HStack(spacing: 10) {
                Image(systemName: "folder.fill")
                    .font(.system(size: 13))
                    .foregroundStyle(.secondary)

                Text(project.projectName)
                    .font(.system(size: 14, weight: .semibold))

                if store.developerMode, let branch = project.latestBranch {
                    HStack(spacing: 4) {
                        Image(systemName: "arrow.triangle.branch")
                            .font(.system(size: 10))
                        Text(branch)
                            .font(.system(size: 11, design: .monospaced))
                    }
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 7)
                    .padding(.vertical, 2)
                    .background(Palette.well, in: Capsule())
                }

                Text(project.projectPath.abbreviatingHome)
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(.tertiary)
                    .lineLimit(1)
                    .truncationMode(.middle)

                Spacer(minLength: 8)

                HStack(spacing: 3) {
                    ForEach(project.agents, id: \.self) { agent in
                        RoleGlyph(agent: agent, size: 19)
                    }
                }

                // Icon-only, borderless: repeated on every card, so they must not shout.
                if let localDB = project.localQiaoDatabasePath {
                    Button {
                        Task {
                            do {
                                try await store.openExistingDatabase(at: URL(fileURLWithPath: localDB))
                            } catch {
                                store.bannerErrorMessage = error.localizedDescription
                            }
                        }
                    } label: {
                        Image(systemName: "tray.and.arrow.down")
                    }
                    .buttonStyle(.borderless)
                    .help("导入此项目里的 Qiao 运行库")
                    .accessibilityLabel("导入项目运行库")
                }

                Button {
                    ui.openComposer(forProjectPath: project.projectPath, initialMode: "auto")
                } label: {
                    Image(systemName: "plus")
                }
                .buttonStyle(.borderless)
                .help("在此项目新建运行")
                .accessibilityLabel("在此项目新建运行")
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 12)

            Divider().opacity(0.6)

            // Recent Sessions List
            VStack(spacing: 0) {
                ForEach(Array(visibleSessions.enumerated()), id: \.element.listID) { index, session in
                    if index > 0 {
                        Divider().padding(.leading, 46).opacity(0.45)
                    }
                    ExternalSessionRow(
                        session: session,
                        referenceNow: referenceNow,
                        onSelect: { ui.selectExternalSession(session, in: store) },
                        onOpen: { Task { await Platform.openExternalSession(session, in: store, ui: ui) } },
                        onDistill: { ui.openHandoff(from: session, in: store) },
                        onCreateRun: {
                            ui.openComposer(
                                forProjectPath: session.projectPath,
                                initialRequest: session.title,
                                initialMode: "auto"
                            )
                        }
                    )
                }
            }

            if project.sessions.count > 3 {
                Divider().opacity(0.45)
                Button {
                    withAnimation(reduceMotion || appReduceMotion ? nil : .snappy(duration: 0.18)) {
                        if isExpanded {
                            expandedProjects.remove(project.id)
                        } else {
                            expandedProjects.insert(project.id)
                        }
                    }
                } label: {
                    Text(isExpanded ? "收起会话列表" : "查看其余 \(project.sessions.count - 3) 条会话")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 46)
                        .padding(.vertical, 8)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
        .background(Palette.tile, in: shape)
        .overlay {
            shape.strokeBorder(Palette.tileStroke, lineWidth: 0.6)
        }
    }
}

private struct ExternalSessionRow: View {
    let session: ExternalAgentSession
    let referenceNow: Date
    let onSelect: () -> Void
    let onOpen: () -> Void
    let onDistill: () -> Void
    let onCreateRun: () -> Void

    @State private var hovering = false

    var body: some View {
        HStack(spacing: 0) {
            Button(action: onSelect) { rowLabel }
                .buttonStyle(.plain)
                .help("在 Qiao 中查看会话")
            // Row actions appear on hover only, so a long list stays calm.
            HStack(spacing: 2) {
                Button(action: onOpen) {
                    Image(systemName: "arrow.up.forward.app")
                }
                .help(session.openActionHelp)
                .accessibilityLabel(session.openActionTitle)
                Button(action: onDistill) {
                    Image(systemName: "shippingbox")
                }
                .help("提炼上下文，交给团队开工")
                .accessibilityLabel("提炼上下文，交给团队开工")
            }
            .buttonStyle(.borderless)
            .opacity(hovering ? 1 : 0)
            .padding(.trailing, 14)
        }
        .background(hovering ? Palette.sidebarHover : Color.clear)
        .onHover { hovering = $0 }
        .contextMenu {
            Button("在 Qiao 中查看", action: onSelect)
            Button(session.openActionTitle, action: onOpen)
            Button("提炼上下文，交给团队开工", action: onDistill)
            Button("以标题新建 Qiao 运行…", action: onCreateRun)
            Divider()
            Button("复制会话标题") { Platform.copy(session.title) }
            Button("复制项目路径") { Platform.copy(session.projectPath) }
            Button("在访达中打开项目") { Platform.reveal(session.projectPath) }
            Button("在终端中打开项目") { Platform.openTerminal(at: session.projectPath) }
        }
    }

    private var rowLabel: some View {
        HStack(spacing: 10) {
            RoleGlyph(agent: session.agent, size: 22)

            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(session.title)
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(.primary)
                        .lineLimit(1)

                    if session.isRunning {
                        HStack(spacing: 4) {
                            Circle().fill(.green).frame(width: 5.5, height: 5.5)
                            Text("活跃中")
                                .font(.system(size: 11, weight: .medium))
                                .foregroundStyle(.green)
                        }
                    }
                }

                HStack(spacing: 6) {
                    Text(RoleStyle.name(session.agent))
                    if let model = session.model, !model.isEmpty {
                        Text("·")
                        Text(model)
                            .font(.system(size: 11, design: .monospaced))
                    }
                    Text("·")
                    Text(TimeFormat.relative(session.updatedAt, now: referenceNow))
                }
                .font(.system(size: 11))
                .foregroundStyle(.tertiary)
            }

            Spacer(minLength: 8)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 9)
        .contentShape(Rectangle())
    }
}
