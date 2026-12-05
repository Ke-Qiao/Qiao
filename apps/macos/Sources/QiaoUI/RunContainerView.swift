import Accessibility
import AppKit
import QiaoKit
import SwiftUI

public struct StandaloneRunWindowView: View {
    private let initialRun: RunRecord
    @State private var store = WorkbenchStore(persistsIndex: false)
    @State private var ui = UIState()
    @State private var isRunDeleted = false
    @Environment(\.dismiss) private var dismiss
    @Environment(\.dismissWindow) private var dismissWindow

    public init(run: RunRecord) {
        self.initialRun = run
    }

    public var body: some View {
        Group {
            if isRunDeleted {
                ContentUnavailableView {
                    Label("此运行已被删除", systemImage: "trash")
                } description: {
                    Text("主窗口已移除该运行记录，窗口即将自动关闭。")
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .background(Palette.canvas)
            } else {
                RunContainerView(store: store, ui: ui)
            }
        }
        .qiaoCommandContext(store: store, ui: ui, hasSidebar: false)
        .task(id: initialRun.id) {
            store.refreshExecutableLocation()
            store.runs = [initialRun]
            store.selectedRunID = initialRun.id
        }
        .onReceive(NotificationCenter.default.publisher(for: WorkbenchStore.runsIndexChangedNotification)) { note in
            guard !isRunDeleted,
                  let updatedRuns = note.userInfo?["runs"] as? [RunRecord] else { return }
            if let updated = updatedRuns.first(where: { $0.id == initialRun.id }) {
                store.runs = [updated]
            } else {
                let lastValue = store.runs.first ?? initialRun
                isRunDeleted = true
                Task { @MainActor in
                    await store.detach()
                    try? await Task.sleep(for: .seconds(2))
                    dismiss()
                    dismissWindow(id: "run-window", value: lastValue)
                    dismissWindow(id: "run-window", value: initialRun)
                }
            }
        }
        .onDisappear {
            let detachedStore = store
            Task { await detachedStore.detach() }
        }
    }
}

struct RunContainerView: View {
    private struct DeliveryQueueTarget: Identifiable { let id: String }

    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    @State private var archive: QiaoRunBundleWire?
    @State private var inspectingArchive = false
    @State private var deliveryQueueTarget: DeliveryQueueTarget?

    var body: some View {
        content
            .navigationTitle(ui.activeWorkspace(primaryStore: store).store.selectedRun?.title ?? "Qiao")
            .toolbar(removing: .title)
            .toolbar { toolbarContent }
            .sheet(item: $archive) { ArchiveReplaySheet(bundle: $0) }
            .sheet(item: $deliveryQueueTarget) { target in
                DeliveryQueueSheet(store: ui.activeWorkspace(primaryStore: store).store, projectPath: target.id)
            }
            .onChange(of: ui.archiveOpenToken) { _, _ in
                openArchive(in: ui.activeWorkspace(primaryStore: store).store)
            }
    }

    @ViewBuilder
    private var content: some View {
        if let split = ui.visibleSplit(in: store) {
            splitWorkspace(split: split)
        } else {
            primaryPane(isInSplit: false)
        }
    }

    private func primaryPane(isInSplit: Bool) -> some View {
        Group {
            if store.selectedRun != nil && store.resolvedExecutableURL == nil && !store.isPreview {
                BackendMissingView(store: store)
            } else {
                SingleRunWorkspacePane(
                    store: store,
                    ui: ui,
                    isInSplit: isInSplit,
                    onActivatePane: { ui.activePane = .primary }
                )
            }
        }
        .modifier(RunPaneActions(store: store, ui: ui))
    }

