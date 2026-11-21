import AppKit
import QiaoKit
import SwiftUI

struct RunContainerView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState

    var body: some View {
        content
            .navigationTitle(store.selectedRun?.title ?? "Qiao")
            .toolbar(removing: .title)
            .toolbar { toolbarContent }
            .background {
                // Escape key cleanly closes the detail panel from anywhere in the window
                if ui.isShowingInspector {
                    Button("") {
                        withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                            ui.dismissInspector(in: store)
                        }
                    }
                    .keyboardShortcut(.escape, modifiers: [])
                    .opacity(0)
                    .allowsHitTesting(false)
                }
            }
    }

    @ViewBuilder
    private var content: some View {
        if store.resolvedExecutableURL == nil && !store.isPreview {
            BackendMissingView(store: store)
        } else if let run = store.selectedRun {
            if let snapshot = store.snapshot {
                HStack(spacing: 0) {
                    RunView(store: store, ui: ui, run: run, snapshot: snapshot)
                        .frame(minWidth: 420, maxWidth: .infinity, maxHeight: .infinity)
                        .clipped()

                    if ui.isShowingInspector {
                        InspectorResizeDivider(width: $ui.inspectorWidth)
                        InspectorView(store: store, ui: ui)
                            .frame(width: ui.inspectorWidth)
                            .frame(maxHeight: .infinity)
                            .background(Palette.inspector)
                            .transition(.move(edge: .trailing).combined(with: .opacity))
                    }
                }
                .animation(.snappy(duration: 0.22, extraBounce: 0), value: ui.isShowingInspector)
            } else {
                ProgressView()
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(Palette.canvas)
            }
        } else {
            WelcomeView(store: store, ui: ui)
        }
    }

    @ToolbarContentBuilder
    private var toolbarContent: some ToolbarContent {
        if store.selectedRun != nil {
            ToolbarItem(placement: .principal) {
                Picker("视图", selection: $ui.mode) {
                    ForEach(FlowMode.allCases) { mode in
                        Text(mode.rawValue).tag(mode)
                    }
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .frame(width: 150)
            }

            ToolbarItemGroup(placement: .primaryAction) {
                if let action = driverAction {
                    Button(action: action.perform) {
                        Label(action.title, systemImage: "play.fill")
                    }
                    .labelStyle(.titleAndIcon)
                    .help(action.help)
                }

                Menu {
                    Button("刷新") {
                        Task { await store.manualRefresh() }
                    }
                    .keyboardShortcut("r")
                    Divider()
                    Button("复制 MCP 连接命令") {
                        if let command = store.mcpCommandString(forRole: "agy") {
                            Platform.copy(command)
                        }
                    }
                    if let run = store.selectedRun {
                        Button("在访达中显示运行目录") {
                            Platform.reveal(run.databasePath)
                        }
                    }
                    Divider()
                    Button("取消运行…", role: .destructive) {
                        ui.isConfirmingCancel = true
                    }
                    .disabled(!canCancel)
                } label: {
                    Label("更多", systemImage: "ellipsis")
                }
                .menuIndicator(.hidden)

                Button {
                    withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                        if ui.isShowingInspector {
                            ui.dismissInspector(in: store)
                        } else {
                            ui.isShowingInspector = true
                        }
                    }
                } label: {
                    Label("详情面板", systemImage: "sidebar.trailing")
                }
                .help("显示或隐藏详情面板 (⌥⌘I)")
            }
        }
    }

    private struct DriverAction {
        let title: String
        let help: String
        let perform: () -> Void
    }

    private var driverAction: DriverAction? {
        guard let snapshot = store.snapshot,
              ["pending", "running", "failed"].contains(snapshot.status),
              snapshot.project != nil else {
            return nil
        }
        let state = store.driverStatus?.state ?? "idle"
        guard !["running", "starting"].contains(state) else { return nil }
        let needsDriver = snapshot.tasks.contains {
            ($0.isCodingRole || $0.isIntegrator) && ["queued", "claimed"].contains($0.status)
        } || snapshot.tasks.contains { ParsedTaskInstruction.parse($0.instruction).isDispatchPlanner }
        guard needsDriver else { return nil }
        if store.savedRunConfig != nil {
            return DriverAction(title: "恢复", help: "使用上次的配置恢复后台执行器") {
                Task { await store.resumeDriver() }
            }
        }
        return DriverAction(title: "启动", help: "启动后台执行器 (⇧⌘R)") {
            ui.isPresentingStartDriver = true
        }
    }

    private var canCancel: Bool {
        guard let status = store.snapshot?.status else { return false }
        return ["pending", "running", "failed"].contains(status)
    }
}

private struct InspectorResizeDivider: View {
    @Binding var width: CGFloat
    @State private var dragStartWidth: CGFloat?

