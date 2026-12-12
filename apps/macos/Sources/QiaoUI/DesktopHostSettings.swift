import Foundation
import QiaoKit
import SwiftUI

/// Use the bundled CLI for both profile edits and probes. No persistent
/// connection is required from Qiao's settings window.
struct DesktopHostSettings: View {
    let store: WorkbenchStore
    @State private var agent = "agy-app"
    @State private var projectID = ""
    @State private var existingIDs: [String] = []
    @State private var projectNames: [String: String] = [:]
    @State private var status = "尚未检测"
    @State private var note = ""
    @State private var failed = false
    @State private var busy = false
    @State private var probe: Process?
    @State private var removing = false
    @State private var confirming = false
    @State private var approvingPickup = false
    @State private var confirmingPickup = false

    private var agy: Bool { agent == "agy-app" }
    private var trimmedID: String { projectID.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var unavailable: Bool { store.isPreview || store.resolvedExecutableURL == nil }

    var body: some View {
        SettingsSectionGroup(title: "桌面接单") {
            SettingsRow(title: "桌面助手", subtitle: status) {
                SettingsSegmentedPill(
                    options: TaskWire.desktopAgents.map { (value: $0, label: RoleStyle.name($0)) },
                    selection: $agent
                ).disabled(busy)
            }
            if agy {
                SettingsRow(title: "Antigravity App 项目 ID", subtitle: "通过 Sidecar 自动开启接单对话") {
                    HStack {
                        TextField("项目 ID", text: $projectID)
                            .textFieldStyle(.roundedBorder).frame(width: 185)
                        if existingIDs.isEmpty {
                            SettingsActionPill(title: "选择项目") { Task { await run(["projects", "--with-names"]) } }
                                .help("读取本机 Antigravity App 项目名称、ID 和已有绑定")
                        } else {
                            Menu("选择项目") {
                                ForEach(existingIDs, id: \.self) { id in
                                    Button(projectNames[id].map { "\($0) · \(id)" } ?? id) { projectID = id }
                                }
                                Divider()
                                Button("重新查找") { Task { await run(["projects", "--with-names"]) } }
                            }.fixedSize()
                        }
                    }.disabled(busy || unavailable)
                }
            }
            SettingsRow(title: agy ? "接单服务和 MCP" : "MCP 接单工具（实验性）",
                        subtitle: agy ? "保存后重启 Antigravity App，再检查专用项目权限。" :
                            "需另设定时接单、Dot 事件订阅或 Claude Code Channel。") {
                HStack {
                    SettingsActionPill(title: "刷新") { Task { await run(["status"]) } }
                    SettingsActionPill(title: "移除") { removing = true; confirming = true }
                    SettingsActionPill(title: "配置", prominent: true) { removing = false; confirming = true }
                        .disabled(agy && trimmedID.isEmpty)
                }.disabled(busy || unavailable)
            }
            if agy {
                SettingsRow(title: "专用项目权限", subtitle: "仅领取任务和回传结果。移除配置前可先撤销。") {
                    HStack {
                        SettingsActionPill(title: "检查权限") {
                            Task { await run(["access", "--project-id", trimmedID]) }
                        }
                        SettingsActionPill(title: "允许接单") { approvingPickup = true; confirmingPickup = true }
                        SettingsActionPill(title: "撤销") { approvingPickup = false; confirmingPickup = true }
                    }.disabled(busy || unavailable || trimmedID.isEmpty)
                }
                .confirmationDialog(approvingPickup ? "持续允许专用项目接单？" : "撤销专用项目的两项接单权限？",
                                    isPresented: $confirmingPickup, titleVisibility: .visible) {
                    Button(approvingPickup ? "允许接单" : "撤销权限", role: approvingPickup ? nil : .destructive) {
                        let args = ["access", "--project-id", trimmedID, approvingPickup ? "--grant" : "--revoke"]
                        Task { await run(args) }
                    }
                } message: {
                    Text("关联项目 ID  \(trimmedID)\n\nclaim_job  领取任务，读取指令和副本路径\nfinish_job  回传结果\n\n原项目、全局设置和其他工具的权限保持不变。")
                }
            }
            SettingsRow(title: "验收", subtitle: "测试会使用宿主额度。浏览器测试只打开本机临时页面。") {
                if let probe {
                    SettingsActionPill(title: "停止等待") { if probe.isRunning { probe.terminate() } }
                } else {
                    HStack {
                        SettingsActionPill(title: "测试接单") { Task { await run(["probe"]) } }
                        SettingsActionPill(title: "测试浏览器") { Task { await run(["probe", "--browser"]) } }
                    }.disabled(busy || unavailable)
                }
            }
            if !note.isEmpty {
                Text(note).font(.caption).foregroundStyle(failed ? Color.red : Color.secondary)
                    .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading).padding(12)
            }
        }
        .task(id: agent) {
            note = ""
            status = store.isPreview ? "预览，不启动服务" : "尚未检测"
            if !unavailable { await run(["status"]) }
        }
        .confirmationDialog(removing ? "移除 Qiao 的接单配置？" : "为 \(RoleStyle.name(agent)) 配置接单？",
                            isPresented: $confirming, titleVisibility: .visible) {
            Button(removing ? "移除" : "保存配置", role: removing ? .destructive : nil) {
                var args = ["setup", removing ? "--remove" : "--write"]
                if agy && !removing { args += ["--project-id", trimmedID] }
                Task { await run(args) }
            }
        } message: {
            Text(agy ? "更新 ~/.gemini/config 下的 Qiao Sidecar、项目与 MCP 配置。接单后宿主可读取任务指令和副本路径。" :
                "更新宿主用户配置中的 qiao_desktop 服务。接单后宿主可读取任务指令和副本路径。")
        }
    }

