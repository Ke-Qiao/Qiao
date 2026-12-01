import Foundation
import Testing
@testable import QiaoKit
@testable import QiaoUI

@Suite("Wave 1 radar and steering UI")
struct Wave1RadarSteeringUITests {
    private func task(_ id: Int64, _ status: String = "claimed", role: String = "code") -> TaskWire {
        TaskWire(id: id, agent: "codex", instruction: "edit", status: status, token: nil, result: nil, role: role)
    }

    private func snapshot(_ tasks: [TaskWire], _ edges: [EdgeWire] = [], status: String = "running") -> SnapshotWire {
        SnapshotWire(project: nil, tasks: tasks, edges: edges, status: status, cursor: 9, approval: nil)
    }

    @Test func onlySiblingCardsShareDecorativeEdgesAndNavigationFollowsTheDAG() {
        let snap = snapshot([task(1, "completed", role: "plan"), task(2), task(3), task(4), task(5)],
                            [.init(from: 1, to: 2), .init(from: 1, to: 3), .init(from: 1, to: 4), .init(from: 2, to: 5)])
        let layout = DerivedSnapshot.build(from: snap).layout
        func overlap(_ path: String, _ ids: [Int64]) -> CollisionOverlapWire {
            .init(path: path, severity: .high, tasks: ids.map {
                .init(taskID: $0, attempt: 1, agent: "codex", status: "claimed", touch: .dirty)
            })
        }
        let report = CollisionReportWire(checkedAt: "2026-12-02T09:40:00Z", parallelTasks: [2, 3, 4, 5],
            unreadableTasks: [], overlaps: [overlap("a", [2, 4]), overlap("b", [2, 4]), overlap("c", [4, 5])])
        let edges = report.siblingConnectors(in: layout)
        #expect(edges.count == 1 && edges[0].tone == .collision)
        #expect(edges[0].from == "task-2" && edges[0].to == "task-4")
        #expect(report.overlaps(for: 3).isEmpty && report.overlaps(for: 4).count == 3)
        #expect(layout.neighborTaskID(from: 2, direction: .down) == 3)
        #expect(layout.neighborTaskID(from: 3, direction: .up) == 2)
        #expect(layout.neighborTaskID(from: 2, direction: .right) == 5)
        #expect(layout.neighborTaskID(from: 5, direction: .left) == 2)
        #expect(CollisionTaskWire.Touch.both.label == "已提交 · 未提交")
    }

    @Test func eligibilityIncludesIndependentBranchesAtDifferentDepths() {
        let chain = snapshot([task(1), task(2, role: "report"), task(3)], [.init(from: 1, to: 2), .init(from: 2, to: 3)])
        #expect(!DerivedSnapshot.build(from: chain).hasParallelCodingTasks)
        let uneven = snapshot([task(1), task(2, role: "plan"), task(3)], [.init(from: 2, to: 3)])
        #expect(DerivedSnapshot.build(from: uneven).hasParallelCodingTasks)
        #expect(!DerivedSnapshot.build(from: snapshot([task(1), task(2, role: "plan")])).hasParallelCodingTasks)
    }