    @ViewBuilder
    private func splitWorkspace(split: SplitPane) -> some View {
        GeometryReader { geo in
            let totalWidth = max(geo.size.width, 640)
            let leftRatio = min(0.68, max(0.32, ui.splitFraction))
            let leftWidth = floor((totalWidth - 1) * leftRatio)
            let rightWidth = max(280, totalWidth - 1 - leftWidth)

            HStack(spacing: 0) {
                if split.side == .leading {
                    SecondarySplitPaneHost(
                        split: split,
                        isActive: ui.activePane == .split,
                        onActivate: { ui.activePane = .split },
                        onPromote: { ui.promoteSplitToPrimary(into: store) },
                        onClose: { ui.closeSplit(in: store) }
                    )
                    .frame(width: leftWidth, height: geo.size.height)

                    SplitWorkspaceDivider(fraction: $ui.splitFraction, totalWidth: totalWidth)

                    primarySplitColumn
                        .frame(width: rightWidth, height: geo.size.height)
                } else {
                    primarySplitColumn
                        .frame(width: leftWidth, height: geo.size.height)

                    SplitWorkspaceDivider(fraction: $ui.splitFraction, totalWidth: totalWidth)

                    SecondarySplitPaneHost(
                        split: split,
                        isActive: ui.activePane == .split,
                        onActivate: { ui.activePane = .split },
                        onPromote: { ui.promoteSplitToPrimary(into: store) },
                        onClose: { ui.closeSplit(in: store) }
                    )
                    .frame(width: rightWidth, height: geo.size.height)
                }
            }
        }
    }

    private var primarySplitColumn: some View {
        VStack(spacing: 0) {
            SplitPaneHeader(
                run: store.selectedRun,
                ui: ui,
                store: store,
                isSecondary: false,
                isActive: ui.activePane == .primary,
                onActivate: { ui.activePane = .primary },
                onPromote: nil,
                onClose: nil
            )
            primaryPane(isInSplit: true)
        }
    }

