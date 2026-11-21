import QiaoKit
import SwiftUI

private let backendConfigurationChanged = Notification.Name("io.qiao.backendConfigurationChanged")

@MainActor
private func applyBackendConfiguration(to store: WorkbenchStore) {
    NotificationCenter.default.post(name: backendConfigurationChanged, object: store)
    Task { await store.reloadBackendConfiguration() }
}

extension View {
    func observeBackendConfiguration(for store: WorkbenchStore) -> some View {
        onReceive(NotificationCenter.default.publisher(for: backendConfigurationChanged)) { change in
            guard !store.isPreview, (change.object as? WorkbenchStore) !== store else { return }
            Task { await store.reloadBackendConfiguration() }
        }
    }
}

public struct QiaoSettingsView: View {
    @Bindable var store: WorkbenchStore

    public init(store: WorkbenchStore) {
        self.store = store
    }

    public var body: some View {
        TabView {
            GeneralSettings(store: store)
                .tabItem { Label("通用", systemImage: "gearshape") }
            EnvironmentSettings(store: store)
                .tabItem { Label("代理", systemImage: "person.2") }
        }
        .frame(width: 540)
    }
}

private struct GeneralSettings: View {
    @Bindable var store: WorkbenchStore
    @AppStorage(BackendLocator.userDefaultsKey) private var customPath = ""

    var body: some View {
        Form {
            Section {
                LabeledContent("qiao 可执行文件") {
                    HStack {
                        Text(store.resolvedExecutableURL?.path(percentEncoded: false).abbreviatingHome ?? "未找到")
                            .font(.system(size: 11.5, design: .monospaced))
                            .foregroundStyle(store.resolvedExecutableURL == nil ? .red : .secondary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .textSelection(.enabled)
                        Button("选择…") {
                            if let url = Platform.chooseFile(title: "选择 qiao 可执行文件") {
                                customPath = url.path(percentEncoded: false)
                            }
                        }
                    }
                }
                if !customPath.isEmpty {
                    LabeledContent("") {
                        Button("恢复自动检测") { customPath = "" }
                            .buttonStyle(.link)
                    }
                }
            } footer: {
                Text("留空时依次查找应用内置、当前 Cargo 工作区和 PATH。")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Section {
                LabeledContent("运行数据") {
                    Button("在访达中显示") {
                        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
                            .appendingPathComponent("Qiao", isDirectory: true)
                        Platform.reveal(base.path(percentEncoded: false))
                    }
                }
            }
        }
        .formStyle(.grouped)
        .frame(height: 260)
        .onChange(of: customPath) { _, _ in
            applyBackendConfiguration(to: store)
        }
    }
}

private struct EnvironmentSettings: View {
    @Bindable var store: WorkbenchStore

    var body: some View {
        Form {
            Section {
                ForEach(rows, id: \.id) { row in
                    HStack(spacing: 12) {
                        RoleGlyph(agent: row.id, size: 28)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(RoleStyle.name(row.id))
                                .font(.callout.weight(.medium))
                            Text(row.detail)
                                .font(.system(size: 11, design: row.isPath ? .monospaced : .default))
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                .truncationMode(.middle)
                        }
                        Spacer()
                        Text(row.status)
                            .font(.caption)
                            .foregroundStyle(row.ok ? .green : .secondary)
                    }
                    .padding(.vertical, 2)
                }
            } footer: {
                HStack {
                    Text("Codex 与 Claude 由 Qiao 直接调用；AGY 通过 MCP 主动领取任务。")
                    Spacer()
                    Button("重新检测") {
                        store.refreshExecutableLocation()
                        Task { await store.refreshEnvironmentDiagnostics() }
                    }
                    .controlSize(.small)
                }
                .font(.caption)
                .foregroundStyle(.secondary)
            }
            CatalogSettings(store: store)
        }
        .formStyle(.grouped)
        .frame(height: 510)
    }

    private struct Row {
        let id: String
        let detail: String
        let isPath: Bool
        let status: String
        let ok: Bool
    }

    private var rows: [Row] {
        if let agents = store.inventory?.agents, !agents.isEmpty {
            return agents.filter { $0.adapter != "builtin" }.map { agent in
                if agent.adapter == "mcp" {
                    let online = !agent.sessions.isEmpty
                    return Row(
                        id: agent.id,
                        detail: agent.executable?.abbreviatingHome ?? RoleStyle.kind(agent.adapter),
                        isPath: agent.executable != nil,
                        status: online ? "已连接" : "未连接",
                        ok: online
                    )
                }
                return Row(
                    id: agent.id,
                    detail: agent.executable?.abbreviatingHome ?? "未安装",
                    isPath: agent.executable != nil,
                    status: agent.executable != nil ? "可用" : "缺失",
                    ok: agent.executable != nil
                )
            }
        }
        return store.discoveredTools.map {
            Row(id: $0.id, detail: $0.executable?.abbreviatingHome ?? "未安装", isPath: $0.executable != nil,
                status: $0.executable != nil ? "可用" : "缺失", ok: $0.executable != nil)
        }
    }
}

private struct CatalogSettings: View {
    let store: WorkbenchStore
    @State private var saved = ModelCatalogConfiguration.load()
    @State private var draft = ModelCatalogConfiguration.load()
    @State private var error: String?

