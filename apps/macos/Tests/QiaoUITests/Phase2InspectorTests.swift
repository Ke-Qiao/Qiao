import Foundation
import Testing
@testable import QiaoKit
@testable import QiaoUI

@Suite("Phase 2 task inspector")
struct Phase2InspectorTests {
    @Test func guidanceOpensForHistoryUserChoiceOrTargetedFocus() {
        var draft = InterventionDraft()
        draft.inspect(attempt: 2)
        #expect(!draft.showsGuidance(hasHistory: false, addressed: false))
        #expect(draft.showsGuidance(hasHistory: true, addressed: false))
        draft.guidanceExpanded = true
        #expect(draft.showsGuidance(hasHistory: false, addressed: false))
        draft.guidanceExpanded = false
        #expect(!draft.showsGuidance(hasHistory: true, addressed: false))

        let run = UUID()
        let focus = SteeringFocus(runID: run, taskID: 3, attempt: 2, path: "Sources/App.swift")
        #expect(draft.showsGuidance(hasHistory: false, addressed: draft.matches(focus, runID: run, taskID: 3)))
        #expect(!draft.showsGuidance(hasHistory: false, addressed: draft.matches(focus, runID: run, taskID: 9)))
        draft.inspect(attempt: 3)
        #expect(draft.guidanceExpanded == nil)
        #expect(!draft.showsGuidance(hasHistory: false, addressed: draft.matches(focus, runID: run, taskID: 3)))
    }

    @Test @MainActor func workspaceRowUsesOnlyTheCurrentAvailableWorktree() {
        let store = WorkbenchStore(preview: true, persistsIndex: false)
        let task = TaskWire(id: 3, agent: "codex", instruction: "Edit", status: "claimed", token: nil, result: nil, role: "code")
        let snapshot = SnapshotWire(project: nil, tasks: [task], edges: [], status: "running", cursor: 1, approval: nil)
        let inspector = TaskInspector(store: store, ui: UIState(), task: task, snapshot: snapshot)
        store.taskAttempts[3] = [AttemptWire(number: 2, status: "claimed")]
        store.liveTaskWork[3] = .init(taskID: 3, attempt: 1, worktreePath: "/old", worktreeExists: true)
        #expect(inspector.worktreePath == nil)
        store.liveTaskWork[3] = .init(taskID: 3, attempt: 2, worktreePath: "/removed", worktreeExists: false)
        #expect(inspector.worktreePath == nil)
        store.liveTaskWork[3] = .init(taskID: 3, attempt: 2, worktreePath: "/current", worktreeExists: true)
        #expect(inspector.worktreePath == "/current")
    }

    @Test @MainActor func onlyRadarWarningsForTheSelectedTaskComeBeforeProgress() {
        let store = WorkbenchStore(preview: true, persistsIndex: false)
        let task = TaskWire(id: 3, agent: "codex", instruction: "Edit", status: "claimed", token: nil, result: nil, role: "code")
        let snapshot = SnapshotWire(project: nil, tasks: [task], edges: [], status: "running", cursor: 1, approval: nil)
        let inspector = TaskInspector(store: store, ui: UIState(), task: task, snapshot: snapshot)
        func report(unreadable: [Int64] = [], overlapping: [Int64] = []) -> CollisionReportWire {
            let overlap = CollisionOverlapWire(path: "Sources/App.swift", severity: .high, tasks: overlapping.map {
                CollisionTaskWire(taskID: $0, attempt: 1, agent: "codex", status: "claimed", touch: .dirty)
            })
            return CollisionReportWire(checkedAt: "fixture", parallelTasks: [1, 2, 3], unreadableTasks: unreadable,
                                       overlaps: overlapping.isEmpty ? [] : [overlap])
        }
        store.collisionReport = report()
        #expect(!inspector.hasRadarWarning)
        store.collisionReport = report(unreadable: [2], overlapping: [1, 2])
        #expect(!inspector.hasRadarWarning)
        store.collisionReport = report(unreadable: [3])
        #expect(inspector.hasRadarWarning)
        store.collisionReport = report(overlapping: [2, 3])
        #expect(inspector.hasRadarWarning)
    }
}
