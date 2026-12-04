import AppKit
import QiaoKit
import SwiftUI

private let backendConfigurationChanged = Notification.Name("io.qiao.backendConfigurationChanged")

@MainActor
private func applyBackendConfiguration(to store: WorkbenchStore) {
    NotificationCenter.default.post(name: backendConfigurationChanged, object: store)
    Task { await store.reloadBackendConfiguration() }
}

public enum QiaoAppearanceMode: String, CaseIterable, Identifiable, Sendable {
    case system
    case light
    case dark

    public static let storageKey = "io.qiao.appearance"

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .system: return "跟随系统"
        case .light: return "浅色"
        case .dark: return "深色"
        }
    }

    public var colorScheme: ColorScheme? {
        switch self {
        case .system: return nil
        case .light: return .light
        case .dark: return .dark
        }
    }

    @MainActor
    public func applyToApplication() {
        guard NSApp != nil else { return }
        switch self {
        case .system:
            NSApp.appearance = nil
        case .light:
            NSApp.appearance = NSAppearance(named: .aqua)
        case .dark:
            NSApp.appearance = NSAppearance(named: .darkAqua)
        }
    }
}

extension View {
    func observeBackendConfiguration(for store: WorkbenchStore) -> some View {
        onReceive(NotificationCenter.default.publisher(for: backendConfigurationChanged)) { change in
            guard !store.isPreview, (change.object as? WorkbenchStore) !== store else { return }
            Task { await store.reloadBackendConfiguration() }
        }
    }

    public func applyQiaoAppearance(_ rawValue: String) -> some View {
        let mode = QiaoAppearanceMode(rawValue: rawValue) ?? .system
        return self
            .preferredColorScheme(mode.colorScheme)
            .onAppear { mode.applyToApplication() }
            .onChange(of: rawValue) { _, updated in
                (QiaoAppearanceMode(rawValue: updated) ?? .system).applyToApplication()
            }
    }
}

// MARK: - Magpie-Style Settings Window

public enum QiaoSettingsCategory: String, CaseIterable, Identifiable, Sendable {
    case general = "常规"
    case agents = "代理与服务"
    case workers = "算力节点"
    case models = "模型"
    case discovery = "会话发现"
    case notifications = "通知与数据"
    case about = "关于"

    public var id: String { rawValue }
}

enum SettingsSearchTopic: CaseIterable {
    case workers, menuBar, workerProxy, developerMode
    case appearance, launch, motion, backend, adapters, mcp, models, discovery, notifications, storage, templates, about

    private var keywords: String {
        switch self {
        case .workers: "算力节点 配对 工作机 平台 槽位 标签 worker hub pairing QR"
        case .developerMode: "常规 开发者模式 工程控制 Git 脚本 developer mode"
        case .menuBar: "常规 菜单栏 常驻 微控 menu bar companion"
        case .appearance: "常规 外观 浅色 深色 跟随系统 appearance theme light dark"
        case .launch: "常规 启动时打开 默认页 主页 上次运行 launch destination last run home"
        case .motion: "常规 减弱动态效果 动画 脉冲 reduce motion animation"
        case .backend: "常规 后端引擎 qiao 可执行文件 路径 自动检测 backend executable path cargo"
        case .adapters: "代理与服务 编码代理 运行时 后台执行器 环境诊断 重新检测 连接 安装 AGY CLI agy-cli Antigravity Claude Code Codex Aider agent doctor runtime"
        case .workerProxy: "代理与服务 Worker 代理 跟随环境 直连 忽略环境代理 自定义代理 跳过代理 网络 HTTP HTTPS SOCKS5 SOCKS5H NO_PROXY config.toml"
        case .mcp: "代理与服务 MCP 接入服务 服务器 运行库 连接命令 配置 编码 规划 汇报 复制 AGY JSON library setup server"
        case .models: "模型 模型目录 来源 可选模型 应用 还原 角色 默认 偏好 推理深度 Magpie CLI JSON Codex Claude AGY agy-cli model catalog effort"
        case .discovery: "会话发现 自动读取 本机 项目 会话扫描 自动导入 运行 侧栏 未导入 Runs 只读 Codex Claude Antigravity AGY session discovery project"
        case .notifications: "通知与数据 提醒 角标 程序坞 数据库 访达 模板 存储 需我处理 待选模型 待合入 已中断 集成失败 notification dock badge finder storage"
        case .storage: "通知与数据 存储 磁盘 空间 工作树 清理 预演 回收 Runs storage cleanup gc worktree"
        case .templates: "通知与数据 模板管理 管线 预设 重命名 编辑 复制 导出 删除 template rename duplicate export JSON"
        case .about: "关于 应用版本 后端版本 构建 Qiao 架构 Swift macOS version build about"
        }
    }

    func matches(_ query: String) -> Bool {
        query.split(whereSeparator: { $0.isWhitespace }).allSatisfy { keywords.localizedStandardContains(String($0)) }
    }
}

public struct QiaoSettingsView: View {
    @Bindable var store: WorkbenchStore
    private let ui: UIState?
    var includesDeveloperMode = true
    @State private var selectedCategory: QiaoSettingsCategory
    @State private var searchQuery = ""
    @State private var copiedTag: String?

    // Stored preferences
    @AppStorage(QiaoAppearanceMode.storageKey) private var appearanceRaw = QiaoAppearanceMode.system.rawValue
    @AppStorage(WorkbenchStore.launchDestinationKey) private var launchDestination = "home"
    @AppStorage("io.qiao.reduceFlowMotion") private var reduceFlowMotion = false
    @AppStorage("io.qiao.showMenuBarCompanion") private var showMenuBarCompanion = true
    @AppStorage(BackendLocator.userDefaultsKey) private var customExecutablePath = ""
    @AppStorage(WorkbenchStore.autoImportManagedRunsKey) private var autoImportManagedRuns = true
    @AppStorage(WorkbenchStore.externalDiscoveryEnabledKey) private var externalDiscoveryEnabled = true
    @AppStorage(RunAttentionNotifier.notificationsEnabledKey) private var notificationsEnabled = true
    @AppStorage(RunAttentionNotifier.dockBadgeEnabledKey) private var dockBadgeEnabled = true

    // Model catalog state
    @State private var savedCatalog = ModelCatalogConfiguration.load()
    @State private var draftCatalog = ModelCatalogConfiguration.load()
    @State private var catalogError: String?
    @State private var catalogPreviews: [String: CatalogPreviewEntry] = [:]
    @State private var expandedCatalogs = Set<String>()
    @State private var isProbingCatalog = false
    @State private var mcpCopyFormat = "cli"

    private enum CatalogPreviewEntry {
        case ok(ModelCatalogWire)
        case failed(String)
    }

    public init(store: WorkbenchStore, initialCategory: QiaoSettingsCategory = .general, ui: UIState? = nil) {
        self.store = store
        self.ui = ui
        self._selectedCategory = State(initialValue: initialCategory)
    }

