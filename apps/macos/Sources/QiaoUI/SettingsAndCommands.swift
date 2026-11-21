import QiaoKit
import SwiftUI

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
            store.refreshExecutableLocation()
            Task { await store.refreshEnvironmentDiagnostics() }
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
        }
        .formStyle(.grouped)
        .frame(height: 320)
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

// MARK: - Menu Commands

public struct QiaoCommands: Commands {
    let store: WorkbenchStore
    let ui: UIState

    public init(store: WorkbenchStore, ui: UIState) {
        self.store = store
        self.ui = ui
    }

    public var body: some Commands {
        CommandGroup(replacing: .newItem) {
            Button("新建运行…") { ui.isPresentingComposer = true }
                .keyboardShortcut("n")
            Button("打开运行数据库…") { Platform.openDatabase(into: store) }
                .keyboardShortcut("o")
        }

        CommandMenu("运行") {
            Button("刷新") { Task { await store.manualRefresh() } }
                .keyboardShortcut("r")
                .disabled(store.selectedRun == nil)
            Button("启动后台执行器…") { ui.isPresentingStartDriver = true }
                .keyboardShortcut("r", modifiers: [.command, .shift])
                .disabled(store.snapshot?.project == nil)
            Button("恢复后台执行器") { Task { await store.resumeDriver() } }
                .disabled(store.savedRunConfig == nil)
            Divider()
            Button("复制 MCP 连接命令") {
                if let command = store.mcpCommandString(forRole: "agy") {
                    Platform.copy(command)
                }
            }
            .keyboardShortcut("c", modifiers: [.command, .shift])
            .disabled(store.selectedRun == nil)
            Divider()
            Button("取消运行…") { ui.isConfirmingCancel = true }
                .keyboardShortcut(".")
                .disabled(!["pending", "running", "failed"].contains(store.snapshot?.status ?? ""))
        }

        CommandGroup(after: .sidebar) {
            Button("流程") { ui.mode = .flow }
                .keyboardShortcut("1")
            Button("活动") { ui.mode = .activity }
                .keyboardShortcut("2")
            Divider()
            Button(ui.isShowingInspector ? "隐藏详情面板" : "显示详情面板") {
                if ui.isShowingInspector {
                    ui.dismissInspector(in: store)
                } else {
                    ui.isShowingInspector = true
                }
            }
            .keyboardShortcut("i", modifiers: [.command, .option])
        }
    }
}
