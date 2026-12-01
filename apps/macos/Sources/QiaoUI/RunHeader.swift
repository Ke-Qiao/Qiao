import QiaoKit
import SwiftUI

struct RunView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let run: RunRecord
    let snapshot: SnapshotWire
    var onActivatePane: (() -> Void)? = nil

    var body: some View {
        VStack(spacing: 0) {
            RunHeader(store: store, ui: ui, run: run, snapshot: snapshot)
                .id(run.id)
                .padding(.horizontal, 28)
                .padding(.top, 20)
                .padding(.bottom, 8)
                .contentShape(Rectangle())

            switch ui.mode {
            case .flow:
                if let first = onboardingTask {
                    MCPConnectionGuide(store: store, ui: ui, run: run, task: first)
                        .id(first.id)
                        .id(run.id)
                        .padding(.horizontal, 24)
                }
                FlowView(store: store, ui: ui, snapshot: snapshot, onActivatePane: onActivatePane)
            case .activity:
                ActivityView(store: store, ui: ui, snapshot: snapshot, events: store.events, onActivatePane: onActivatePane)
            }
        }
        .background(Palette.canvas)
        .safeAreaInset(edge: .bottom, spacing: 0) {
            if let integrator = readyIntegrator {
                ApprovalBar(store: store, ui: ui, integrator: integrator, project: snapshot.project)
                    .id(run.id)
                    .padding(.bottom, 20)
                    .padding(.horizontal, 24)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
            }
        }
        .animation(.smooth(duration: 0.3), value: readyIntegrator?.id)
        .simultaneousGesture(TapGesture().onEnded { onActivatePane?() })
    }

    private var readyIntegrator: TaskWire? {
        snapshot.approvalTask(events: store.events)
    }

    var onboardingTask: TaskWire? {
        guard store.hasSessionSample || store.isPreview else { return nil }
        let awaiting = Set(store.modelPolicy?.awaiting.map(\.taskID) ?? [])
        guard let first = snapshot.readyTasks.first(where: { !awaiting.contains($0.id) }),
              !first.isNative, first.adapterKind == "mcp",
              !store.sessions.contains(where: { $0.agent == first.agent }) else { return nil }
        return first
    }
}