    private var trimmedSearch: String {
        searchQuery.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var isSearching: Bool {
        !trimmedSearch.isEmpty
    }

    private func matches(_ topic: SettingsSearchTopic) -> Bool { topic.matches(trimmedSearch) }

    public var body: some View {
        VStack(spacing: 0) {
            topNavigationBar

            Divider()
                .overlay(Palette.hairline)

            ScrollView {
                VStack(alignment: .leading, spacing: Space.l) {
                    if isSearching {
                        searchResultsBody
                    } else {
                        switch selectedCategory {
                        case .general:
                            generalSections
                        case .agents:
                            agentsSections
                        case .workers:
                            WorkerNodesView(store: store)
                        case .models:
                            modelsSections
                        case .discovery:
                            discoverySections
                        case .notifications:
                            notificationsSections
                        case .about:
                            aboutSections
                        }
                    }
                }
                .padding(.horizontal, Space.xl)
                .padding(.top, Space.l)
                .padding(.bottom, Space.xl)
            }
        }
        .frame(minWidth: 760, idealWidth: 820, minHeight: 540, idealHeight: 600)
        .background(Palette.canvas)
        .onChange(of: ui?.requestedSettingsCategory, initial: true) { _, category in
            if let category {
                searchQuery = ""
                selectedCategory = category
                ui?.requestedSettingsCategory = nil
            }
        }
        .task {
            if !store.isPreview {
                await RunAttentionNotifier.shared.refreshAuthorizationStatus()
                if store.backendVersion == nil { await store.refreshEnvironmentDiagnostics() }
            }
            await refreshCatalogPreview()
        }
        .onChange(of: customExecutablePath) { _, _ in
            guard !store.isPreview else { return }
            applyBackendConfiguration(to: store)
        }
        .onChange(of: externalDiscoveryEnabled) { _, _ in
            guard !store.isPreview else { return }
            Task { await store.refreshExternalAgentProjects() }
        }
        .onChange(of: notificationsEnabled) { _, enabled in
            guard !store.isPreview else { return }
            if enabled {
                Task { await RunAttentionNotifier.shared.requestAuthorizationInForeground() }
            }
        }
        .onChange(of: dockBadgeEnabled) { _, _ in
            guard !store.isPreview else { return }
            RunAttentionNotifier.shared.syncDockBadge(for: store.runs)
        }
        .onChange(of: draftCatalog) { _, _ in
            catalogError = nil
        }
    }

    // MARK: - Top Navigation Bar (Category Pills + Search Box)

    private var topNavigationBar: some View {
        HStack(spacing: Space.m) {
            HStack(spacing: Space.xs) {
                ForEach(QiaoSettingsCategory.allCases) { category in
                    let isActive = !isSearching && selectedCategory == category
                    Button {
                        searchQuery = ""
                        selectedCategory = category
                    } label: {
                        Text(category.rawValue)
                            .font(Typo.body.weight(isActive ? .semibold : .regular))
                            .foregroundStyle(isActive ? Color.primary : Color.secondary)
                            .padding(.horizontal, Space.m)
                            .padding(.vertical, Space.xs)
                            .background(
                                isActive ? Palette.sidebarSelection : Color.clear,
                                in: RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
                            )
                            .contentShape(RoundedRectangle(cornerRadius: Radius.control, style: .continuous))
                    }
                    .buttonStyle(.plain)
                }
            }

            Spacer(minLength: Space.m)

            // Search box ("查找设置")
            HStack(spacing: Space.xs) {
                Image(systemName: "magnifyingglass")
                    .font(Typo.callout.weight(.medium))
                    .foregroundStyle(.tertiary)
                TextField("查找设置", text: $searchQuery)
                    .textFieldStyle(.plain)
                    .font(Typo.body)
                if !searchQuery.isEmpty {
                    Button {
                        searchQuery = ""
                    } label: {
                        Image(systemName: "xmark.circle.fill")
                            .font(Typo.callout)
                            .foregroundStyle(.tertiary)
                    }
                    .buttonStyle(.plain)
                }
            }
            .padding(.horizontal, Space.s)
            .padding(.vertical, Space.xs)
            .frame(width: 196)
            .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.row, style: .continuous))
            .overlay {
                RoundedRectangle(cornerRadius: Radius.row, style: .continuous)
                    .strokeBorder(Palette.tileStroke, lineWidth: 0.6)
            }
        }
        .padding(.horizontal, Space.l)
        .padding(.vertical, Space.m)
        .background(Palette.canvas)
    }

    @ViewBuilder
    private var searchResultsBody: some View {
        let anyMatch = SettingsSearchTopic.allCases.contains(where: matches)
        if !anyMatch {
            ContentUnavailableView.search(text: trimmedSearch)
                .padding(.top, 48)
        } else {
            generalSections
            agentsSections
            if matches(.workers) { WorkerNodesView(store: store) }
            modelsSections
            discoverySections
            notificationsSections
            aboutSections
        }
    }

    // MARK: - 1. 常规 (General)

    @ViewBuilder
    private var generalSections: some View {
        let showInterface = [SettingsSearchTopic.appearance, .launch, .motion, .menuBar].contains(where: matches)
        let showBackend = matches(.backend)

        if showInterface {
            SettingsSectionGroup(title: isSearching ? "常规 · 界面与交互" : nil) {
                if matches(.appearance) {
                    SettingsRow(title: "外观") {
                        SettingsSegmentedPill(
                            options: QiaoAppearanceMode.allCases.map { ($0.rawValue, $0.label) },
                            selection: $appearanceRaw
                        )
                    }
                }

                if matches(.launch) {
                    SettingsRow(
                        title: "启动时打开",
                        subtitle: "主页聚合展示本机已有 Agent 会话与自主编排快捷入口"
                    ) {
                        SettingsSegmentedPill(
                            options: [("home", "主页"), (WorkbenchStore.lastRunDestination, "上次运行")],
                            selection: $launchDestination
                        )
                    }
                }

                if matches(.motion) {
                    SettingsRow(title: "减弱动态效果") {
                        SettingsBooleanPill(isOn: $reduceFlowMotion)
                    }
                }
                if matches(.menuBar) {
                    SettingsRow(title: "菜单栏微控", subtitle: "从菜单栏查看运行、处理待办和打开配方") {
                        SettingsBooleanPill(isOn: $showMenuBarCompanion)
                    }
                }
            }
        }

        if showBackend {
            SettingsSectionGroup(title: "后端引擎") {
                SettingsRow(
                    title: "qiao 可执行文件",
                    actionLinkTitle: customExecutablePath.isEmpty ? nil : "恢复自动检测",
                    onActionLink: customExecutablePath.isEmpty ? nil : { customExecutablePath = "" },
                    subtitle: "留空时依次查找应用内置、当前 Cargo 工作区与系统 PATH"
                ) {
                    let resolved = store.resolvedExecutableURL?.path(percentEncoded: false).abbreviatingHome ?? "未找到可执行文件"
                    HStack(spacing: Space.s) {
                        Text(resolved)
                            .font(Typo.callout.monospaced())
                            .foregroundStyle(store.resolvedExecutableURL == nil ? Color.red : Color.secondary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                        SettingsCopyIconButton(
                            copied: copiedTag == "qiao-bin",
                            disabled: store.resolvedExecutableURL == nil
                        ) {
                            if let path = store.resolvedExecutableURL?.path(percentEncoded: false) {
                                copyWithFeedback(path, tag: "qiao-bin")
                            }
                        }
                        SettingsActionPill(title: "选择…") {
                            if let url = Platform.chooseFile(title: "选择 qiao 可执行文件") {
                                customExecutablePath = url.path(percentEncoded: false)
                            }
                        }
                    }
                }
            }
        }

        if includesDeveloperMode && matches(.developerMode) {
            SettingsSectionGroup(title: nil) {
                SettingsRow(title: "开发者模式", subtitle: "关闭时默认使用简洁人话模式，隐藏 Git 基线、脚本命令和底层运维选项；开启后展示完整工程控制。") {
                    SettingsBooleanPill(isOn: $store.developerMode)
                        .accessibilityLabel("开发者模式")
                }
            }
        }
    }

    // MARK: - 2. 代理与服务 (Agents & MCP)

    @ViewBuilder
    private var agentsSections: some View {
        let showAdapters = matches(.adapters)
        let showMCP = matches(.mcp)

        if showAdapters {
            SettingsSectionGroup(title: "编码代理与运行时") {
                ForEach(agentRows, id: \.id) { row in
                    SettingsRow(
                        title: RoleStyle.name(row.id),
                        subtitle: row.detail,
                        isMonospacedSubtitle: row.isPath,
                        leadingIcon: { RoleGlyph(agent: row.id, size: 26) }
                    ) {
                        SettingsStatusCapsule(
                            ok: row.ok,
                            text: "\(RoleStyle.kind(row.adapter)) · \(row.status)"
                        )
                    }
                }

                SettingsRow(
                    title: "环境诊断",
                    subtitle: "AGY CLI、Codex 和 Claude 由后台执行器启动。AGY 原聊天通过 MCP 接单。"
                ) {
                    SettingsActionPill(title: "重新检测") {
                        store.refreshExecutableLocation()
                        Task { await store.refreshEnvironmentDiagnostics() }
                    }
                }
            }
        }

        if matches(.workerProxy) {
            WorkerProxySettings {
                if !store.isPreview { applyBackendConfiguration(to: store) }
            }
        }

        if showMCP {
            let sampleCommand = store.mcpCommandString(forRole: "agy")
                ?? "\(store.resolvedExecutableURL?.path(percentEncoded: false).abbreviatingHome ?? "qiao") --db <运行数据库> mcp --agent agy"
            let sampleJSON = store.selectedRun.flatMap { store.mcpServerJSONSnippet(for: $0, role: "agy") } ?? sampleCommand

            SettingsSectionGroup(title: "MCP 接入服务") {
                SettingsRow(
                    title: "AGY 原聊天 · 规划与汇报 MCP",
                    actionLinkTitle: store.selectedRun != nil ? "复制当前运行「\(store.selectedRun?.title ?? "")」的 MCP 配置…" : nil,
                    onActionLink: store.selectedRun != nil ? {
                        let payload = mcpCopyFormat == "json" ? sampleJSON : sampleCommand
                        copyWithFeedback(payload, tag: "mcp-link")
                    } : nil,
                    subtitle: store.selectedRun == nil ? "选中具体运行后可生成绑定该运行账本的精确命令" : nil
                ) {
                    HStack(spacing: Space.s) {
                        SettingsSegmentedPill(
                            options: [("cli", "命令行"), ("json", "JSON")],
                            selection: $mcpCopyFormat
                        )
                        Text(sampleCommand)
                            .font(Typo.callout.monospaced())
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .frame(maxWidth: 270, alignment: .trailing)
                        SettingsCopyIconButton(copied: copiedTag == "mcp-cmd") {
                            let payload = mcpCopyFormat == "json" ? sampleJSON : sampleCommand
                            copyWithFeedback(payload, tag: "mcp-cmd")
                        }
                    }
                }
                if let codingConfig = store.agyCodingMCPConfig() {
                    SettingsRow(
                        title: "AGY 原聊天 · 编码 MCP",
                        subtitle: "Qiao 新建的运行共用这份配置。每次把任务详情的提示贴到 AGY 即可。"
                    ) {
                        SettingsCopyIconButton(copied: copiedTag == "agy-coding-mcp") {
                            copyWithFeedback(codingConfig, tag: "agy-coding-mcp")
                        }
                        .help("复制 AGY 编码 MCP 的 JSON 配置")
                    }
                }
            }
        }
    }

    private struct AgentDiagRow {
        let id: String
        let adapter: String
        let detail: String
        let isPath: Bool
        let status: String
        let ok: Bool
    }

    private var agentRows: [AgentDiagRow] {
        if let agents = store.inventory?.agents ?? store.environmentInventory?.agents, !agents.isEmpty {
            return agents.filter { $0.adapter != "builtin" }.map { agent in
                if agent.adapter == "mcp" {
                    let online = !agent.sessions.isEmpty
                    return AgentDiagRow(
                        id: agent.id,
                        adapter: agent.adapter,
                        detail: agent.executable?.abbreviatingHome ?? "通过标准输入输出提供 MCP 工具集",
                        isPath: agent.executable != nil,
                        status: online ? "已连接" : "待连接",
                        ok: online
                    )
                }
                return AgentDiagRow(
                    id: agent.id,
                    adapter: agent.adapter,
                    detail: agent.executable?.abbreviatingHome ?? "本机 PATH 中未检测到可执行文件",
                    isPath: agent.executable != nil,
                    status: agent.executable != nil ? "可用" : "未安装",
                    ok: agent.executable != nil
                )
            }
        }
        return store.discoveredTools.map { tool in
            AgentDiagRow(
                id: tool.id,
                adapter: TaskWire.adapterKind(for: tool.id),
                detail: tool.executable?.abbreviatingHome ?? "未安装",
                isPath: tool.executable != nil,
                status: tool.executable != nil ? "可用" : "未安装",
                ok: tool.executable != nil
            )
        }
    }

    // MARK: - 3. 模型 (Models & Catalog)

    @ViewBuilder
    private var modelsSections: some View {
        if matches(.models) {
            let sourceBinding = Binding<String>(
                get: { draftCatalog.source.rawValue },
                set: { raw in
                    if let parsed = ModelCatalogConfiguration.Source(rawValue: raw) {
                        draftCatalog.source = parsed
                    }
                }
            )

            SettingsSectionGroup(title: "模型目录解析") {
                SettingsRow(
                    title: "模型目录来源",
                    subtitle: "新启动的执行器将使用此目录"
                ) {
                    SettingsSegmentedPill(
                        options: [
                            (ModelCatalogConfiguration.Source.environment.rawValue, "跟随环境"),
                            (ModelCatalogConfiguration.Source.native.rawValue, "原生 CLI"),
                            (ModelCatalogConfiguration.Source.magpie.rawValue, "Magpie"),
                            (ModelCatalogConfiguration.Source.file.rawValue, "自定义 JSON")
                        ],
                        selection: sourceBinding
                    )
                }

                if draftCatalog.source == .magpie || draftCatalog.source == .file {
                    SettingsRow(
                        title: draftCatalog.source == .magpie ? "Magpie CLI 路径" : "自定义目录 JSON 文件",
                        subtitle: catalogError
                    ) {
                        HStack(spacing: Space.s) {
                            TextField("输入绝对路径…", text: $draftCatalog.path)
                                .textFieldStyle(.roundedBorder)
                                .font(Typo.callout.monospaced())
                                .frame(width: 240)
                            SettingsActionPill(title: "选择…") {
                                let title = draftCatalog.source == .magpie ? "选择 Magpie 可执行文件" : "选择模型目录 JSON"
                                if let url = Platform.chooseFile(title: title) {
                                    draftCatalog.path = url.path(percentEncoded: false)
                                }
                            }
                        }
                    }
                }

                if draftCatalog != savedCatalog || catalogError != nil {
                    SettingsRow(
                        title: "未应用的更改",
                        subtitle: catalogError ?? "点击右侧「应用」保存并刷新模型解析预览"
                    ) {
                        HStack(spacing: Space.s) {
                            SettingsActionPill(title: "还原") {
                                draftCatalog = savedCatalog
                                catalogError = nil
                            }
                            SettingsActionPill(title: "应用", prominent: true) {
                                do {
                                    try draftCatalog.save()
                                    savedCatalog = .load()
                                    draftCatalog = savedCatalog
                                    catalogError = nil
                                    if !store.isPreview {
                                        applyBackendConfiguration(to: store)
                                    }
                                    Task { await refreshCatalogPreview() }
                                } catch {
                                    catalogError = error.localizedDescription
                                }
                            }
                        }
                    }
                }
            }

            SettingsSectionGroup(title: "角色可见模型") {
                ForEach(TaskWire.nativeAgents, id: \.self) { role in
                    SettingsRow(
                        title: "\(RoleStyle.name(role)) 可选模型",
                        subtitle: role == "agy-cli" ? "读取本机 AGY CLI 提供的模型" : nil,
                        leadingIcon: { RoleGlyph(agent: role, size: 24) }
                    ) {
                        HStack(spacing: Space.s) {
                            catalogCapsule(for: role)
                            if case .ok(let catalog) = catalogPreviews[role], !catalog.models.isEmpty {
                                SettingsActionPill(title: expandedCatalogs.contains(role) ? "收起" : "全部 \(catalog.models.count) 项") {
                                    if !expandedCatalogs.insert(role).inserted { expandedCatalogs.remove(role) }
                                }
                            }
                            SettingsActionPill(title: isProbingCatalog ? "刷新中…" : "刷新") {
                                Task { await refreshCatalogPreview() }
                            }
                            .disabled(isProbingCatalog)
                        }
                    }
                    if expandedCatalogs.contains(role), case .ok(let catalog) = catalogPreviews[role] {
                        FlowLayout(spacing: Space.xs) {
                            ForEach(catalog.models, id: \.self) { model in
                                Text(model).font(Typo.mono).textSelection(.enabled)
                                    .padding(.horizontal, Space.s).padding(.vertical, Space.xs).background(Palette.well, in: Capsule())
                            }
                        }
                        .padding(Space.m)
                    }
                }
            }

            SettingsSectionGroup(title: "角色默认模型与推理深度") {
                ForEach(TaskWire.nativeAgents, id: \.self) { role in
                    let models = if case .ok(let catalog) = catalogPreviews[role] { catalog.models } else { [String]() }
                    RolePreferenceRow(role: role, models: models, preview: store.isPreview)
                }
            }
        }
    }

    @ViewBuilder
    private func catalogCapsule(for role: String) -> some View {
        switch catalogPreviews[role] {
        case .ok(let catalog):
            let top = Array(catalog.models.prefix(2))
            let extra = max(0, catalog.models.count - top.count)
            let summary = top.isEmpty
                ? "默认"
                : top.joined(separator: " · ") + (extra > 0 ? " +\(extra)" : "")
            SettingsStatusCapsule(
                ok: true,
                text: "\(catalog.source) · \(summary)"
            )
        case .failed(let message):
            SettingsStatusCapsule(ok: false, text: message)
        case .none:
            if store.isPreview && role != "agy-cli" {
                SettingsStatusCapsule(
                    ok: true,
                    text: role == "codex" ? "cli · gpt-5-codex · o3 +2" : "cli · claude-sonnet-4-5 +2"
                )
            } else {
                SettingsStatusCapsule(ok: false, text: isProbingCatalog ? "正在探测…" : "待探测")
            }
        }
    }

    private func refreshCatalogPreview() async {
        isProbingCatalog = true
        defer { isProbingCatalog = false }
        let results = await store.probeModelCatalogs(configuration: savedCatalog)
        var mapped: [String: CatalogPreviewEntry] = [:]
        for (role, res) in results {
            switch res {
            case .success(let cat):
                mapped[role] = .ok(cat)
            case .failure(let err):
                mapped[role] = .failed(err.localizedDescription)
            }
        }
        catalogPreviews = mapped
    }

    // MARK: - 4. 会话发现 (Local Agent Session Discovery)

    @ViewBuilder
    private var discoverySections: some View {
        if matches(.discovery) {
            let roots = ExternalAgentDiscovery.SearchRoots()
            let claudeProjects = roots.claudeDirectory.appendingPathComponent("projects", isDirectory: true)
            let fm = FileManager.default

            SettingsSectionGroup(title: "运行发现") {
                SettingsRow(title: "自动导入运行到侧栏", subtitle: "发现 Qiao 运行目录中的新运行时自动添加；关闭后可在项目的「未导入」列表中选择。") {
                    SettingsBooleanPill(isOn: $autoImportManagedRuns)
                        .accessibilityLabel("自动导入运行到侧栏")
                        .onChange(of: autoImportManagedRuns) { _, _ in
                            Task { await store.runBackgroundMonitorTick() }
                        }
                }
            }

            SettingsSectionGroup(title: "主页与侧栏会话聚合") {
                SettingsRow(
                    title: "自动读取本机已有 Agent 项目与会话",
                    subtitle: "以纯只读方式读取本机 Agent 历史与进行中会话，绝不修改任何外部数据库或日志"
                ) {
                    SettingsBooleanPill(isOn: $externalDiscoveryEnabled)
                }

                SettingsRow(
                    title: "已发现的活跃仓库与会话",
                    subtitle: "当前共聚合 \(store.externalAgentProjects.count) 个项目仓库"
                ) {
                    SettingsActionPill(title: store.isScanningExternalAgents ? "扫描中…" : "立即重新扫描") {
                        Task { await store.refreshExternalAgentProjects() }
                    }
                }
            }

            SettingsSectionGroup(title: "本机数据源状态") {
                discoverySourceRow(
                    agent: "agy",
                    title: "Antigravity (AGY)",
                    pathURL: roots.antigravityDirectory,
                    exists: fm.fileExists(atPath: roots.antigravityDirectory.path(percentEncoded: false))
                )
                discoverySourceRow(
                    agent: "claude",
                    title: "Claude Code",
                    pathURL: claudeProjects,
                    exists: fm.fileExists(atPath: claudeProjects.path(percentEncoded: false))
                )
                discoverySourceRow(
                    agent: "codex",
                    title: "Codex",
                    pathURL: roots.codexDirectory,
                    exists: fm.fileExists(atPath: roots.codexDirectory.path(percentEncoded: false))
                )
            }
        }
    }

    private func discoverySourceRow(agent: String, title: String, pathURL: URL, exists: Bool) -> some View {
        let displayPath = pathURL.path(percentEncoded: false).abbreviatingHome
        return SettingsRow(
            title: title,
            subtitle: displayPath,
            isMonospacedSubtitle: true,
            leadingIcon: { RoleGlyph(agent: agent, size: 24) }
        ) {
            SettingsStatusCapsule(ok: exists, text: exists ? "已就绪" : "未检测到目录")
        }
    }

    // MARK: - 5. 通知与数据 (Notifications & Storage)

    @ViewBuilder
    private var notificationsSections: some View {
        if matches(.notifications) {
            SettingsSectionGroup(title: "系统通知") {
                SettingsRow(
                    title: "后台运行需介入时发送通知",
                    actionLinkTitle: RunAttentionNotifier.shared.authorizationStatus == .denied ? "系统通知权限已关闭，前往系统设置开启…" : nil,
                    onActionLink: RunAttentionNotifier.shared.authorizationStatus == .denied ? {
                        RunAttentionNotifier.shared.openSystemNotificationSettings()
                    } : nil,
                    subtitle: "当运行进入待审阅合入、待选模型或集成失败时推送桌面提醒"
                ) {
                    SettingsBooleanPill(isOn: $notificationsEnabled)
                }

                SettingsRow(title: "程序坞图标待处理数量角标") {
                    SettingsBooleanPill(isOn: $dockBadgeEnabled)
                }
            }

            SettingsSectionGroup(title: "本地数据与模板") {
                let appSupport = store.runsDirectory.deletingLastPathComponent().path(percentEncoded: false)

                SettingsRow(
                    title: "托管运行数据库与自定义管线目录",
                    subtitle: appSupport.abbreviatingHome,
                    isMonospacedSubtitle: true
                ) {
                    SettingsActionPill(title: "在访达中显示") {
                        Platform.reveal(appSupport)
                    }
                }
            }
        }
        if matches(.storage) { StorageCleanupSection(store: store) }
        if matches(.templates) { TemplateManagementSection(store: store) }
    }

    // MARK: - 6. 关于 (About)

    @ViewBuilder
    private var aboutSections: some View {
        if matches(.about) {
            SettingsSectionGroup(title: "关于 Qiao") {
                SettingsRow(
                    title: "Qiao 多代理编排工作台",
                    subtitle: "原生 Swift 6 + SwiftUI 构建 · 兼容 macOS 15+"
                ) {
                    let info = Bundle.main.infoDictionary
                    let version = info?["CFBundleShortVersionString"] as? String
                    let build = info?["CFBundleVersion"] as? String
                    SettingsStaticBadge(symbol: "app", text: version.map { v in build.map { "\(v) (\($0))" } ?? v } ?? "未打包")
                }
                SettingsRow(title: "qiao 后端版本", subtitle: store.resolvedExecutableURL?.path(percentEncoded: false)) {
                    SettingsStaticBadge(symbol: "terminal", text: store.backendVersion ?? "未检测到版本")
                }

                SettingsRow(
                    title: "核心协作范式",
                    subtitle: "横向多阶段 DAG 管线 · 独立 Git 工作树并发编码 · 确定性集成校验与一键合入"
                ) {
                    SettingsStaticBadge(symbol: "checkmark.shield", text: "本地优先")
                }
            }
        }
    }

    private func copyWithFeedback(_ text: String, tag: String) {
        Platform.copy(text)
        copiedTag = tag
        Task { @MainActor in
            try? await Task.sleep(for: .seconds(1.5))
            if copiedTag == tag {
                copiedTag = nil
            }
        }
    }
}

