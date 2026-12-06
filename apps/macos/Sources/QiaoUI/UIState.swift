import AppKit
import Observation
import QiaoKit
import SwiftUI

public enum FlowMode: String, CaseIterable, Identifiable, Sendable {
    case flow = "流程"
    case activity = "活动"
    case flight = "回放"

    public var id: String { rawValue }

    @MainActor static func available(in store: WorkbenchStore) -> [FlowMode] {
        allCases.filter { $0 != .flight || store.backendCapabilities.contains(.timeline) }
    }
}

public enum InspectorTab: String, CaseIterable, Identifiable, Sendable {
    case overview = "概览"
    case changes = "变更"
    case history = "历史"

    public var id: String { rawValue }
}

public enum ActivityEventFilter: String, CaseIterable, Identifiable, Sendable {
    case all = "全部"
    case transitions = "状态流转"
    case issues = "异常与返工"
    case modelsAndMerge = "模型与合入"

    public var id: String { rawValue }

    public func matches(_ event: RunEventWire) -> Bool {
        switch self {
        case .all:
            return true
        case .transitions:
            return ["task_created", "task_status", "task_taken_over", "snapshot"].contains(event.kind)
        case .issues:
            return ["failed", "blocked", "abandoned"].contains(event.status)
                || ["review_requested", "candidate_invalidated", "run_cancelled"].contains(event.kind)
        case .modelsAndMerge:
            return ["model_selected", "model_policy_changed", "review_ready", "candidate_invalidated", "review_approved"].contains(event.kind)
        }
    }
}

public struct DiffSheetItem: Identifiable, Hashable, Sendable {
    public let id: Int64
    public let runID: UUID

    public init(id: Int64, runID: UUID) {
        self.id = id
        self.runID = runID
    }
}

extension SnapshotWire {
    /// Keep live annotations attached to their coding task as the integrator moves from claimed to reviewable.
    func feedbackRecipients(for reviewed: TaskWire) -> [TaskWire] {
        guard reviewed.isIntegrator else { return reviewed.isCodingRole ? [reviewed] : [] }
        let parents = Dictionary(grouping: edges, by: \.to)
        var ancestors: Set<Int64> = []
        var pending = [reviewed.id]
        while let id = pending.popLast() {
            for edge in parents[id] ?? [] where ancestors.insert(edge.from).inserted {
                pending.append(edge.from)
            }
        }
        return tasks.filter { $0.isCodingRole && ancestors.contains($0.id) }
    }

    func canRevise(_ task: TaskWire) -> Bool {
        guard approval == nil, status != "cancelled", task.isCodingRole, task.status == "completed" else { return false }
        let affected = DAGLayoutEngine.affectedDescendants(of: task.id, edges: edges)
        let downstream = tasks.lazy.filter { affected.contains($0.id) }
        return downstream.contains(where: \.isIntegrator) && !downstream.contains { $0.status == "claimed" }
    }
}

public struct PipelineTemplateDraftItem: Identifiable, Sendable, Equatable {
    public let id: UUID
    public let suggestedName: String
    public let pipeline: PipelineWire

    public init(id: UUID = UUID(), suggestedName: String, pipeline: PipelineWire) {
        self.id = id
        self.suggestedName = suggestedName
        self.pipeline = pipeline
    }
}

public enum SplitSide: String, Sendable, Equatable {
    case leading
    case trailing
}

public enum ActivePane: String, Sendable, Equatable {
    case primary
    case split
}

public enum SidebarRunFilter: String, CaseIterable, Identifiable, Sendable {
    case all = "全部"
    case needsAttention = "需我处理"
    case running = "运行中"
    case unread = "未读"

    public var id: String { rawValue }

    public func matches(_ run: RunRecord) -> Bool {
        switch self {
        case .all:
            return true
        case .needsAttention:
            return run.needsAttention
        case .running:
            return run.lastKnownStatus == "running"
        case .unread:
            return run.isUnread
        }
    }
}

enum SidebarRunDirection {
    case previous, next

    func target(from selected: UUID?, in visible: [UUID]) -> UUID? {
        guard let selected, let index = visible.firstIndex(of: selected) else {
            return self == .next ? visible.first : visible.last
        }
        let neighbor = index + (self == .next ? 1 : -1)
        return visible.indices.contains(neighbor) ? visible[neighbor] : nil
    }
}