    var body: some View {
        Rectangle()
            .fill(Palette.hairline)
            .frame(width: 1)
            .overlay {
                Color.clear
                    .frame(width: 7)
                    .contentShape(Rectangle())
                    .onHover { inside in
                        if inside {
                            NSCursor.resizeLeftRight.push()
                        } else {
                            NSCursor.pop()
                        }
                    }
                    .gesture(
                        DragGesture(minimumDistance: 1, coordinateSpace: .global)
                            .onChanged { value in
                                let initial = dragStartWidth ?? width
                                dragStartWidth = initial
                                let proposed = initial - value.translation.width
                                width = min(520, max(320, proposed))
                            }
                            .onEnded { _ in
                                dragStartWidth = nil
                            }
                    )
            }
    }
}

// MARK: - Run View

struct RunView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let run: RunRecord
    let snapshot: SnapshotWire

    var body: some View {
        VStack(spacing: 0) {
            RunHeader(store: store, ui: ui, run: run, snapshot: snapshot)
                .padding(.horizontal, 28)
                .padding(.top, 20)
                .padding(.bottom, 8)
                .contentShape(Rectangle())
                .onTapGesture {
                    if ui.isShowingInspector {
                        withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                            ui.dismissInspector(in: store)
                        }
                    }
                }

            switch ui.mode {
            case .flow:
                FlowView(store: store, ui: ui, snapshot: snapshot)
            case .activity:
                ActivityView(snapshot: snapshot, events: store.events)
                    .contentShape(Rectangle())
                    .onTapGesture {
                        if ui.isShowingInspector {
                            withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                                ui.dismissInspector(in: store)
                            }
                        }
                    }
            }
        }
        .background(Palette.canvas)
        .safeAreaInset(edge: .bottom, spacing: 0) {
            if let integrator = readyIntegrator {
                ApprovalBar(store: store, ui: ui, integrator: integrator, project: snapshot.project)
                    .padding(.bottom, 20)
                    .padding(.horizontal, 24)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
            }
        }
        .animation(.smooth(duration: 0.3), value: readyIntegrator?.id)
    }

    private var readyIntegrator: TaskWire? {
        guard snapshot.status == "completed", snapshot.approval == nil else { return nil }
        return snapshot.tasks.last { $0.isIntegrator && $0.status == "completed" }
    }
}

// MARK: - Header

