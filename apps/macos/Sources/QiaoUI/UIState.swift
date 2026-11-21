import AppKit
import QiaoKit
import SwiftUI

public enum FlowMode: String, CaseIterable, Identifiable, Sendable {
    case flow = "流程"
    case activity = "活动"

    public var id: String { rawValue }
}

public enum InspectorTab: String, CaseIterable, Identifiable, Sendable {
    case overview = "概览"
    case changes = "变更"
    case history = "历史"

    public var id: String { rawValue }
}

public struct DiffSheetItem: Identifiable, Sendable {
    public let id: Int64
    public let runID: UUID
}

public enum SplitSide: String, Sendable {
    case leading
    case trailing
}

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
            self.store = previewStore
        } else {
            let secondaryStore = WorkbenchStore(persistsIndex: false)
            secondaryStore.resolvedExecutableURL = sourceStore?.resolvedExecutableURL ?? BackendLocator.resolve()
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
    public var prefilledProjectPath: String?
    public var startingRun: RunRecord?
    public var cancellingRun: RunRecord?
    public var isShowingInspector = false
    public var inspectorWidth: CGFloat = 384
    public var mode: FlowMode = .flow
    public var inspectorTab: InspectorTab = .overview
    public var revisePreviewTaskID: Int64?
    public var diffSheet: DiffSheetItem?

    // Sidebar conversation management & split workspace state
    public var renamingRunID: UUID?
    public var deletingRun: RunRecord?
    public var splitPane: SplitPane?
    public var splitFraction: CGFloat = 0.5

    public init() {}

    /// Opens the detail panel for an agent, or closes it if clicking the already-open agent card.
    public func selectAgent(_ taskID: Int64, in store: WorkbenchStore) {
        if store.selectedTaskID == taskID && isShowingInspector {
            dismissInspector(in: store)
        } else {
            store.selectedTaskID = taskID
            isShowingInspector = true
        }
    }

    /// Dismisses the right panel and clears agent selection (triggered by clicking blank canvas, Esc, or close button).
    public func dismissInspector(in store: WorkbenchStore) {
        guard isShowingInspector || store.selectedTaskID != nil else { return }
        store.selectedTaskID = nil
        revisePreviewTaskID = nil
        isShowingInspector = false
    }

    public func openComposer(forProjectPath path: String? = nil) {
        prefilledProjectPath = path
        isPresentingComposer = true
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
                return
            }
            let oldStore = existing.store
            Task { await oldStore.detach() }
        }
        primaryStore.markRunRead(run.id)
        splitPane = SplitPane(run: run, side: side, sourceStore: primaryStore)
    }

    public func closeSplit() {
        guard let existing = splitPane else { return }
        splitPane = nil
        let oldStore = existing.store
        Task { await oldStore.detach() }
    }

    public func promoteSplitToPrimary(into primaryStore: WorkbenchStore) {
        guard let existing = splitPane else { return }
        let targetID = existing.id
        closeSplit()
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
    static func copy(_ string: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(string, forType: .string)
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