// D1: SplitPane MUST be @Observable so mutating `side` triggers immediate SwiftUI layout invalidation.
@Observable
@MainActor
public final class SplitPane: Identifiable {
    public let id: UUID
    public var side: SplitSide
    public let store: WorkbenchStore
    public let ui: UIState

    public init(run: RunRecord, side: SplitSide, sourceStore: WorkbenchStore? = nil) {
        self.id = run.id
        self.side = side
        self.ui = UIState()

        if let sourceStore, sourceStore.isPreview {
            let previewStore = WorkbenchStore(preview: true, persistsIndex: false)
            previewStore.developerMode = sourceStore.developerMode
            previewStore.resolvedExecutableURL = sourceStore.resolvedExecutableURL
            previewStore.runs = [run]
            previewStore.selectedRunID = run.id
            previewStore.snapshot = sourceStore.snapshot
            previewStore.events = sourceStore.events
            previewStore.driverStatus = sourceStore.driverStatus
            previewStore.savedRunConfig = sourceStore.savedRunConfig
            previewStore.sessions = sourceStore.sessions
            previewStore.inventory = sourceStore.inventory
            previewStore.modelPolicy = sourceStore.modelPolicy
            previewStore.taskReviews = sourceStore.taskReviews
            previewStore.taskAttempts = sourceStore.taskAttempts
            previewStore.liveTaskWork = sourceStore.liveTaskWork
            previewStore.runUsage = sourceStore.runUsage
            previewStore.taskActivityStreams = sourceStore.taskActivityStreams
            previewStore.taskCheckLogStreams = sourceStore.taskCheckLogStreams
            self.store = previewStore
        } else {
            let secondaryStore = WorkbenchStore(persistsIndex: false)
            secondaryStore.resolvedExecutableURL = sourceStore?.resolvedExecutableURL ?? BackendLocator.resolve()
            if let sourceStore {
                secondaryStore.onMetadataSync = { [weak sourceStore, weak secondaryStore] runID, status, approved, proj in
                    sourceStore?.applyForwardedRunMetadata(
                        runID: runID,
                        status: status,
                        isApproved: approved,
                        projectPath: proj,
                        sidebarStatus: secondaryStore?.selectedRun?.sidebarStatus,
                        pullRequestURL: secondaryStore?.runs.first { $0.id == runID }?.pullRequestURL
                    )
                }
            }
            secondaryStore.runs = [run]
            secondaryStore.selectedRunID = run.id
            self.store = secondaryStore
        }
    }
}

/// Window-level presentation state, shared by the menu bar and the views.
@Observable
@MainActor
public final class UIState {
    public var isPresentingComposer = false
    var isComposerSuspended = false
    var requestedSettingsCategory: QiaoSettingsCategory?
    public var prefilledProjectPath: String?
    public var prefilledRequest: String = ""
    public var prefilledOrchestrationMode: String?
    var prefilledCheckMode: CheckMode?
    var prefilledCheck: [String]?
    var prefilledPreviewOptions: PreviewGateOptions?
    var prefilledPipeline: PipelineWire?
    var prefilledCapsule: ContextCapsuleWire?
    var pendingComposerRecipe: RecipeWire?
    private var composerRequestID = UUID()
    public var startingRun: RunRecord?
    public var appendingTo: RunRecord?
    public var cancellingRun: RunRecord?
    struct Toast: Identifiable, Equatable {
        let id = UUID()
        let message: String
    }
    var toast: Toast?

    @discardableResult
    func copy(_ value: String, feedback: String = "已复制") -> Bool {
        guard Platform.copy(value) else {
            toast = Toast(message: "复制失败，请重试。")
            return false
        }
        toast = Toast(message: feedback)
        return true
    }

    public var isShowingInspector = false
    public var inspectorWidth: CGFloat = 384
    public var mode: FlowMode = .flow
    private var graphConversationRuns: Set<UUID> = []
    let questionPresentation = QuestionPresentationState()

    func showsConversationDocument(runID: UUID, snapshot: SnapshotWire, developerMode: Bool) -> Bool {
        !developerMode && mode == .flow && snapshot.isStandaloneConversation && !graphConversationRuns.contains(runID)
    }