// MARK: - Magpie-Style Reusable Building Blocks

private struct RolePreferenceRow: View {
    let role: String
    let models: [String]
    let preview: Bool
    @State private var preference: RoleModelPreference

    init(role: String, models: [String], preview: Bool) {
        self.role = role
        self.models = models
        self.preview = preview
        _preference = State(initialValue: preview ? .init() : .load(for: role))
    }

    var body: some View {
        SettingsRow(title: RoleStyle.name(role), leadingIcon: { RoleGlyph(agent: role, size: 24) }) {
            ViewThatFits(in: .horizontal) {
                HStack(spacing: Space.xl) { preferenceMenus }
                VStack(alignment: .trailing, spacing: Space.xs) { preferenceMenus }
            }
        }
        .onChange(of: preference) { _, new in if !preview { new.save(for: role) } }
    }

    @ViewBuilder
    private var preferenceMenus: some View {
        ModelMenu(title: "模型", models: models, selection: Binding(
            get: { preference.model.map(ModelSelectionChoice.specific) ?? .nativeDefault },
            set: { preference.model = $0.specificValue }), allowInherit: false, fillsWidth: true)
            .frame(width: 224, alignment: .leading)
        ModelMenu(title: "推理深度", models: RoleModelPreference.efforts(for: role), selection: Binding(
            get: { preference.effort.map(ModelSelectionChoice.specific) ?? .nativeDefault },
            set: { preference.effort = $0.specificValue }), allowInherit: false, fillsWidth: true)
            .frame(width: 160, alignment: .trailing)
    }
}