    var body: some View {
        Section("模型目录") {
            Picker("来源", selection: $draft.source) {
                Text("跟随启动环境").tag(ModelCatalogConfiguration.Source.environment)
                Text("原生 CLI").tag(ModelCatalogConfiguration.Source.native)
                Text("Magpie").tag(ModelCatalogConfiguration.Source.magpie)
                Text("自定义 JSON").tag(ModelCatalogConfiguration.Source.file)
            }
            if draft.source == .magpie || draft.source == .file {
                LabeledContent(draft.source == .magpie ? "Magpie CLI" : "目录文件") {
                    TextField("绝对路径", text: $draft.path)
                        .textFieldStyle(.roundedBorder)
                    Button("选择…") {
                        let title = draft.source == .magpie ? "选择 Magpie 可执行文件" : "选择模型目录 JSON"
                        if let url = Platform.chooseFile(title: title) {
                            draft.path = url.path(percentEncoded: false)
                        }
                    }
                }
            }
            if let error {
                Text(error).font(.caption).foregroundStyle(.red)
            }
            HStack {
                Text("新启动的执行器会使用这个目录，已启动的执行器沿用原设置。")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
                Button("应用") {
                    do {
                        try draft.save()
                        saved = .load()
                        draft = saved
                        error = nil
                        applyBackendConfiguration(to: store)
                    } catch {
                        self.error = error.localizedDescription
                    }
                }
                .disabled(draft == saved)
            }
        }
        .onChange(of: draft) { _, _ in error = nil }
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

public extension View {
    func qiaoCommandContext(store: WorkbenchStore, ui: UIState, hasSidebar: Bool) -> some View {
        focusedSceneValue(\.qiaoCommandContext, QiaoCommandContext(store: store, ui: ui, hasSidebar: hasSidebar))
    }
}

public struct QiaoCommands: Commands {
    @FocusedValue(\.qiaoCommandContext) private var context

    public init() {}

    public var body: some Commands {
        CommandGroup(replacing: .newItem) {
            Button("新建运行…") { context?.ui.openComposer() }
                .keyboardShortcut("n")
                .disabled(context?.hasSidebar != true)
            Button("打开运行数据库…") {
                if let context { Platform.openDatabase(into: context.store) }
            }
                .keyboardShortcut("o")
                .disabled(context?.hasSidebar != true)
        }

        CommandMenu("运行") {
            if let context { runActions(context) }
        }

        CommandGroup(after: .sidebar) {
            if let context {
                let ui = context.ui
                Button("流程") { ui.mode = .flow }
                    .keyboardShortcut("1")
                Button("活动") { ui.mode = .activity }
                    .keyboardShortcut("2")
                Divider()
                Button(ui.isShowingInspector ? "隐藏详情面板" : "显示详情面板") {
                    if ui.isShowingInspector {
                        ui.dismissInspector(in: context.store)
                    } else {
                        ui.isShowingInspector = true
                    }
                }
                .keyboardShortcut("i", modifiers: [.command, .option])
            }
        }
    }

    @ViewBuilder
    private func runActions(_ context: QiaoCommandContext) -> some View {
        let store = context.store
        let ui = context.ui
        Group {
            Button("刷新") { Task { await store.manualRefresh() } }
                .keyboardShortcut("r")
                .disabled(store.selectedRun == nil)
            Button("启动后台执行器…") { ui.startingRun = store.selectedRun }
                .keyboardShortcut("r", modifiers: [.command, .shift])
                .disabled(store.snapshot?.project == nil)
            Button("恢复后台执行器") { Task { await store.resumeDriver() } }
                .disabled(store.savedRunConfig == nil)
        }
        if context.hasSidebar {
            Divider()
            Button("重命名…") {
                if let id = store.selectedRunID {
                    ui.renamingRunID = id
                }
            }
            .disabled(store.selectedRun == nil)
            Button(store.selectedRun?.isPinned == true ? "取消置顶" : "置顶") {
                if let id = store.selectedRunID {
                    store.togglePinRun(id)
                }
            }
            .keyboardShortcut("p", modifiers: [.command, .option])
            .disabled(store.selectedRun == nil)
            Button(store.selectedRun?.isUnread == true ? "标为已读" : "标为未读") {
                if let id = store.selectedRunID {
                    store.toggleUnreadRun(id)
                }
            }
            .disabled(store.selectedRun == nil)
            Button(store.selectedRun?.isArchived == true ? "取消归档" : "归档") {
                if let run = store.selectedRun {
                    if !run.isArchived && ui.splitPane?.id == run.id {
                        ui.closeSplit()
                    }
                    store.toggleArchiveRun(run.id)
                }
            }
            .keyboardShortcut("a", modifiers: [.command, .option])
            .disabled(store.selectedRun == nil)
        }
        Group {
            Divider()
            Button("复制 MCP 连接命令") {
                if let command = store.mcpCommandString(forRole: "agy") {
                    Platform.copy(command)
                }
            }
            .keyboardShortcut("c", modifiers: [.command, .shift])
            .disabled(store.selectedRun == nil)
            if ui.splitPane != nil {
                Button("关闭分屏") {
                    ui.closeSplit()
                }
            }
            Divider()
            Button("取消运行…") { ui.cancellingRun = store.selectedRun }
                .keyboardShortcut(".")
                .disabled(!["pending", "running", "failed"].contains(store.snapshot?.status ?? ""))
            if context.hasSidebar {
                Button("删除运行…", role: .destructive) {
                    ui.deletingRun = store.selectedRun
                }
                .disabled(store.selectedRun == nil)
            }
        }
    }
}