    func documentShortcutQuestion(in snapshot: SnapshotWire, runID: UUID?) -> Int64? {
        let pending = snapshot.activePendingQuestions
        let selected = questionPresentation.selectedID(in: runID)
        return pending.first { $0.id == selected }?.id ?? pending.first?.id
    }

    func inspectorHandlesQuestionShortcut(_ card: TaskQuestionCardWire, in store: WorkbenchStore) -> Bool {
        guard isShowingInspector, inspectorTab == .overview, store.selectedTaskID == card.taskID,
              let runID = store.selectedRunID, let snapshot = store.snapshot else { return false }
        if showsConversationDocument(runID: runID, snapshot: snapshot, developerMode: store.developerMode) {
            return documentShortcutQuestion(in: snapshot, runID: runID) == card.id
        }
        return !questionPresentation.isExpanded(in: runID)
    }

    func setConversationDocument(_ showsDocument: Bool, for runID: UUID) {
        if showsDocument { graphConversationRuns.remove(runID) }
        else { graphConversationRuns.insert(runID) }
    }

    func toggleInspector(in store: WorkbenchStore) {
        if isShowingInspector {
            dismissInspector(in: store)
            return
        }
        if store.selectedTaskID == nil, let snapshot = store.snapshot, let runID = store.selectedRunID,
           showsConversationDocument(runID: runID, snapshot: snapshot, developerMode: store.developerMode) {
            store.selectedTaskID = snapshot.tasks.map(\.id).max()
        }
        isShowingInspector = true
    }

    var isFlowFitToWidth = true
    public var activityFilter: ActivityEventFilter = .all
    public var inspectorTab: InspectorTab = .overview
    var steeringFocus: SteeringFocus?
    public var revisePreviewTaskID: Int64?
    public var diffSheet: DiffSheetItem?
    var diffSearchFocusToken = 0
    private var reviseDrafts: [DiffSheetItem: String] = [:]
    public var templateEditorDraft: PipelineTemplateDraftItem?

    // Sidebar conversation management, search/filter & split workspace state
    public var sidebarSearchQuery = ""
    public var sidebarFilter: SidebarRunFilter = .all
    public var sidebarSearchFocusToken = 0
    public var renamingRunID: UUID?
    public var deletingRun: RunRecord?
    public var splitPane: SplitPane?
    public var splitFraction: CGFloat = 0.5

    // External agent sessions opened inside Qiao. Replies are kept as local drafts until the
    // backend can relay them into the original agent (see `ExternalSessionChannel`).
    public var selectedExternalSession: ExternalAgentSession?
    var externalSessionDrafts: [String: [ExternalSessionMessage]] = [:]
    /// Bumped by File ▸ 打开运行记录… so the window that owns the replay sheet can present it.
    var archiveOpenToken = 0

    public func selectExternalSession(_ session: ExternalAgentSession, in store: WorkbenchStore) {
        activePane = .primary
        if store.selectedRunID != nil { store.selectedRunID = nil }
        selectedExternalSession = session
    }

    func selectSidebarRun(_ id: UUID, in store: WorkbenchStore) {
        activePane = .primary
        closeExternalSession()
        store.selectedRunID = id
        store.markRunRead(id)
    }

    public func closeExternalSession() {
        selectedExternalSession = nil
    }
    public var activePane: ActivePane = .primary
    private(set) var pendingNotificationTarget: RunNotificationTarget?

    public func navigate(to target: RunNotificationTarget, in primaryStore: WorkbenchStore) {
        guard primaryStore.runs.contains(where: { $0.id == target.runID }) else {
            pendingNotificationTarget = nil
            primaryStore.bannerErrorMessage = "这条通知对应的运行已从侧栏移除。"
            return
        }
        pendingNotificationTarget = target
        isComposerSuspended = isPresentingComposer
        if visibleSplit(in: primaryStore)?.id == target.runID {
            activePane = .split
        } else {
            if splitPane?.id == target.runID { closeSplit(in: primaryStore) }
            activePane = .primary
            primaryStore.selectedRunID = target.runID
        }
        primaryStore.markRunRead(target.runID)
    }