private struct StorageCleanupSection: View {
    let store: WorkbenchStore
    @State private var preview: StorageCleanupPreview?
    @State private var result: StorageCleanupResult?
    @State private var error: String?
    @State private var scanning = false
    @State private var cleaning = false
    @State private var showingWizard = false

    private func size(_ bytes: Int64) -> String {
        ByteCountFormatter.string(fromByteCount: bytes, countStyle: .file)
    }

    var body: some View {
        SettingsSectionGroup(title: "运行库存储与工作树清理") {
            SettingsRow(title: "Runs/ 总大小", subtitle: store.runsDirectory.path.abbreviatingHome) {
                HStack {
                    if scanning { ProgressView().controlSize(.small) }
                    if let preview { Text(size(preview.totalBytes)).monospacedDigit() }
                    SettingsActionPill(title: "刷新") { Task { await refresh() } }.disabled(scanning || cleaning)
                }
            }
            if let preview {
                ForEach(CleanupRunGroup.allCases, id: \.self) { group in
                    let rows = preview.candidates.filter { $0.group == group }
                    let count = rows.reduce(0) { $0 + $1.report.plannedWorktrees.count }
                    SettingsRow(title: group.rawValue, subtitle: "\(rows.count) 个可清理运行 · \(count) 棵工作树") {
                        Text(size(rows.reduce(0) { $0 + $1.report.plannedBytes })).monospacedDigit()
                    }
                }
                SettingsRow(title: "可回收 \(size(preview.plannedBytes))",
                            subtitle: "含工作树、私有引用和日志。待合入运行保留最新尝试。") {
                    SettingsActionPill(title: "预览清理…", prominent: true) { showingWizard = true }
                        .disabled(scanning || cleaning)
                }
            }
            if let result {
                SettingsRow(title: "已回收 \(size(result.reclaimedBytes))", subtitle: "移除了 \(result.worktrees) 棵工作树。") { EmptyView() }
                details(skipped: result.skipped, errors: result.errors)
            }
            if let error { Text(error).font(Typo.caption).foregroundStyle(.red).padding(Space.m) }
        }
        .task { await refresh() }
        .sheet(isPresented: $showingWizard) {
            if let preview {
                VStack(alignment: .leading, spacing: Space.m) {
                    Text("确认清理运行产物").font(Typo.title)
                    Text("\(preview.candidates.count) 个运行预计可回收 \(size(preview.plannedBytes))。确认后会重新检查运行状态和锁。")
                    ScrollView {
                        VStack(alignment: .leading, spacing: Space.s) {
                            ForEach(preview.candidates) { item in
                                DisclosureGroup {
                                    ForEach(item.report.plannedWorktrees + item.report.plannedRefs + item.report.plannedLogs, id: \.self) {
                                        Text($0).font(Typo.mono).textSelection(.enabled)
                                    }
                                } label: {
                                    Text("\(item.title) · \(item.group.rawValue) · \(size(item.report.plannedBytes))")
                                }
                            }
                            details(skipped: preview.skipped, errors: preview.errors)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    HStack {
                        if cleaning { ProgressView().controlSize(.small) }
                        Spacer()
                        Button("关闭", role: .cancel) { showingWizard = false }
                        Button("确认清理", role: .destructive) {
                            guard !cleaning else { return }
                            cleaning = true
                            Task {
                                do { result = try await store.applyStorageCleanup(preview) }
                                catch { self.error = error.localizedDescription }
                                showingWizard = false
                                cleaning = false
                                await refresh(clearError: false)
                            }
                        }
                        .disabled(preview.candidates.isEmpty)
                    }
                }
                .padding(Space.xl).frame(width: 530, height: 350)
                .disabled(cleaning).interactiveDismissDisabled(cleaning)
            }
        }
    }

    @ViewBuilder
    private func details(skipped: [String: String], errors: [String: String]) -> some View {
        if !skipped.isEmpty || !errors.isEmpty {
            DisclosureGroup("已跳过 \(skipped.count) 个运行，\(errors.count) 个错误") {
                ForEach(skipped.keys.sorted(), id: \.self) { Text("\($0) · \(skipped[$0] ?? "")") }
                ForEach(errors.keys.sorted(), id: \.self) { Text("\($0) · \(errors[$0] ?? "")").foregroundStyle(.red) }
            }
            .font(Typo.caption).textSelection(.enabled).padding(Space.s)
        }
    }

    private func refresh(clearError: Bool = true) async {
        guard !scanning else { return }
        scanning = true
        defer { scanning = false }
        if clearError { error = nil }
        do { preview = try await store.previewStorageCleanup() }
        catch is CancellationError { return }
        catch { preview = nil; self.error = error.localizedDescription }
    }
}

private struct TemplateManagementSection: View {
    let store: WorkbenchStore
    @State private var editing: SavedPipelineTemplate?
    @State private var renaming: SavedPipelineTemplate?
    @State private var deleting: SavedPipelineTemplate?
    @State private var name = ""
    @State private var error: String?

    var body: some View {
        SettingsSectionGroup(title: "管线模板管理") {
            if store.templateStore.templates.isEmpty {
                SettingsRow(title: "暂无自定义模板", subtitle: "在自定义编排中点击「存为预设」即可添加。") { EmptyView() }
            }
            ForEach(store.templateStore.templates) { item in
                SettingsRow(title: item.meta.name, subtitle: item.meta.summary) {
                    Menu("管理") {
                        Button("重命名…") { name = item.meta.name; renaming = item }
                        Button("编辑管线…") { editing = item }
                        Button("制作副本") { perform { _ = try store.templateStore.duplicate(id: item.id) } }
                        Button("导出 JSON…") {
                            let panel = NSSavePanel()
                            panel.allowedContentTypes = [.json]
                            panel.nameFieldStringValue = item.meta.name + ".json"
                            if panel.runModal() == .OK, let url = panel.url {
                                perform { try PipelineTemplateStore.export(item.pipeline, to: url) }
                            }
                        }
                        Divider()
                        Button("删除…", role: .destructive) { deleting = item }
                    }
                    .fixedSize()
                }
            }
            if let error { Text(error).font(Typo.caption).foregroundStyle(.red).padding(Space.m) }
        }
        .onAppear { store.templateStore.reload() }
        .sheet(item: $editing) { item in
            PipelineEditorView(store: store, initialPipeline: item.pipeline, editingTemplateID: item.id,
                               initialName: item.meta.name, initialSummary: item.meta.summary)
        }
        .alert("重命名模板", isPresented: Binding(get: { renaming != nil }, set: { if !$0 { renaming = nil } }), presenting: renaming) { item in
            TextField("模板名称", text: $name)
            Button("取消", role: .cancel) {}
            Button("保存") { perform { try store.templateStore.rename(id: item.id, name: name) } }
                .disabled(name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
        .confirmationDialog("删除此模板？", isPresented: Binding(get: { deleting != nil }, set: { if !$0 { deleting = nil } }),
                            titleVisibility: .visible, presenting: deleting) { item in
            Button("删除「\(item.meta.name)」", role: .destructive) { perform { try store.templateStore.delete(id: item.id) } }
        }
    }

    private func perform(_ action: () throws -> Void) {
        do { try action(); error = nil } catch { self.error = error.localizedDescription }
    }
}

struct SettingsSectionGroup<Content: View>: View {
    var title: String? = nil
    @ViewBuilder var content: () -> Content

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: Radius.card, style: .continuous)
        VStack(alignment: .leading, spacing: Space.s) {
            if let title, !title.isEmpty {
                Text(title)
                    .font(Typo.callout.weight(.medium))
                    .foregroundStyle(.secondary)
                    .padding(.leading, Space.xs)
            }

            _VariadicView.Tree(SettingsCardLayout()) {
                content()
            }
            .background(Palette.tile, in: shape)
            .overlay {
                shape.strokeBorder(Palette.tileStroke, lineWidth: 0.6)
            }
            .clipShape(shape)
        }
    }
}

private struct SettingsCardLayout: _VariadicView_MultiViewRoot {
    @Environment(\.displayScale) private var displayScale

    @ViewBuilder
    func body(children: _VariadicView.Children) -> some View {
        VStack(spacing: 0) {
            ForEach(Array(children.enumerated()), id: \.element.id) { index, child in
                child
                if index < children.count - 1 {
                    Rectangle()
                        .fill(Palette.hairline)
                        .frame(height: 1 / displayScale)
                }
            }
        }
    }
}

struct SettingsRow<Leading: View, Trailing: View>: View {
    let title: String
    var actionLinkTitle: String? = nil
    var onActionLink: (() -> Void)? = nil
    var subtitle: String? = nil
    var isMonospacedSubtitle: Bool = false
    var leadingIcon: (() -> Leading)?
    @ViewBuilder var trailing: () -> Trailing

    init(
        title: String,
        actionLinkTitle: String? = nil,
        onActionLink: (() -> Void)? = nil,
        subtitle: String? = nil,
        isMonospacedSubtitle: Bool = false,
        @ViewBuilder leadingIcon: @escaping () -> Leading,
        @ViewBuilder trailing: @escaping () -> Trailing
    ) {
        self.title = title
        self.actionLinkTitle = actionLinkTitle
        self.onActionLink = onActionLink
        self.subtitle = subtitle
        self.isMonospacedSubtitle = isMonospacedSubtitle
        self.leadingIcon = leadingIcon
        self.trailing = trailing
    }

    init(
        title: String,
        actionLinkTitle: String? = nil,
        onActionLink: (() -> Void)? = nil,
        subtitle: String? = nil,
        isMonospacedSubtitle: Bool = false,
        @ViewBuilder trailing: @escaping () -> Trailing
    ) where Leading == EmptyView {
        self.title = title
        self.actionLinkTitle = actionLinkTitle
        self.onActionLink = onActionLink
        self.subtitle = subtitle
        self.isMonospacedSubtitle = isMonospacedSubtitle
        self.leadingIcon = nil
        self.trailing = trailing
    }

    var body: some View {
        HStack(alignment: .center, spacing: Space.l) {
            if let leadingIcon {
                leadingIcon()
            }

            VStack(alignment: .leading, spacing: Space.xs) {
                Text(title)
                    .font(Typo.bodyEmphasis)
                    .foregroundStyle(.primary)

                if let actionLinkTitle, let onActionLink {
                    Button(action: onActionLink) {
                        Text(actionLinkTitle)
                            .font(Typo.callout)
                            .foregroundStyle(Color.accentColor)
                    }
                    .buttonStyle(.plain)
                }

                if let subtitle, !subtitle.isEmpty {
                    Text(subtitle)
                        .font(isMonospacedSubtitle ? Typo.callout.monospaced() : Typo.callout)
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                        .truncationMode(.middle)
                }
            }

            Spacer(minLength: Space.l)

            trailing()
        }
        .padding(.horizontal, Space.l)
        .padding(.vertical, Space.s)
        .frame(minHeight: 44)
    }
}

struct SettingsSegmentedPill<Value: Hashable>: View {
    let options: [(value: Value, label: String)]
    @Binding var selection: Value
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @AppStorage("io.qiao.reduceFlowMotion") private var reduceFlowMotion = false

    var body: some View {
        let trackShape = RoundedRectangle(cornerRadius: Radius.row, style: .continuous)
        HStack(spacing: 2) {
            ForEach(options, id: \.value) { option in
                let isSelected = selection == option.value
                let itemShape = RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
                Button {
                    withAnimation(reduceMotion || reduceFlowMotion ? nil : .snappy(duration: 0.14)) {
                        selection = option.value
                    }
                } label: {
                    Text(option.label)
                        .font(Typo.callout.weight(isSelected ? .semibold : .regular))
                        .foregroundStyle(isSelected ? Color.primary : Color.secondary)
                        .padding(.horizontal, Space.m)
                        .padding(.vertical, Space.xs)
                        .background {
                            if isSelected {
                                itemShape
                                    .fill(Palette.tile)
                                    .overlay {
                                        itemShape.strokeBorder(Palette.tileStroke, lineWidth: 0.5)
                                    }
                            }
                        }
                        .contentShape(itemShape)
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(isSelected ? .isSelected : [])
            }
        }
        .padding(2)
        .background(Palette.well, in: trackShape)
        .overlay {
            trackShape.strokeBorder(Palette.hairline, lineWidth: 0.6)
        }
    }
}

private struct WorkerProxySettings: View {
    let applied: () -> Void
    @State private var saved = WorkerProxyConfiguration.load()
    @State private var draft = WorkerProxyConfiguration.load()
    @State private var error: String?
    @State private var revealAddress = false

    var body: some View {
        SettingsSectionGroup(title: "Worker 网络") {
            SettingsRow(
                title: "Worker 代理",
                actionLinkTitle: saved.mode == nil ? nil : "恢复默认",
                onActionLink: saved.mode == nil ? nil : { apply(WorkerProxyConfiguration()) },
                subtitle: "直连会忽略环境代理和临时代理 CA 证书。设置同步至 \(WorkerProxyConfiguration.operatorConfigURL.path.abbreviatingHome)，供 App 和 CLI 使用。"
            ) {
                SettingsSegmentedPill(
                    options: [(.inherit, "跟随环境"), (.direct, "直连（忽略环境代理）"), (.custom, "自定义代理")],
                    selection: Binding<WorkerProxyConfiguration.Mode>(
                        get: { draft.mode ?? .inherit }, set: { draft.mode = $0 }
                    )
                )
            }

            if draft.mode == .custom {
                SettingsRow(title: "代理地址", subtitle: "支持 HTTP、HTTPS、SOCKS5 和 SOCKS5H") {
                    let containsCredentials = URLComponents(string: draft.url)?.user != nil
                    HStack(spacing: Space.s) {
                        Group {
                            if containsCredentials && !revealAddress {
                                SecureField("http://127.0.0.1:7890", text: $draft.url)
                            } else {
                                TextField("http://127.0.0.1:7890", text: $draft.url)
                            }
                        }
                        .textFieldStyle(.roundedBorder)
                        .font(Typo.mono)
                        .accessibilityLabel("代理地址")
                        .help("完整代理地址会保存在本机偏好设置和仅当前用户可读写的 config.toml 中。")
                        if containsCredentials {
                            Button {
                                revealAddress.toggle()
                            } label: {
                                Image(systemName: revealAddress ? "eye.slash" : "eye")
                            }
                            .buttonStyle(.borderless)
                            .accessibilityLabel(revealAddress ? "隐藏代理地址" : "显示代理地址")
                        }
                    }
                    .frame(maxWidth: 300)
                }
                SettingsRow(title: "NO_PROXY", subtitle: "用逗号分隔跳过代理的地址。留空沿用已有配置。") {
                    TextField("localhost,127.0.0.1", text: $draft.noProxy)
                        .textFieldStyle(.roundedBorder)
                        .font(Typo.mono)
                        .accessibilityLabel("NO_PROXY")
                        .frame(maxWidth: 300)
                }
            }

            if let error {
                Text(error).font(.callout).foregroundStyle(.red).textSelection(.enabled)
            }
            if draft != saved {
                SettingsRow(title: "未应用的更改", subtitle: "应用后，App 和 CLI 下次启动的 Worker 会使用此设置。") {
                    HStack(spacing: Space.s) {
                        SettingsActionPill(title: "还原") { draft = saved }
                        SettingsActionPill(title: "应用", prominent: true) { apply(draft) }
                    }
                }
            }
        }
        .onChange(of: draft) { _, _ in error = nil }
        .onChange(of: draft.mode) { _, _ in revealAddress = false }
    }

    private func apply(_ configuration: WorkerProxyConfiguration) {
        do {
            try configuration.save()
            saved = .load()
            draft = saved
            revealAddress = false
            error = nil
            applied()
        } catch {
            self.error = error.localizedDescription
        }
    }
}

private struct SettingsBooleanPill: View {
    @Binding var isOn: Bool

    var body: some View {
        // On/off is a switch on macOS, not a two-way segmented choice.
        Toggle("", isOn: $isOn)
            .toggleStyle(.switch)
            .labelsHidden()
            .controlSize(.small)
    }
}

private struct SettingsActionPill: View {
    let title: String
    var prominent: Bool = false
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
        Button(action: action) {
            Text(title)
                .font(Typo.callout.weight(prominent ? .semibold : .medium))
                .foregroundStyle(prominent ? Color.accentColor : Color.primary)
                .padding(.horizontal, Space.m)
                .padding(.vertical, Space.xs)
                .background(
                    prominent
                        ? Color.accentColor.opacity(hovering ? Tint.fill : Tint.subtle)
                        : (hovering ? Palette.sidebarSelection : Palette.well),
                    in: shape
                )
                .overlay {
                    shape.strokeBorder(prominent ? Color.accentColor.opacity(0.55) : Palette.tileStroke, lineWidth: 0.6)
                }
                .contentShape(shape)
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
    }
}

private struct SettingsStatusCapsule: View {
    let ok: Bool
    let text: String

    var body: some View {
        HStack(spacing: Space.xs) {
            Circle()
                .fill(ok ? Color.green : Color.secondary.opacity(0.55))
                .frame(width: 6, height: 6)
            Text(text)
                .font(Typo.callout.weight(.medium))
                .foregroundStyle(.primary)
                .lineLimit(1)
                .truncationMode(.tail)
        }
        .padding(.horizontal, Space.m)
        .padding(.vertical, Space.xs)
        .background(Palette.well, in: Capsule())
        .overlay {
            Capsule().strokeBorder(Palette.tileStroke, lineWidth: 0.6)
        }
    }
}

private struct SettingsStaticBadge: View {
    let symbol: String
    let text: String

    var body: some View {
        HStack(spacing: Space.xs) {
            Image(systemName: symbol)
                .font(Typo.sectionHeader)
                .foregroundStyle(.secondary)
            Text(text)
                .font(Typo.callout.weight(.medium))
                .foregroundStyle(.secondary)
        }
        .padding(.horizontal, Space.s)
        .padding(.vertical, Space.xs)
        .background(Palette.well, in: Capsule())
        .overlay {
            Capsule().strokeBorder(Palette.hairline, lineWidth: 0.6)
        }
    }
}

private struct SettingsCopyIconButton: View {
    let copied: Bool
    var disabled: Bool = false
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: copied ? "checkmark" : "doc.on.doc")
                .font(Typo.callout.weight(.medium))
                .foregroundStyle(copied ? Color.green : Color.secondary)
                .frame(width: 24, height: 24)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(disabled)
        .help(copied ? "已复制" : "复制")
    }
}

// MARK: - Menu Commands

private struct QiaoCommandContext: FocusedValueKey {
    typealias Value = Self
    let store: WorkbenchStore
    let ui: UIState
    let hasSidebar: Bool
}

private extension FocusedValues {
    var qiaoCommandContext: QiaoCommandContext? {
        get { self[QiaoCommandContext.self] }
        set { self[QiaoCommandContext.self] = newValue }
    }
}

private struct DiffFindKey: FocusedValueKey {
    typealias Value = UIState
}

extension FocusedValues {
    var diffFindUI: UIState? {
        get { self[DiffFindKey.self] }
        set { self[DiffFindKey.self] = newValue }
    }
}

public extension View {
    func qiaoCommandContext(store: WorkbenchStore, ui: UIState, hasSidebar: Bool) -> some View {
        focusedSceneValue(\.qiaoCommandContext, QiaoCommandContext(store: store, ui: ui, hasSidebar: hasSidebar))
    }