    @ToolbarContentBuilder
    private var toolbarContent: some ToolbarContent {
        let target = ui.activeWorkspace(primaryStore: store)
        let visibleSplit = ui.visibleSplit(in: store)
        if let run = target.store.selectedRun {
            if let split = visibleSplit {
                ToolbarItem(placement: .principal) {
                    let left = ui.activePane == .split ? split.side == .leading : split.side == .trailing
                    Label("操作\(left ? "左栏" : "右栏") · \(run.title)", systemImage: "rectangle.split.2x1")
                        .labelStyle(.titleAndIcon)
                        .lineLimit(1)
                        .font(.callout)
                        .foregroundStyle(.tint)
                        .help("工具栏操作将用于「\(run.title)」")
                }
            } else {
                ToolbarItem(placement: .principal) {
                    Picker("视图", selection: $ui.mode) {
                        ForEach(FlowMode.available(in: store)) { mode in
                            Text(mode.rawValue).tag(mode)
                        }
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .frame(width: 196)
                }
            }

            ToolbarItemGroup(placement: .primaryAction) {
                if let action = driverAction(store: target.store, ui: target.ui) {
                    Button(action: action.perform) {
                        Label(action.title, systemImage: "play.fill")
                    }
                    .labelStyle(.titleAndIcon)
                    .help(action.help)
                }

                if visibleSplit != nil {
                    Button {
                        withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                            ui.closeSplit(in: store)
                        }
                    } label: {
                        Label("关闭分屏", systemImage: "rectangle.portrait")
                    }
                    .help("关闭分屏视图")
                }

                Menu {
                    Button("刷新") {
                        Task { await target.store.manualRefresh() }
                    }
                    .keyboardShortcut("r")
                    if target.store.snapshot?.canEnqueue == true {
                        Button("追加任务…") { target.ui.appendingTo = run }
                            .disabled(target.store.isPerformingAction)
                    }
                    if let projectPath = target.store.snapshot?.project?.root ?? run.projectPath,
                       !projectPath.isEmpty,
                       target.store.backendCapabilities.contains(.coordQueue) {
                        Button("项目协调与交付队列…") {
                            deliveryQueueTarget = DeliveryQueueTarget(id: projectPath)
                        }
                    }
                    Divider()
                    if target.store.backendCapabilities.contains(.exportBundle) {
                        Button("导出运行记录 (.qiaorun)…") { ArchivePanels.export(run, in: target.store, ui: target.ui) }
                    }
                    if target.store.backendCapabilities.contains(.inspectBundle) {
                        openArchiveButton(in: target.store)
                    }
                    Button("复制 MCP 连接命令") {
                        target.ui.copy(target.store.mcpCommandString(for: run), feedback: "已复制 MCP 连接命令")
                    }
                    Button("在访达中显示运行目录") { Platform.reveal(run.databasePath) }
                    Divider()
                    Button("取消运行…", role: .destructive) { target.ui.cancellingRun = run }
                        .disabled(!["pending", "running", "failed"].contains(target.store.snapshot?.status ?? ""))
                } label: {
                    Label("更多", systemImage: "ellipsis")
                }
                .menuIndicator(.hidden)

                if visibleSplit == nil {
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
        // Home keeps a clean toolbar; opening an archive lives in the File menu.
    }

    private func openArchiveButton(in source: WorkbenchStore) -> some View {
        Button(inspectingArchive ? "正在校验记录…" : "打开运行记录…") {
            openArchive(in: source)
        }
        .disabled(inspectingArchive)
    }

    private func openArchive(in source: WorkbenchStore) {
        guard !inspectingArchive else { return }
        inspectingArchive = true
        Task {
            defer { inspectingArchive = false }
            do { archive = try await ArchivePanels.inspect(in: source) }
            catch { source.bannerErrorMessage = error.localizedDescription }
        }
    }

    private struct DriverAction {
        let title: String
        let help: String
        let perform: () -> Void
    }

    private func driverAction(store: WorkbenchStore, ui: UIState) -> DriverAction? {
        guard let snapshot = store.snapshot,
              ["pending", "running", "failed"].contains(snapshot.status) else {
            return nil
        }
        let state = store.driverStatus?.state ?? "idle"
        guard !["running", "starting"].contains(state) else { return nil }
        let needsDriver = snapshot.tasks.contains {
            ($0.isNative || $0.isIntegrator) && ["queued", "claimed"].contains($0.status)
        } || snapshot.tasks.contains { ParsedTaskInstruction.parse($0.instruction).isDispatchPlanner }
        guard needsDriver else { return nil }
        if store.savedRunConfig != nil {
            return DriverAction(title: "恢复", help: "使用上次的配置恢复后台执行器") {
                Task { await store.resumeDriver() }
            }
        }
        return DriverAction(title: "启动", help: "启动后台执行器 (⇧⌘R)") {
            ui.startingRun = store.selectedRun
        }
    }


}

struct SingleRunWorkspacePane: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @AppStorage("io.qiao.reduceFlowMotion") private var appReduceMotion = false
    let isInSplit: Bool
    var onActivatePane: (() -> Void)? = nil

    var body: some View {
        if let run = store.selectedRun {
            if let snapshot = store.snapshot {
                GeometryReader { geo in
                    let effectiveInspectorWidth = min(
                        ui.inspectorWidth,
                        max(280, floor(geo.size.width * (isInSplit ? 0.48 : 0.46)))
                    )
                    HStack(spacing: 0) {
                        RunView(
                            store: store,
                            ui: ui,
                            run: run,
                            snapshot: snapshot,
                            onActivatePane: onActivatePane
                        )
                        .frame(minWidth: isInSplit ? 240 : 420, maxWidth: .infinity, maxHeight: .infinity)
                        .clipped()

                        if ui.isShowingInspector {
                            InspectorResizeDivider(width: $ui.inspectorWidth)
                            InspectorView(store: store, ui: ui)
                                .frame(width: effectiveInspectorWidth)
                                .frame(maxHeight: .infinity)
                                .background(Palette.inspector)
                                .simultaneousGesture(TapGesture().onEnded { onActivatePane?() })
                                .transition(.move(edge: .trailing).combined(with: .opacity))
                        }
                    }
                    .animation(.snappy(duration: 0.22, extraBounce: 0), value: ui.isShowingInspector)
                    .transaction { transaction in
                        if reduceMotion || appReduceMotion {
                            transaction.animation = nil
                            transaction.disablesAnimations = true
                        }
                    }
                }
            } else {
                ProgressView()
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(Palette.canvas)
                    .contentShape(Rectangle())
                    .onTapGesture { onActivatePane?() }
            }
        } else if let session = ui.selectedExternalSession {
            ExternalSessionDetailView(store: store, ui: ui, session: session)
                .id(session.listID)
        } else {
            HomeDashboardView(store: store, ui: ui)
        }
    }
}

struct RunPaneActions: ViewModifier {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    @Environment(\.scenePhase) private var scenePhase

    func body(content: Content) -> some View {
        content
            .observeBackendConfiguration(for: store)
            .safeAreaInset(edge: .top, spacing: 0) {
                if let message = store.bannerErrorMessage {
                    HStack(alignment: .top, spacing: 10) {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .foregroundStyle(.orange)
                            .accessibilityLabel("操作没有完成")
                        ViewThatFits(in: .vertical) {
                            Text(message)
                            ScrollView { Text(message).frame(maxWidth: .infinity, alignment: .leading) }
                        }
                        .frame(maxWidth: .infinity, maxHeight: 120, alignment: .leading)
                        .fixedSize(horizontal: false, vertical: true)
                        .font(.callout)
                        .textSelection(.enabled)
                        Button { store.bannerErrorMessage = nil } label: {
                            Image(systemName: "xmark.circle")
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("关闭此提示")
                    }
                    .padding(10)
                    .background(.regularMaterial)
                }
            }
            .overlay(alignment: .bottom) {
                if let toast = ui.toast, scenePhase == .active {
                    Text(toast.message)
                        .font(.callout)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 7)
                        .background(.regularMaterial, in: Capsule())
                        .padding(.bottom, 12)
                        .allowsHitTesting(false)
                        .task(id: toast.id) {
                            AccessibilityNotification.Announcement(toast.message).post()
                            try? await Task.sleep(for: .seconds(2))
                            if !Task.isCancelled, ui.toast?.id == toast.id { ui.toast = nil }
                        }
                }
            }
            .composerSheet(isPresented: ui.appendingTo != nil, onDismiss: { ui.appendingTo = nil }) {
                ui.appendingTo.map { ComposerSheet(store: store, appendingTo: $0) }
            }
            .sheet(item: $ui.startingRun) { run in
                StartDriverSheet(store: store, run: run)
            }
            .sheet(item: $ui.diffSheet) { item in
                if store.selectedRunID == item.runID {
                    DiffSheet(store: store, taskID: item.id, ui: ui)
                }
            }
            .sheet(item: $ui.templateEditorDraft) { item in
                PipelineEditorView(
                    store: store,
                    initialPipeline: item.pipeline,
                    initialName: item.suggestedName,
                    savesAsTemplateOnly: true
                )
            }
            .confirmationDialog(
                ui.cancellingRun.map { "取消「\($0.title)」？" } ?? "取消这次运行？",
                isPresented: Binding(get: { ui.cancellingRun != nil }, set: { if !$0 { ui.cancellingRun = nil } }),
                titleVisibility: .visible, presenting: ui.cancellingRun
            ) { run in
                Button("取消运行", role: .destructive) {
                    Task {
                        guard store.selectedRunID == run.id else { return }
                        await store.cancelCurrentRun()
                    }
                }
                Button("继续运行", role: .cancel) {}
            } message: { _ in
                Text("取消后，后台会停止派发任务。已完成的提交和日志仍可查看。")
            }
            .onChange(of: store.selectedTaskID) { _, _ in ui.revisePreviewTaskID = nil }
            .onChange(of: store.selectedRunID) { _, _ in
                ui.appendingTo = nil
                ui.toast = nil
                ui.startingRun = nil
                ui.cancellingRun = nil
                ui.diffSheet = nil
            }
    }
}

// MARK: - Empty States

struct WelcomeView: View {
    let store: WorkbenchStore
    let ui: UIState

    var body: some View {
        VStack(spacing: 28) {
            HStack(alignment: .top, spacing: 0) {
                step("规划") { RoleGlyph(agent: "agy-cli", size: 34) }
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
                        .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
                }
            }
            .padding(.bottom, 8)

            VStack(spacing: 10) {
                Text("把一次改动交给一个团队")
                    .font(Typo.display)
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

struct BackendMissingView: View {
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