    func resolvePendingNotification(in primaryStore: WorkbenchStore) {
        guard let target = pendingNotificationTarget else { return }
        let pane = activeWorkspace(primaryStore: primaryStore)
        guard pane.store.selectedRunID == target.runID else {
            pendingNotificationTarget = nil
            return
        }
        guard let snapshot = pane.store.snapshot else { return }
        pane.store.selectedTaskID = target.taskID.flatMap { id in
            snapshot.tasks.contains(where: { $0.id == id }) ? id : nil
        }
        pane.ui.inspectorTab = .overview
        pane.ui.isShowingInspector = true
        pendingNotificationTarget = nil
    }

    public init() {}

    public func focusSidebarSearch() {
        sidebarSearchFocusToken += 1
    }

    var presentedDiffUI: UIState? {
        if diffSheet != nil { return self }
        if let other = splitPane?.ui, other.diffSheet != nil { return other }
        return nil
    }

    func focusFind(in focusedSheet: UIState? = nil) {
        if let sheet = focusedSheet ?? presentedDiffUI { sheet.diffSearchFocusToken += 1 }
        else { focusSidebarSearch() }
    }

    func reviseDraft(for key: DiffSheetItem) -> Binding<String> {
        Binding(get: { self.reviseDrafts[key] ?? "" }, set: { value in
            self.reviseDrafts[key] = value.isEmpty ? nil : value
        })
    }

    func quote(path: String, line: Int?, into key: DiffSheetItem) {
        var draft = reviseDrafts[key] ?? ""
        if !draft.isEmpty && !draft.hasSuffix("\n") { draft += "\n" }
        let reference = path.rangeOfCharacter(from: .controlCharacters) == nil ? path : path.debugDescription
        draft += reference + (line.map { ":\($0)" } ?? "") + ": "
        reviseDrafts[key] = draft
    }

    public func activeWorkspace(primaryStore: WorkbenchStore) -> (store: WorkbenchStore, ui: UIState) {
        if activePane == .split, let split = visibleSplit(in: primaryStore) {
            return (split.store, split.ui)
        }
        return (primaryStore, self)
    }

    func visibleSplit(in store: WorkbenchStore) -> SplitPane? {
        guard store.selectedRun != nil, store.isPreview || store.resolvedExecutableURL != nil else { return nil }
        return splitPane
    }

    /// Opens the detail panel for an agent, or closes it if clicking the already-open agent card.
    public func selectAgent(_ taskID: Int64, in store: WorkbenchStore) {
        if store.selectedTaskID == taskID && isShowingInspector {
            dismissInspector(in: store)
        } else {
            store.selectedTaskID = taskID
            isShowingInspector = true
        }
    }

    /// Dismisses the right panel and clears agent selection.
    public func dismissInspector(in store: WorkbenchStore) {
        guard isShowingInspector || store.selectedTaskID != nil else { return }
        store.selectedTaskID = nil
        steeringFocus = nil
        revisePreviewTaskID = nil
        isShowingInspector = false
    }

    public func openComposer(
        forProjectPath path: String? = nil,
        initialRequest: String = "",
        initialMode: String? = nil,
        initialCheck: [String]? = nil,
        checkMode: CheckMode? = nil,
        previewOptions: PreviewGateOptions? = nil,
        initialPipeline: PipelineWire? = nil,
        contextCapsule: ContextCapsuleWire? = nil
    ) {
        composerRequestID = UUID()
        if isPresentingComposer && isComposerSuspended {
            isComposerSuspended = false
            return
        }
        isComposerSuspended = false
        pendingComposerRecipe = nil
        prefilledProjectPath = path
        prefilledRequest = initialRequest
        prefilledOrchestrationMode = initialMode
        prefilledCheck = initialCheck
        prefilledCheckMode = checkMode
        prefilledPreviewOptions = previewOptions
        prefilledPipeline = initialPipeline
        prefilledCapsule = contextCapsule
        isPresentingComposer = true
    }

    func openHandoff(from session: ExternalAgentSession, in store: WorkbenchStore) {
        let requestID = UUID()
        composerRequestID = requestID
        Task {
            let capsule = await SessionDistiller.distill(session)
            guard requestID == composerRequestID, store.selectedRunID == nil else { return }
            openComposer(forProjectPath: session.projectPath, initialRequest: capsule.sourceTitle,
                         initialMode: "auto", contextCapsule: capsule)
        }
    }