    internal func readOnlyReplayCommands() -> some View {
        focusedSceneValue(\.qiaoCommandContext, nil)
    }
}

public struct QiaoCommands: Commands {
    @FocusedValue(\.qiaoCommandContext) private var context
    @FocusedValue(\.diffFindUI) private var diffUI
    @FocusedValue(\.sidebarRunNavigation) private var sidebarRunNavigation

    public init() {}

    public var body: some Commands {
        CommandGroup(replacing: .newItem) {
            Button("新建运行…") { context?.ui.openComposer() }
                .keyboardShortcut("n")
                .disabled(context?.hasSidebar != true)
            Button("自主编排运行…") { context?.ui.openComposer(initialMode: "auto") }
                .keyboardShortcut("n", modifiers: [.command, .shift])
                .disabled(context?.hasSidebar != true)
            Divider()
            Button("打开运行数据库…") {
                if let context { Platform.openDatabase(into: context.store) }
            }
            .keyboardShortcut("o")
            .disabled(context?.hasSidebar != true)
            Button("打开运行记录 (.qiaorun)…") { context?.ui.archiveOpenToken += 1 }
                .keyboardShortcut("o", modifiers: [.command, .shift])
                .disabled(context?.store.backendCapabilities.contains(.inspectBundle) != true)
        }

        CommandMenu("运行") {
            if let context { runActions(context) }
        }

        CommandGroup(after: .sidebar) {
            let sheet = diffUI ?? context?.ui.presentedDiffUI
            Button(sheet == nil ? "搜索运行…" : "在差异中查找…") {
                if let context { context.ui.focusFind(in: diffUI) }
                else { diffUI?.diffSearchFocusToken += 1 }
            }
            .keyboardShortcut("f")
            .disabled(context?.hasSidebar != true && sheet == nil)
            Button("上一个运行") { sidebarRunNavigation?.previous?() }
                .keyboardShortcut(.upArrow, modifiers: [.command, .option])
                .disabled(sidebarRunNavigation?.previous == nil)
            Button("下一个运行") { sidebarRunNavigation?.next?() }
                .keyboardShortcut(.downArrow, modifiers: [.command, .option])
                .disabled(sidebarRunNavigation?.next == nil)
            if let context {
                let active = context.ui.activeWorkspace(primaryStore: context.store)
                Button("回到主页") {
                    context.ui.activePane = .primary
                    context.store.selectedRunID = nil
                    context.ui.closeExternalSession()
                }
                .keyboardShortcut("h", modifiers: [.command, .shift])
                .disabled(!context.hasSidebar)

                Divider()
                Button("流程") { active.ui.mode = .flow }
                    .keyboardShortcut("1")
                Button("活动") { active.ui.mode = .activity }
                    .keyboardShortcut("2")
                if active.store.backendCapabilities.contains(.timeline) {
                    Button("回放") { active.ui.mode = .flight }
                        .keyboardShortcut("3")
                }
                Button(active.ui.isFlowFitToWidth ? "流程画布恢复 100%" : "流程画布适应宽度") {
                    active.ui.isFlowFitToWidth.toggle()
                }
                .keyboardShortcut("0")
                .disabled(active.ui.mode != .flow || active.store.selectedRun == nil || active.store.snapshot == nil)
                Divider()
                Button(active.ui.isShowingInspector ? "隐藏详情面板" : "显示详情面板") {
                    if active.ui.isShowingInspector {
                        active.ui.dismissInspector(in: active.store)
                    } else {
                        active.ui.isShowingInspector = true
                    }
                }
                .keyboardShortcut("i", modifiers: [.command, .option])

                Button("在窗口中查看差异…") {
                    if let taskID = active.store.selectedTaskID,
                       let runID = active.store.selectedRunID {
                        active.ui.diffSheet = DiffSheetItem(id: taskID, runID: runID)
                    }
                }
                .keyboardShortcut("d")
                .disabled(!canOpenDiff(in: active.store))
            }
        }
    }