private struct RunHeader: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let run: RunRecord
    let snapshot: SnapshotWire

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            breadcrumb

            Text(store.userRequest ?? run.title)
                .font(.system(size: 21, weight: .semibold))
                .lineLimit(2)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)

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
                text: "\(NodeNaming.title(for: failed)) 执行失败，后续任务已暂停。",
                actionTitle: "查看原因"
            ) {
                withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                    store.selectedTaskID = failed.id
                    ui.isShowingInspector = true
                }
            }
        }

        if store.driverStatus?.state == "interrupted" {
            return Attention(
                symbol: "bolt.horizontal.circle", tint: .orange,
                text: "后台执行器意外中断。",
                actionTitle: store.savedRunConfig != nil ? "恢复" : "重新启动"
            ) {
                if store.savedRunConfig != nil {
                    Task { await store.resumeDriver() }
                } else {
                    ui.isPresentingStartDriver = true
                }
            }
        }

        if let waiting = waitingExternalTask {
            let online = store.sessions.filter { $0.agent == waiting.agent }
            if online.isEmpty {
                return Attention(
                    symbol: "antenna.radiowaves.left.and.right", tint: .orange,
                    text: "等待 \(RoleStyle.name(waiting.agent)) 领取「\(NodeNaming.title(for: waiting))」——还没有代理连接到这次运行。",
                    actionTitle: "复制连接命令"
                ) {
                    if let command = store.mcpCommandString(forRole: waiting.agent) {
                        Platform.copy(command)
                    }
                }
            }
            return Attention(
                symbol: "antenna.radiowaves.left.and.right", tint: .green,
                text: "\(online[0].clientName) 已连接，等待它领取「\(NodeNaming.title(for: waiting))」。",
                actionTitle: nil, action: nil
            )
        }

        let driverIdle = ["idle", "released", "completed", "failed"].contains(store.driverStatus?.state ?? "idle")
        let hasNativeWork = snapshot.tasks.contains { ($0.isCodingRole || $0.isIntegrator) && $0.status == "queued" }
        if driverIdle && hasNativeWork && snapshot.project != nil && snapshot.status != "completed" {
            return Attention(
                symbol: "pause.circle", tint: .secondary,
                text: "后台执行器没有运行，编码与集成任务不会开始。",
                actionTitle: store.savedRunConfig != nil ? "恢复" : "启动"
            ) {
                if store.savedRunConfig != nil {
                    Task { await store.resumeDriver() }
                } else {
                    ui.isPresentingStartDriver = true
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

private struct Attention {
    let symbol: String
    let tint: Color
    let text: String
    let actionTitle: String?
    let action: (() -> Void)?
}

private struct AttentionLine: View {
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

// MARK: - Approval Bar

private struct ApprovalBar: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let integrator: TaskWire
    let project: ProjectWire?

    @State private var isConfirming = false

    var body: some View {
        let review = store.taskReviews[integrator.id]
        let branch = project?.displayBranch ?? "目标分支"

        HStack(spacing: 14) {
            Image(systemName: "arrow.triangle.merge")
                .font(.system(size: 18, weight: .semibold))
                .foregroundStyle(.tint)
                .frame(width: 34, height: 34)
                .background(Color.accentColor.opacity(0.12), in: Circle())

            VStack(alignment: .leading, spacing: 3) {
                Text("测试已通过，可以合入")
                    .font(.headline)
                HStack(spacing: 6) {
                    Text(project?.shortBase ?? "")
                    Image(systemName: "arrow.right")
                        .imageScale(.small)
                    Text(review.map { String($0.commit.prefix(7)) } ?? "读取中…")
                    if let review, case .passed = TestOutcome.parse(review.checkLog ?? "") {
                        Text("·")
                        Text("快进合入 \(branch)")
                            .font(.caption)
                    }
                }
                .font(.system(size: 11, design: .monospaced))
                .foregroundStyle(.secondary)
            }

            Spacer(minLength: 16)

            Button("查看变更") {
                withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                    store.selectedTaskID = integrator.id
                    ui.inspectorTab = .changes
                    ui.isShowingInspector = true
                }
            }
            .controlSize(.large)

            Button("合入 \(branch)") {
                isConfirming = true
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            .disabled(review == nil || store.isPerformingAction)
        }
        .padding(.leading, 14)
        .padding(.trailing, 12)
        .padding(.vertical, 12)
        .floatingSurface(cornerRadius: 22)
        .frame(maxWidth: 640)
        .task(id: integrator.id) {
            await store.loadReview(taskID: integrator.id)
        }
        .confirmationDialog("合入到 \(branch)？", isPresented: $isConfirming, titleVisibility: .visible) {
            if let review {
                Button("合入 \(String(review.commit.prefix(7)))") {
                    Task {
                        do {
                            try await store.approveIntegrationCandidate(taskID: integrator.id, expectedCommit: review.commit)
                        } catch {
                            store.bannerErrorMessage = error.localizedDescription
                        }
                    }
                }
            }
            Button("取消", role: .cancel) {}
        } message: {
            Text("\(branch) 将快进到通过测试的提交。合入前会再次确认源仓库工作区干净、基线未变。")
        }
    }
}

// MARK: - Empty States

private struct WelcomeView: View {
    let store: WorkbenchStore
    let ui: UIState

    var body: some View {
        VStack(spacing: 28) {
            HStack(alignment: .top, spacing: 0) {
                step("规划") { RoleGlyph(agent: "agy", size: 34) }
                connector
                step("并行编码") {
                    VStack(spacing: 6) {
                        RoleGlyph(agent: "claude", size: 34)
                        RoleGlyph(agent: "codex", size: 34)
                    }
                }
                connector
                step("集成测试") { RoleGlyph(agent: "integrator", size: 34) }
                connector
                step("由你合入") {
                    Image(systemName: "checkmark.seal")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(.secondary)
                        .frame(width: 34, height: 34)
                        .background(Palette.well, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                }
            }
            .padding(.bottom, 8)

            VStack(spacing: 10) {
                Text("把一次改动交给一个团队")
                    .font(.system(size: 24, weight: .semibold))
                Text("选择一个 Git 仓库，描述你想要的改动。AGY 拆分方案，Claude 与 Codex 在各自的工作树里并行完成，测试通过后由你决定是否合入。")
                    .font(.body)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: 420)
                    .lineSpacing(3)
            }

            HStack(spacing: 12) {
                Button {
                    ui.openComposer(forProjectPath: nil)
                } label: {
                    Text("新建运行")
                        .padding(.horizontal, 8)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.large)
                .keyboardShortcut("n")

                Button("打开数据库…") {
                    Platform.openDatabase(into: store)
                }
                .controlSize(.large)
            }
        }
        .padding(40)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Palette.canvas)
    }

    private func step<Glyph: View>(_ title: String, @ViewBuilder glyph: () -> Glyph) -> some View {
        VStack(spacing: 10) {
            glyph()
                .frame(height: 74)
            Text(title)
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize()
        }
        .frame(width: 64)
    }

    private var connector: some View {
        Rectangle()
            .fill(Palette.hairline)
            .frame(width: 36, height: 1)
            .frame(height: 74)
    }
}

private struct BackendMissingView: View {
    let store: WorkbenchStore

    var body: some View {
        ContentUnavailableView {
            Label("找不到 qiao 后端", systemImage: "shippingbox")
        } description: {
            Text("在仓库根目录运行 `cargo build --release`，或在设置中指定 qiao 可执行文件。")
        } actions: {
            SettingsLink {
                Text("打开设置")
            }
            Button("重新检测") {
                store.refreshExecutableLocation()
                Task { await store.bootstrap() }
            }
        }
        .background(Palette.canvas)
    }
}