    public func openRerun(_ run: RunRecord, in store: WorkbenchStore) {
        let requestID = UUID()
        composerRequestID = requestID
        Task {
            do {
                let draft = try await store.draftForRerun(run)
                guard requestID == composerRequestID else { return }
                openComposer(forProjectPath: draft.projectPath, initialRequest: draft.request, initialMode: "custom",
                             initialCheck: draft.checkCommand, checkMode: draft.checkMode, previewOptions: draft.previewOptions, initialPipeline: draft.pipeline)
            } catch {
                if requestID == composerRequestID { store.bannerErrorMessage = error.localizedDescription }
            }
        }
    }

    public func openTemplateExtractor(for run: RunRecord, in store: WorkbenchStore) {
        Task {
            do {
                let extracted = try await store.extractPipelineDraft(for: run)
                templateEditorDraft = PipelineTemplateDraftItem(
                    suggestedName: run.title,
                    pipeline: extracted
                )
            } catch {
                store.bannerErrorMessage = "无法从该运行提取管线模板：\(error.localizedDescription)"
            }
        }
    }

    public func openSplit(run: RunRecord, side: SplitSide, in primaryStore: WorkbenchStore) {
        if primaryStore.selectedRunID == nil {
            primaryStore.selectedRunID = run.id
            primaryStore.markRunRead(run.id)
            return
        }
        if let existing = splitPane {
            if existing.id == run.id {
                existing.side = side
                activePane = .split
                return
            }
            let oldStore = existing.store
            Task { await oldStore.detach() }
        }
        primaryStore.markRunRead(run.id)
        primaryStore.activeSecondaryRunID = run.id
        splitPane = SplitPane(run: run, side: side, sourceStore: primaryStore)
        activePane = .split
    }

    public func closeSplit(in primaryStore: WorkbenchStore? = nil) {
        guard let existing = splitPane else { return }
        splitPane = nil
        activePane = .primary
        primaryStore?.activeSecondaryRunID = nil
        let oldStore = existing.store
        Task { await oldStore.detach() }
    }

    public func promoteSplitToPrimary(into primaryStore: WorkbenchStore) {
        guard let existing = splitPane else { return }
        let targetID = existing.id
        closeSplit(in: primaryStore)
        primaryStore.selectedRunID = targetID
        primaryStore.markRunRead(targetID)
    }

    public func syncSplitMetadata(from runs: [RunRecord]) {
        guard let split = splitPane,
              let updated = runs.first(where: { $0.id == split.id }) else { return }
        split.store.runs = [updated]
    }
}

enum Platform {
    @discardableResult
    static func copy(_ string: String) -> Bool {
        NSPasteboard.general.clearContents()
        return NSPasteboard.general.setString(string, forType: .string)
    }

    static func reveal(_ path: String) {
        let url = URL(fileURLWithPath: path)
        if FileManager.default.fileExists(atPath: path) {
            NSWorkspace.shared.activateFileViewerSelecting([url])
        } else if FileManager.default.fileExists(atPath: url.deletingLastPathComponent().path) {
            NSWorkspace.shared.open(url.deletingLastPathComponent())
        }
    }

    static func openTerminal(at path: String) {
        guard FileManager.default.fileExists(atPath: path) else { return }
        let url = URL(fileURLWithPath: path)
        if let terminal = NSWorkspace.shared.urlForApplication(withBundleIdentifier: "com.apple.Terminal") {
            NSWorkspace.shared.open([url], withApplicationAt: terminal, configuration: NSWorkspace.OpenConfiguration())
        } else {
            NSWorkspace.shared.open(url)
        }
    }

    @MainActor
    static func chooseDirectory(title: String, message: String? = nil) -> URL? {
        let panel = NSOpenPanel()
        panel.title = title
        panel.message = message
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = true
        panel.allowsMultipleSelection = false
        return panel.runModal() == .OK ? panel.url : nil
    }

    @MainActor
    static func chooseFile(title: String) -> URL? {
        let panel = NSOpenPanel()
        panel.title = title
        panel.canChooseDirectories = false
        panel.canChooseFiles = true
        panel.allowsMultipleSelection = false
        return panel.runModal() == .OK ? panel.url : nil
    }

    @MainActor
    static func openDatabase(into store: WorkbenchStore) {
        guard let url = chooseFile(title: "打开 Qiao 运行数据库") else { return }
        Task {
            do {
                try await store.openExistingDatabase(at: url)
            } catch {
                store.bannerErrorMessage = error.localizedDescription
            }
        }
    }
}