    private func canOpenDiff(in store: WorkbenchStore) -> Bool {
        guard let tid = store.selectedTaskID else { return false }
        if store.taskReviews[tid] != nil { return true }
        if let live = store.liveTaskWork[tid], !live.liveDiff.isEmpty { return true }
        return false
    }

    @ViewBuilder
    private func runActions(_ context: QiaoCommandContext) -> some View {
        let primaryStore = context.store
        let primaryUI = context.ui
        let active = primaryUI.activeWorkspace(primaryStore: primaryStore)
        let store = active.store
        let ui = active.ui

        Group {
            Button("刷新") { Task { await store.manualRefresh() } }
                .keyboardShortcut("r")
                .disabled(store.selectedRun == nil)
            Button("重新扫描本机 Agent 会话") { Task { await primaryStore.refreshExternalAgentProjects() } }
            Button("启动后台执行器…") { ui.startingRun = store.selectedRun }
                .keyboardShortcut("r", modifiers: [.command, .shift])
                .disabled(store.snapshot?.tasks.contains { $0.isNative || $0.isIntegrator || ParsedTaskInstruction.parse($0.instruction).isDispatchPlanner } != true)
            Button("恢复后台执行器") { Task { await store.resumeDriver() } }
                .disabled(store.savedRunConfig == nil)
        }
        if context.hasSidebar {
            Divider()
            Button("重命名…") {
                if let id = primaryStore.selectedRunID {
                    primaryUI.renamingRunID = id
                }
            }
            .disabled(primaryStore.selectedRun == nil)
            Button(primaryStore.selectedRun?.isPinned == true ? "取消置顶" : "置顶") {
                if let id = primaryStore.selectedRunID {
                    primaryStore.togglePinRun(id)
                }
            }
            .keyboardShortcut("p", modifiers: [.command, .option])
            .disabled(primaryStore.selectedRun == nil)
            Button(primaryStore.selectedRun?.isUnread == true ? "标为已读" : "标为未读") {
                if let id = primaryStore.selectedRunID {
                    primaryStore.toggleUnreadRun(id)
                }
            }
            .disabled(primaryStore.selectedRun == nil)
            Button(primaryStore.selectedRun?.isArchived == true ? "取消归档" : "归档") {
                if let run = primaryStore.selectedRun {
                    if !run.isArchived && primaryUI.splitPane?.id == run.id {
                        primaryUI.closeSplit(in: primaryStore)
                    }
                    primaryStore.toggleArchiveRun(run.id)
                }
            }
            .keyboardShortcut("a", modifiers: [.command, .option])
            .disabled(primaryStore.selectedRun == nil)
        }
        Group {
            Divider()
            Button("复制 MCP 连接命令") {
                if let command = store.mcpCommandString(forRole: "agy") {
                    ui.copy(command, feedback: "已复制 MCP 连接命令")
                }
            }
            .keyboardShortcut("c", modifiers: [.command, .shift])
            .disabled(store.selectedRun == nil)
            if primaryUI.splitPane != nil {
                Button("关闭分屏") {
                    primaryUI.closeSplit(in: primaryStore)
                }
            }
            Divider()
            Button("取消运行…") { ui.cancellingRun = store.selectedRun }
                .keyboardShortcut(".")
                .disabled(!["pending", "running", "failed"].contains(store.snapshot?.status ?? ""))
            if context.hasSidebar {
                Button("删除运行…", role: .destructive) {
                    primaryUI.deletingRun = primaryStore.selectedRun
                }
                .disabled(primaryStore.selectedRun == nil)
            }
        }
    }
}
