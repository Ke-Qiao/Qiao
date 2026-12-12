import QiaoKit
import SwiftUI

extension EnvironmentValues {
    @Entry var questionPaneIsActive = true
}

extension WorkbenchStore {
    var standaloneLocationName: String { developerMode ? "独立收件箱" : "自由规划" }

    func displayProjectName(for run: RunRecord) -> String {
        (run.projectPath ?? "").isEmpty ? standaloneLocationName : run.projectDisplayName
    }
}

extension SnapshotWire {
    func standardStatusLabel(events: [RunEventWire]) -> String {
        if approval != nil { return "已应用" }
        if status == "completed" {
            if reviewGatePassed == false { return "审查未通过" }
            return approvalTask(events: events) == nil ? "已完成" : "待确认应用"
        }
        return RunStatusStyle.of(status: status, approved: false).label
    }
}

struct RunView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let run: RunRecord
    let snapshot: SnapshotWire
    var onActivatePane: (() -> Void)? = nil
    @Environment(\.questionPaneIsActive) private var questionPaneIsActive
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @AppStorage("io.qiao.reduceFlowMotion") private var appReduceMotion = false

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
                        .padding(.horizontal, 28)
                }
                if ui.showsConversationDocument(runID: run.id, snapshot: snapshot, developerMode: store.developerMode) {
                    StandaloneConversationView(store: store, ui: ui, run: run, snapshot: snapshot)
                        .id(run.id)
                } else {
                    FlowView(store: store, ui: ui, snapshot: snapshot, onActivatePane: onActivatePane)
                }
            case .activity:
                ActivityView(store: store, ui: ui, snapshot: snapshot, events: store.events, onActivatePane: onActivatePane)
            case .flight:
                FlightRecorderView(store: store, run: run).id(run.id)
            }
            // Keep the scrolling timelines above the full height of the active bar,
            // including an expanded question form.
            if ui.mode != .flow { bottomBar }
        }
        .background(Palette.canvas)
        .onChange(of: store.backendCapabilities.contains(.timeline)) { _, available in
            if !available && ui.mode == .flight { ui.mode = .flow }
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            if ui.mode == .flow { bottomBar }
        }
        .animation(reduceMotion || appReduceMotion ? nil : .smooth(duration: 0.3), value: readyIntegrator?.id)
        .simultaneousGesture(TapGesture().onEnded { onActivatePane?() })
    }

    @ViewBuilder private var bottomBar: some View {
        let cards = floatingQuestions
        if !cards.isEmpty {
            FloatingQuestionBar(store: store, cards: cards, presentation: ui.questionPresentation,
                                enablesSubmitShortcut: questionPaneIsActive)
                .id(run.id)
                .padding(.horizontal, Space.l)
                .padding(.bottom, Space.m)
        } else if let integrator = readyIntegrator {
            ApprovalBar(store: store, ui: ui, integrator: integrator, project: snapshot.project)
                .id(run.id)
                .padding(.bottom, 20)
                .padding(.horizontal, Space.xl)
                .transition(.move(edge: .bottom).combined(with: .opacity))
        }
    }

    var floatingQuestions: [TaskQuestionCardWire] {
        ui.showsConversationDocument(runID: run.id, snapshot: snapshot, developerMode: store.developerMode)
            ? [] : snapshot.activePendingQuestions
    }

    var readyIntegrator: TaskWire? {
        snapshot.activePendingQuestions.isEmpty ? snapshot.approvalTask(events: store.events) : nil
    }

    var onboardingTask: TaskWire? {
        Self.onboardingTask(store: store, snapshot: snapshot)
    }

    /// The first ready MCP task whose agent has not connected yet; it gets a dedicated guide card.
    static func onboardingTask(store: WorkbenchStore, snapshot: SnapshotWire) -> TaskWire? {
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
    @State private var showsBatchModels = false
    @State private var showsHealLedger = false
    @State private var showsDeliveryQueue = false

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                breadcrumb
                if ui.mode == .flow && !store.developerMode && snapshot.isStandaloneConversation {
                    Spacer(minLength: Space.s)
                    SettingsSegmentedPill(options: [(true, "文档视图"), (false, "流程图")], selection: Binding(
                        get: { ui.showsConversationDocument(runID: run.id, snapshot: snapshot, developerMode: store.developerMode) },
                        set: { ui.setConversationDocument($0, for: run.id) }
                    ))
                }
                if !store.developerMode, let report = snapshot.tasks.last(where: {
                    $0.status == "completed" && ($0.role == "report" || $0.nodeKey == "report") && $0.result?.isEmpty == false
                }) {
                    Spacer()
                    Button("查看交付报告") {
                        ui.selectAgent(report.id, in: store)
                        ui.inspectorTab = .overview
                    }
                }
            }

            VStack(alignment: .leading, spacing: 4) {
                Text(headlineText)
                    .font(Typo.display)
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

            FlowLayout(spacing: 12) {
                ProgressStrip(tasks: snapshot.tasks, halted: store.isDriverHalted)
                    .frame(width: min(CGFloat(snapshot.tasks.count) * 26, 200))
                Text(progressText)
                    .font(.callout)
                    .monospacedDigit()
                    .foregroundStyle(store.isDriverHalted ? AnyShapeStyle(Color.orange) : AnyShapeStyle(.secondary))
                if let status = store.healStatus, status.isVisible {
                    Button { showsHealLedger = true } label: { AutoHealCapsule(status: status) }
                        .buttonStyle(.plain)
                        .help("查看自动重试记录")
                        .popover(isPresented: $showsHealLedger) {
                            ScrollView { AutoHealStatusView(status: status, tasks: snapshot.tasks) }
                                .frame(width: 350)
                                .frame(maxHeight: 420)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                }
                if let projectPath = snapshot.project?.root ?? run.projectPath,
                   !projectPath.isEmpty,
                   store.backendCapabilities.contains(.coordQueue),
                   store.coordination.hasVisibleBadge(for: projectPath) {
                    Button { showsDeliveryQueue = true } label: {
                        ProjectCoordinationCapsule(store: store, projectPath: projectPath)
                    }
                    .buttonStyle(.plain)
                    .help("查看项目级跨 Run 冲突雷达、待命工单与交付队列")
                    .sheet(isPresented: $showsDeliveryQueue) {
                        DeliveryQueueSheet(store: store, projectPath: projectPath)
                    }
                }
            }

            let waiting = store.modelPolicy?.awaiting ?? []
            if (waiting.count > 1 || showsBatchModels) && snapshot.status != "cancelled" && snapshot.approval == nil {
                Button { showsBatchModels = true } label: {
                    Label("\(waiting.count) 个任务等待选模 · 批量分配…", systemImage: "cpu")
                        .padding(.horizontal, 12).padding(.vertical, 7)
                        .background(Color.orange.opacity(0.09), in: RoundedRectangle(cornerRadius: Radius.row))
                }
                .font(.callout)
                .buttonStyle(.plain)
                .popover(isPresented: $showsBatchModels) {
                    BatchModelPopover(store: store, runID: run.id)
                }
            }
            if let cooldown = store.driverStatus?.retryBanner(for: snapshot) {
                AttentionLine(attention: .init(id: "cooldown", symbol: "clock.arrow.circlepath", tint: .orange,
                                               text: cooldown, actionTitle: nil, action: nil))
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
                if project.workspaceKind == .folder {
                    Text("普通文件夹")
                        .font(.caption)
                        .padding(.horizontal, 6)
                        .background(Palette.well, in: Capsule())
                } else if store.developerMode {
                    Text("/").foregroundStyle(.quaternary)
                    Label(project.displayBranch, systemImage: "arrow.triangle.branch")
                    Text(project.shortBase)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(.tertiary)
                }
                if project.workspaceKind == .folder, let receipt = snapshot.approval {
                    if let path = receipt.targetDir {
                        Button("查看交付文件夹") { Platform.reveal(path) }.buttonStyle(.link)
                    }
                    if let backup = receipt.rollbackDir {
                        Button("查看原文件备份") { Platform.reveal(backup) }.buttonStyle(.link)
                    }
                }
            } else {
                Label(store.standaloneLocationName, systemImage: store.developerMode ? "tray" : "bubble.left.and.text.bubble.right")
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
        if run.title == String(req.prefix(48)) {
            return req
        }
        return run.title
    }

    private var customTitleRequestSubtitle: String? {
        guard let req = store.userRequest, !req.isEmpty else { return nil }
        if run.title == String(req.prefix(48)) { return nil }
        return req
    }

    private var progressText: String {
        let done = snapshot.tasks.filter { $0.status == "completed" }.count
        let status: String
        if store.isDriverHalted {
            status = store.driverStatus?.state == "failed" ? "执行器异常停止" : "执行器已中断"
        } else if !store.developerMode {
            status = snapshot.standardStatusLabel(events: store.events)
        } else if snapshot.status == "completed" && snapshot.reviewGatePassed == false {
            status = "审查未通过"
        } else {
            status = RunStatusStyle.of(status: snapshot.status, approved: snapshot.approval != nil).label
        }
        return "\(done)/\(snapshot.tasks.count) 完成 · \(status)"
    }

    var attentions: [Attention] {
        guard snapshot.status != "cancelled", snapshot.approval == nil else { return [] }
        var alerts: [Attention] = []
        let showsDocument = ui.showsConversationDocument(runID: run.id, snapshot: snapshot, developerMode: store.developerMode)
        if ui.mode != .flow || (!showsDocument && !ui.questionPresentation.isExpanded(in: run.id)) {
            for question in snapshot.activePendingQuestions {
                alerts.append(Attention(id: "question-\(question.id)", symbol: "questionmark.bubble.fill", tint: .orange,
                                        text: question.title, actionTitle: "去回答") {
                    guard store.selectedRunID == run.id,
                          store.snapshot?.activePendingQuestions.contains(where: { $0.id == question.id }) == true else { return }
                    ui.questionPresentation.focus(questionID: question.id, runID: run.id)
                })
            }
        }
        if let waiting = store.modelPolicy?.awaiting, waiting.count == 1, let item = waiting.first {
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
            let error = store.driverStatus?.failureSummary
            let canResume = store.savedRunConfig != nil && snapshot.hasResumableLocalQueue
            alerts.append(Attention(id: "driver", symbol: "exclamationmark.octagon.fill", tint: .red,
                                    text: error.map { "后台执行器异常停止：\($0)" } ?? "后台执行器异常停止。",
                                    actionTitle: canResume ? "恢复" : "查看日志") {
                if canResume { Task { await store.resumeDriver() } }
                else { inspectDriverLog() }
            })
        case "interrupted":
            alerts.append(Attention(id: "driver", symbol: "bolt.horizontal.circle", tint: .orange,
                                    text: "后台执行器意外中断。", actionTitle: store.savedRunConfig == nil ? "查看日志" : "恢复") {
                if store.savedRunConfig == nil { inspectDriverLog() }
                else { Task { await store.resumeDriver() } }
            })
        case "idle", "released", "completed":
            if snapshot.status != "completed",
               snapshot.tasks.contains(where: { ($0.isLocalAgent || $0.isIntegrator) && $0.status == "queued" }) {
                alerts.append(Attention(id: "driver", symbol: "pause.circle", tint: .secondary,
                                        text: "启动后台执行器后，待处理的本地任务将开始运行。", actionTitle: store.savedRunConfig == nil ? "启动" : "恢复") {
                    if store.savedRunConfig == nil { ui.startingRun = run }
                    else { Task { await store.resumeDriver() } }
                })
            }
        default: break
        }

        let guidedTaskID = RunView.onboardingTask(store: store, snapshot: snapshot)?.id
        for task in snapshot.readyExternalTasks {
            if task.isAGYCodingRole {
                alerts.append(Attention(id: "handoff-\(task.id)", symbol: "antenna.radiowaves.left.and.right", tint: .orange,
                                        text: "AGY 编码任务「\(store.nodeTitle(for: task))」已就绪。", actionTitle: "打开任务交接") {
                    inspect(task.id)
                })
            } else if task.id != guidedTaskID,
                      (store.hasSessionSample || store.isPreview), !store.sessions.contains(where: { $0.agent == task.agent }) {
                // The connection guide card below the header already explains this task; one prompt is enough.
                alerts.append(Attention(id: "mcp-\(task.id)", symbol: "antenna.radiowaves.left.and.right", tint: .orange,
                                        text: "「\(store.nodeTitle(for: task))」等待 \(RoleStyle.name(task.agent)) 连接。",
                                        actionTitle: "复制连接命令") {
                    let message = store.developerMode ? "已复制 MCP 连接命令" : "已复制连接命令"
                    ui.copy(store.mcpCommandString(for: run, role: task.agent), feedback: message)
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

private struct BatchModelPopover: View {
    let store: WorkbenchStore
    let runID: UUID
    @Environment(\.dismiss) private var dismiss
    @State private var draft = BatchModelAssignmentState()
    @State private var applying = false
    @State private var errors: [Int64: String] = [:]

    private var waiting: [AwaitingModelWire] { store.modelPolicy?.awaiting ?? [] }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("批量分配模型").font(.headline)
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    ForEach($draft.rows) { $row in
                        VStack(alignment: .leading, spacing: 5) {
                            let task = store.snapshot?.tasks.first { $0.id == row.id }
                            Text("#\(row.id) · \(task.map(store.nodeTitle(for:)) ?? row.task.agent) · \(RoleStyle.name(row.task.agent))")
                                .font(.callout.weight(.medium))
                            let models = store.modelCatalogs[row.task.agent]?.models ?? []
                            ModelMenu(title: "模型", models: models, selection: $row.model, allowInherit: false)
                            ModelMenu(title: "推理深度", models: RoleModelPreference.efforts(for: row.task.agent),
                                      selection: $row.effort, allowInherit: true, inheritTitle: "沿用节点设置")
                            if let error = store.modelCatalogErrors[row.task.agent] {
                                Text(error).font(.caption).foregroundStyle(.secondary)
                            } else if let choice = row.model.specificValue, store.modelCatalogs[row.task.agent] != nil,
                                      !models.contains(choice) {
                                Text("原先的模型已不在目录中，请重新选择。").font(.caption).foregroundStyle(.secondary)
                            }
                        }
                        Divider()
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(maxHeight: 330)
            .fixedSize(horizontal: false, vertical: true)
            ForEach(errors.keys.sorted(), id: \.self) { id in
                Text("#\(id) · \(errors[id] ?? "")").font(.caption).foregroundStyle(.red)
            }
            HStack {
                Spacer()
                Button("关闭") { dismiss() }
                Button("确认全部（\(draft.rows.count)）") {
                    applying = true
                    let submitted = draft.rows
                    Task {
                        errors = await store.assignModels(submitted, to: runID)
                        applying = false
                        draft.synchronize(waiting)
                        draft.rows.removeAll { row in errors[row.id] == nil && submitted.contains { $0.task == row.task } }
                        if errors.isEmpty && draft.rows.isEmpty { dismiss() }
                    }
                }
                .buttonStyle(.borderedProminent)
                .disabled(draft.rows.isEmpty || store.isPerformingAction || draft.rows.contains { row in
                    guard let model = row.model.specificValue else { return false }
                    return store.modelCatalogs[row.task.agent]?.models.contains(model) != true
                })
            }
        }
        .disabled(applying)
        .padding(16)
        .frame(width: 410)
        .onChange(of: waiting, initial: true) { _, tasks in
            if !applying { draft.synchronize(tasks) }
        }
        .task(id: Set(waiting.map(\.agent))) {
            for agent in Set(waiting.map(\.agent)).sorted() {
                guard !Task.isCancelled else { return }
                await store.refreshModelCatalog(for: agent)
            }
        }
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
        let agent = RoleStyle.name(task.agent)
        DisclosureGroup(isExpanded: $expanded) {
            HStack {
                Text(store.developerMode
                     ? "打开 \(agent) 的 MCP 设置，粘贴配置并重新连接，即可领取任务 #\(task.id)。"
                     : "把连接设置粘贴到 \(agent) 的 MCP 设置中，重新连接后助手就能开始任务。")
                    .font(.callout)
                    .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 4)
                if let config = store.onboardingMCPConfig(for: run, task: task) {
                    Button(store.developerMode ? "复制 MCP 配置" : "复制连接设置") {
                        ui.copy(config, feedback: store.developerMode ? "已复制 MCP 配置" : "已复制连接设置")
                    }
                    .controlSize(.small)
                }
            }
            .padding(.top, 4)
        } label: {
            HStack(spacing: 6) {
                Circle().fill(online ? Color.green : Color.orange).frame(width: 7, height: 7)
                let name = store.developerMode ? "\(agent) MCP" : agent
                Text("\(name) · \(online ? "已连接" : "等待连接")")
                    .font(.callout.weight(.medium))
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background((online ? Color.green : Color.orange).opacity(Tint.subtle),
                    in: RoundedRectangle(cornerRadius: Radius.row, style: .continuous))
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
        .background(attention.tint.opacity(0.09), in: RoundedRectangle(cornerRadius: Radius.row, style: .continuous))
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