    @MainActor
    private func run(_ action: [String]) async {
        guard !busy, !store.isPreview, let exe = store.resolvedExecutableURL else { return }
        let isProbe = action.first == "probe"
        busy = true
        failed = false
        note = isProbe ? "正在等待助手完成测试…" : ""
        defer { busy = false; probe = nil }

        let process = Process()
        process.executableURL = exe
        process.arguments = ["app", "--host", String(agent.dropLast(4))] + action
        process.standardInput = FileHandle.nullDevice
        let output = Pipe()
        process.standardOutput = output
        process.standardError = output
        do {
            try process.run()
            if isProbe { probe = process }
            let data = await Task.detached(priority: .utility) {
                output.fileHandleForReading.readDataToEndOfFile()
            }.value
            process.waitUntilExit()
            if process.terminationReason == .uncaughtSignal {
                note = "已停止等待，接单凭据失效。请核对宿主是否仍在运行。"
            } else if process.terminationStatus != 0 {
                failed = true
                note = String(decoding: data.prefix(1800), as: UTF8.self)
            } else if action.first == "projects" {
                let projects = try JSONDecoder().decode(ProjectList.self, from: data)
                existingIDs = projects.project_ids
                projectNames = projects.project_names
                note = existingIDs.isEmpty ? "请先在 Antigravity App 中创建项目，或手动填写项目 ID。" :
                    "请在「选择项目」中核对接单项目。"
            } else if action.first == "access" {
                let access = try JSONDecoder().decode(PickupAccess.self, from: data)
                if access.changed {
                    note = access.configured ? "已允许领取和回传，可直接测试接单。若宿主仍未加载权限，再重启 Antigravity App。" :
                        "已撤销两项接单权限。已在运行的任务请到宿主中核对。"
                } else if access.blocked {
                    note = "项目中有要求询问或拒绝的规则，自动接单可能受阻。"
                } else if access.configured {
                    note = "专用项目已配置领取和回传权限。"
                } else {
                    note = access.partial ? "专用项目仅配置了一项接单权限。" : "专用项目尚未配置领取和回传权限。"
                }
            } else if action.first == "status" {
                let result = try JSONDecoder().decode(HostStatus.self, from: data)
                let connection = agy ? (result.sidecar ? "接单服务在线" : "接单服务未连接")
                    : (result.events == true ? "事件订阅已连接" : result.waiting ? "正在接单" : "等待接单程序")
                status = connection + (result.mcp ? " · MCP 在线" : " · MCP 未连接")
            } else if isProbe {
                note = action.contains("--browser")
                    ? "验收页交互和回传成功。请在宿主活动中核对实际浏览器。" : "接单和回传成功。"
            } else {
                note = "配置已更新，请重启宿主并刷新接单状态。"
            }
        } catch {
            failed = true
            note = error.localizedDescription
        }
    }

    private struct ProjectList: Decodable {
        let project_ids: [String]
        let project_names: [String: String]
    }

    private struct PickupAccess: Decodable {
        let configured: Bool
        let partial: Bool
        let blocked: Bool
        let changed: Bool
    }

    private struct HostStatus: Decodable {
        let sidecar: Bool
        let mcp: Bool
        let waiting: Bool
        let events: Bool?
    }
}