    @Test func actionsAndWorktreeBelongToTheCurrentTaskAndAttempt() {
        let claimed = task(1), queued = task(1, "queued"), failed = task(1, "failed"), done = task(1, "completed")
        let live = snapshot([claimed])
        #expect(queued.canSteer(in: live) && claimed.canSteer(in: live) && !failed.canSteer(in: live))
        #expect(queued.canTakeOver(in: live) && claimed.canTakeOver(in: live) && failed.canTakeOver(in: live))
        #expect(!done.canTakeOver(in: live) && !task(2, role: "plan").canTakeOver(in: live))
        let attempt = AttemptWire(number: 2, status: "claimed", worktree: "/kept")
        let retained = AttemptWire(number: 2, status: "failed", worktree: "/kept")
        let unrecorded = AttemptWire(number: 2, status: "claimed")
        #expect(claimed.canSubmitHumanPatch(in: live, attempt: attempt, path: "/kept"))
        #expect(failed.canSubmitHumanPatch(in: live, attempt: retained, path: "/kept"))
        #expect(!queued.canSubmitHumanPatch(in: live, attempt: attempt, path: "/kept"))
        #expect(!claimed.canSubmitHumanPatch(in: live, attempt: attempt, path: "/other"))
        #expect(!claimed.canSubmitHumanPatch(in: live, attempt: unrecorded, path: "/guessed"))
        let cancelled = snapshot([claimed], status: "cancelled")
        #expect(!claimed.canSteer(in: cancelled) && !claimed.canTakeOver(in: cancelled))
        #expect(!claimed.canSubmitHumanPatch(in: cancelled, attempt: attempt, path: "/kept"))
        let work = LiveTaskWorkSnapshot(taskID: 1, attempt: 2, worktreePath: "/kept", worktreeExists: true)
        #expect(claimed.interventionWorktree(attempt: attempt, live: work) == "/kept")
        #expect(claimed.interventionWorktree(attempt: .init(number: 2, status: "claimed", worktree: "/other"), live: work) == nil)
        #expect(claimed.interventionWorktree(attempt: .init(number: 3, status: "claimed"), live: work) == nil)
        #expect(queued.interventionWorktree(attempt: .init(number: 2, status: "claimed"), live: work) == nil)
        #expect(task(2).interventionWorktree(attempt: .init(number: 2, status: "claimed"), live: work) == nil)
        #expect([GuidanceEntryWire.Status.pending, .delivered, .acked].map(\.label) == ["待投递", "已投递", "已确认"])
    }

    @Test func nativeTakeoverCanStopSurvivorsOfAFailedAttempt() {
        #expect(task(1).canRequestNativeStop && task(1, "failed").canRequestNativeStop)
        #expect(!task(1, "queued").canRequestNativeStop && !task(1, "completed").canRequestNativeStop)
        let external = TaskWire(id: 1, agent: "agy", instruction: "edit", status: "claimed", token: nil, result: nil, role: "code")
        #expect(!external.canRequestNativeStop && !task(1, role: "plan").canRequestNativeStop)
    }

    @Test func draftsSurviveRefreshAndCannotTargetAReplacementAttempt() {
        let run = UUID(), focus = SteeringFocus(runID: run, taskID: 2, attempt: 3, path: "shared")
        var draft = InterventionDraft()
        draft.inspect(attempt: 3)
        draft.message = "保留接口"
        draft.patchSummary = "人工修订"
        draft.invalidateInFlight = true
        draft.inspect(attempt: nil)
        draft.inspect(attempt: 3)
        #expect(draft.matches(focus, runID: run, taskID: 2))
        #expect(!draft.matches(focus, runID: UUID(), taskID: 2) && !draft.matches(focus, runID: run, taskID: 1))
        #expect(draft.message == "保留接口" && draft.patchSummary == "人工修订" && draft.invalidateInFlight)
        draft.inspect(attempt: 4)
        #expect(!draft.matches(focus, runID: run, taskID: 2))
        #expect(draft.message.isEmpty && draft.patchSummary.isEmpty && !draft.invalidateInFlight)
    }

    @Test @MainActor func shortcutsOpenTheRightTaskAndCarryThePathOnlyWhenSteering() {
        let store = WorkbenchStore(preview: true, persistsIndex: false), ui = UIState()
        let runID = UUID()
        store.selectedRunID = runID
        store.snapshot = snapshot([task(1), task(2)])
        ui.inspectorTab = .changes
        let peer = CollisionTaskWire(taskID: 2, attempt: 3, agent: "codex", status: "claimed", touch: .dirty)
        ui.inspectCollision(peer, in: store, steerAbout: "src/公共.swift")
        #expect(ui.isShowingInspector && ui.inspectorTab == .overview && store.selectedTaskID == 2)
        #expect(ui.steeringFocus == SteeringFocus(runID: runID, taskID: 2, attempt: 3, path: "src/公共.swift"))
        ui.inspectCollision(peer, in: store)
        #expect(ui.isShowingInspector && ui.steeringFocus == nil)
        ui.inspectCollision(peer, in: store, steerAbout: "file")
        ui.dismissInspector(in: store)
        #expect(ui.steeringFocus == nil && !ui.isShowingInspector)
    }
}