struct RunHeader: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let run: RunRecord
    let snapshot: SnapshotWire

    @State private var showsAllAlerts = false

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            breadcrumb

            VStack(alignment: .leading, spacing: 4) {
                Text(headlineText)
                    .font(.system(size: 21, weight: .semibold))
                    .lineLimit(2)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)

                if let subtitle = customTitleRequestSubtitle {
                    Text(subtitle)
                        .font(.callout)
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                        .textSelection(.enabled)
                }
            }

            HStack(spacing: 12) {
                ProgressStrip(tasks: snapshot.tasks)
                    .frame(width: min(CGFloat(snapshot.tasks.count) * 26, 200))
                Text(progressText)
                    .font(.callout)
                    .monospacedDigit()
                    .foregroundStyle(.secondary)
                Spacer(minLength: 0)
            }

            let alerts = attentions
            if alerts.count > 1 {
                DisclosureGroup("需处理 \(alerts.count) 项", isExpanded: $showsAllAlerts) {
                    ScrollView {
                        VStack(alignment: .leading, spacing: 4) {
                            ForEach(alerts) { AttentionLine(attention: $0) }
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .frame(maxHeight: 140)
                    .fixedSize(horizontal: false, vertical: true)
                }
                .font(.callout.weight(.medium))
            } else if let first = alerts.first {
                AttentionLine(attention: first)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder
    private var breadcrumb: some View {
        HStack(spacing: 6) {
            if let project = snapshot.project {
                Label(project.repoName, systemImage: "folder")
                Text("/").foregroundStyle(.quaternary)
                Label(project.displayBranch, systemImage: "arrow.triangle.branch")
                Text(project.shortBase)
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(.tertiary)
            } else {
                Label("独立收件箱", systemImage: "tray")
            }
        }
        .font(.callout)
        .foregroundStyle(.secondary)
        .labelStyle(CompactLabelStyle())
    }

    private var headlineText: String {
        guard let req = store.userRequest, !req.isEmpty else {
            return run.title
        }
        if req == run.title || req.hasPrefix(run.title) {
            return req
        }
        return run.title
    }

    private var customTitleRequestSubtitle: String? {
        guard let req = store.userRequest, !req.isEmpty else { return nil }
        if req == run.title || req.hasPrefix(run.title) { return nil }
        return req
    }

    private var progressText: String {
        let done = snapshot.tasks.filter { $0.status == "completed" }.count
        let status = RunStatusStyle.of(status: snapshot.status, approved: snapshot.approval != nil).label
        return "\(done)/\(snapshot.tasks.count) 完成 · \(status)"
    }

    var attentions: [Attention] {
        guard snapshot.status != "cancelled", snapshot.approval == nil else { return [] }
        var alerts: [Attention] = []
        for item in store.modelPolicy?.awaiting ?? [] {
            alerts.append(Attention(id: "model-\(item.taskID)", symbol: "cpu", tint: .orange,
                                    text: "任务 #\(item.taskID) 等待选择模型。", actionTitle: "去选择") {
                inspect(item.taskID)
            })
        }
        for task in snapshot.tasks where task.status == "failed" {
            alerts.append(Attention(id: "failed-\(task.id)", symbol: "exclamationmark.triangle.fill", tint: .red,
                                    text: "\(store.nodeTitle(for: task)) 执行失败。", actionTitle: "查看原因") {
                inspect(task.id)
            })
        }
        let state = store.driverStatus?.state ?? "idle"
        switch state {
        case "failed":
            let error = store.driverStatus?.error?.split(whereSeparator: \.isNewline).first
            alerts.append(Attention(id: "driver", symbol: "exclamationmark.octagon.fill", tint: .red,
                                    text: error.map { "后台执行器异常停止：\($0)" } ?? "后台执行器异常停止。",
                                    actionTitle: "查看日志") { inspectDriverLog() })
        case "interrupted":
            alerts.append(Attention(id: "driver", symbol: "bolt.horizontal.circle", tint: .orange,
                                    text: "后台执行器意外中断。", actionTitle: store.savedRunConfig == nil ? "查看日志" : "恢复") {
                if store.savedRunConfig == nil { inspectDriverLog() }
                else { Task { await store.resumeDriver() } }
            })
        case "idle", "released", "completed":
            if snapshot.status != "completed",
               snapshot.tasks.contains(where: { ($0.isNative || $0.isIntegrator) && $0.status == "queued" }) {
                alerts.append(Attention(id: "driver", symbol: "pause.circle", tint: .secondary,
                                        text: "启动后台执行器后，待处理的本地任务将开始运行。", actionTitle: store.savedRunConfig == nil ? "启动" : "恢复") {
                    if store.savedRunConfig == nil { ui.startingRun = run }
                    else { Task { await store.resumeDriver() } }
                })
            }
        default: break
        }

        for task in snapshot.readyExternalTasks {
            if task.isAGYCodingRole {
                alerts.append(Attention(id: "handoff-\(task.id)", symbol: "antenna.radiowaves.left.and.right", tint: .orange,
                                        text: "AGY 编码任务「\(store.nodeTitle(for: task))」已就绪。", actionTitle: "打开任务交接") {
                    inspect(task.id)
                })
            } else if (store.hasSessionSample || store.isPreview), !store.sessions.contains(where: { $0.agent == task.agent }) {
                alerts.append(Attention(id: "mcp-\(task.id)", symbol: "antenna.radiowaves.left.and.right", tint: .orange,
                                        text: "「\(store.nodeTitle(for: task))」等待 \(RoleStyle.name(task.agent)) 连接。",
                                        actionTitle: "复制连接命令") {
                    ui.copy(store.mcpCommandString(for: run, role: task.agent), feedback: "已复制 MCP 连接命令")
                })
            }
        }
        return alerts
    }

    private func inspect(_ taskID: Int64?) {
        store.selectedTaskID = taskID
        ui.inspectorTab = .overview
        ui.isShowingInspector = true
    }

    private func inspectDriverLog() {
        inspect(nil)
        Task { await store.refreshDriverLogTail(force: true) }
    }
}

private struct MCPConnectionGuide: View {
    let store: WorkbenchStore
    let ui: UIState
    let run: RunRecord
    let task: TaskWire
    @State private var expanded = true

    var body: some View {
        let online = store.sessions.contains { $0.agent == task.agent }
        DisclosureGroup(isExpanded: $expanded) {
            HStack {
                Text("打开 \(RoleStyle.name(task.agent)) 的 MCP 设置，粘贴配置并重新连接，即可领取任务 #\(task.id)。")
                    .font(.callout)
                    .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 4)
                if let config = store.onboardingMCPConfig(for: run, task: task) {
                    Button("复制 MCP 配置") { ui.copy(config, feedback: "已复制 MCP 配置") }
                        .controlSize(.small)
                }
            }
            .padding(.top, 4)
        } label: {
            HStack(spacing: 6) {
                Circle().fill(online ? Color.green : Color.orange).frame(width: 7, height: 7)
                Text("\(RoleStyle.name(task.agent)) MCP · \(online ? "已连接" : "等待连接")")
                    .font(.callout.weight(.medium))
            }
        }
        .padding(10)
        .background(Palette.tile, in: RoundedRectangle(cornerRadius: 10))
        .onChange(of: online, initial: true) { _, connected in expanded = !connected }
    }
}

struct Attention: Identifiable {
    let id: String
    let symbol: String
    let tint: Color
    let text: String
    let actionTitle: String?
    let action: (() -> Void)?
}

struct AttentionLine: View {
    let attention: Attention

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: attention.symbol)
                .foregroundStyle(attention.tint)
                .font(.system(size: 12, weight: .semibold))
            Text(attention.text)
                .foregroundStyle(.primary)
            if let title = attention.actionTitle, let action = attention.action {
                Button(title, action: action)
                    .buttonStyle(.link)
            }
        }
        .font(.callout)
        .padding(.horizontal, 12)
        .padding(.vertical, 7)
        .background(attention.tint.opacity(0.09), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }
}

struct CompactLabelStyle: LabelStyle {
    func makeBody(configuration: Configuration) -> some View {
        HStack(spacing: 4) {
            configuration.icon
                .imageScale(.small)
            configuration.title
        }
    }
}
