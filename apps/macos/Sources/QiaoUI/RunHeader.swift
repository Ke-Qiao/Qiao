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
                .padding(.horizontal, 28)
                .padding(.top, 20)
                .padding(.bottom, 8)
                .contentShape(Rectangle())
                .onTapGesture {
                    onActivatePane?()
                    if ui.isShowingInspector {
                        withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                            ui.dismissInspector(in: store)
                        }
                    }
                }

            switch ui.mode {
            case .flow:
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
    }

    private var readyIntegrator: TaskWire? {
        snapshot.approvalTask(events: store.events)
    }
}

struct RunHeader: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let run: RunRecord
    let snapshot: SnapshotWire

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

            if let attention {
                AttentionLine(attention: attention)
                    .transition(.opacity)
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

    private var attention: Attention? {
        guard snapshot.status != "cancelled", snapshot.approval == nil else { return nil }

        if let awaiting = store.modelPolicy?.awaiting, let first = awaiting.first {
            return Attention(
                symbol: "cpu", tint: .orange,
                text: "\(awaiting.count) 个编码任务在等你选择模型。",
                actionTitle: "去选择"
            ) {
                withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                    store.selectedTaskID = first.taskID
                    ui.isShowingInspector = true
                }
            }
        }

        if let failed = snapshot.tasks.first(where: { $0.status == "failed" }) {
            return Attention(
                symbol: "exclamationmark.triangle.fill", tint: .red,
                text: "\(store.nodeTitle(for: failed)) 执行失败，后续任务已暂停。",
                actionTitle: "查看原因"
            ) {
                withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                    store.selectedTaskID = failed.id
                    ui.isShowingInspector = true
                }
            }
        }

        if let driver = store.driverStatus, driver.state == "failed" {
            let firstErrorLine = driver.error?
                .components(separatedBy: .newlines)
                .map { $0.trimmingCharacters(in: .whitespaces) }
                .first { !$0.isEmpty }
            let summary = firstErrorLine.map { "后台执行器异常停止：\($0)" } ?? "后台执行器异常停止。"
            return Attention(
                symbol: "exclamationmark.octagon.fill", tint: .red,
                text: summary,
                actionTitle: "查看日志"
            ) {
                withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                    store.selectedTaskID = nil
                    ui.isShowingInspector = true
                }
                Task { await store.refreshDriverLogTail(force: true) }
            }
        }

        if store.driverStatus?.state == "interrupted" {
            return Attention(
                symbol: "bolt.horizontal.circle", tint: .orange,
                text: "后台执行器意外中断。",
                actionTitle: store.savedRunConfig != nil ? "恢复" : "查看日志"
            ) {
                if store.savedRunConfig != nil {
                    Task { await store.resumeDriver() }
                } else {
                    withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                        store.selectedTaskID = nil
                        ui.isShowingInspector = true
                    }
                    Task { await store.refreshDriverLogTail(force: true) }
                }
            }
        }

        if let waiting = waitingExternalTask {
            if waiting.isAGYCodingRole {
                return Attention(
                    symbol: "antenna.radiowaves.left.and.right", tint: .orange,
                    text: "AGY 编码任务「\(store.nodeTitle(for: waiting))」已就绪。",
                    actionTitle: "打开任务交接"
                ) {
                    withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                        store.selectedTaskID = waiting.id
                        ui.inspectorTab = .overview
                        ui.isShowingInspector = true
                    }
                }
            }
            let online = store.sessions.filter { $0.agent == waiting.agent }
            if online.isEmpty {
                return Attention(
                    symbol: "antenna.radiowaves.left.and.right", tint: .orange,
                    text: "等待 \(RoleStyle.name(waiting.agent)) 领取「\(store.nodeTitle(for: waiting))」——还没有代理连接到这次运行。",
                    actionTitle: "复制连接命令"
                ) {
                    if let command = store.mcpCommandString(forRole: waiting.agent) {
                        Platform.copy(command)
                    }
                }
            }
            return Attention(
                symbol: "antenna.radiowaves.left.and.right", tint: .green,
                text: "\(online[0].clientName) 已连接，等待它领取「\(store.nodeTitle(for: waiting))」。",
                actionTitle: nil, action: nil
            )
        }

        let driverIdle = ["idle", "released", "completed", "failed"].contains(store.driverStatus?.state ?? "idle")
        let hasNativeWork = snapshot.tasks.contains { ($0.isNativeCodingRole || $0.isIntegrator) && $0.status == "queued" }
        if driverIdle && hasNativeWork && snapshot.project != nil && snapshot.status != "completed" {
            return Attention(
                symbol: "pause.circle", tint: .secondary,
                text: "后台执行器没有运行，编码与集成任务不会开始。",
                actionTitle: store.savedRunConfig != nil ? "恢复" : "启动"
            ) {
                if store.savedRunConfig != nil {
                    Task { await store.resumeDriver() }
                } else {
                    ui.startingRun = store.selectedRun
                }
            }
        }
        return nil
    }

    private var waitingExternalTask: TaskWire? {
        let byID = Dictionary(uniqueKeysWithValues: snapshot.tasks.map { ($0.id, $0) })
        var parents: [Int64: [Int64]] = [:]
        for edge in snapshot.edges {
            parents[edge.to, default: []].append(edge.from)
        }
        return snapshot.tasks.first { task in
            guard task.adapterKind == "mcp" else { return false }
            if task.status == "claimed" { return false }
            let ready = (parents[task.id] ?? []).allSatisfy { byID[$0]?.status == "completed" }
            return task.status == "queued" && ready
        }
    }
}

struct Attention {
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
