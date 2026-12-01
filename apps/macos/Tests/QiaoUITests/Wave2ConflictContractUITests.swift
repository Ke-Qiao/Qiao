import Foundation
import Testing
@testable import QiaoKit
@testable import QiaoUI

@MainActor
@Suite("Wave 2 pipeline and inspector state")
struct Wave2ConflictContractUITests {
    private func task(_ agent: String, _ status: String, result: String? = nil) -> TaskWire {
        TaskWire(id: 7, agent: agent, instruction: "test", status: status, token: nil, result: result)
    }

    private func attempt(_ number: UInt32, _ status: String) throws -> AttemptWire {
        try JSONDecoder().decode(AttemptWire.self, from: Data(#"{"number":\#(number),"status":"\#(status)"}"#.utf8))
    }

    private func conflict(_ status: String, agent: String? = nil, path: String = "src/a",
                          previous: [ConflictInfoWire]? = nil) -> ConflictInfoWire {
        .init(taskID: 7, attempt: previous == nil ? 1 : 2, worktreePath: "/fixture", baseCommit: nil,
              oursCommit: "ours", theirsCommit: "theirs", conflictedPaths: [path],
              resolutionCommit: ["resolved", "check_failed"].contains(status) ? "intermediate-merge" : nil,
              resolutionDiffSummary: nil, diffTruncated: false, resolverAgent: agent, status: status, previous: previous)
    }

    @Test func failedIntegratorOnlyOffersMediationForItsCurrentAttempt() throws {
        let failed = task("integrator", "failed")
        let first = try attempt(1, "failed")
        func state(_ status: String) -> ConflictPresentation? {
            ConflictPresentation(task: failed, attempt: first, info: conflict(status), reviewed: nil)
        }
        #expect(state("conflicted")?.phase == .pending && state("conflicted")?.expectedAttempt == 1)
        #expect(state("conflicted")?.paths == ["src/a"])
        #expect(state("resolution_failed")?.phase == .resolutionFailed)
        #expect(state("check_failed")?.phase == .checkFailed)
        #expect(state("check_failed")?.phase.offersResolver == false && state("resolution_failed")?.phase.offersResolver == true)
        #expect(state("resolving")?.expectedAttempt == nil)
        #expect(ConflictPresentation(task: failed, attempt: try attempt(2, "failed"), info: conflict("conflicted"), reviewed: nil) == nil)
        #expect(ConflictPresentation(task: task("codex", "failed"), attempt: first, info: conflict("conflicted"), reviewed: nil) == nil)
        let legacy = try JSONDecoder().decode(TaskWire.self, from: Data(#"""
        {"id":7,"agent":"integrator","instruction":"merge","status":"failed","conflict":{"worktree":"/old",
        "conflicted_files":["a file"],"summary":"merge failed"}}
        """#.utf8))
        let fallback = ConflictPresentation(task: legacy, attempt: nil, info: nil, reviewed: nil)
        #expect(fallback?.paths == ["a file"] && fallback?.expectedAttempt == nil)
        #expect(ConflictPresentation(task: legacy, attempt: first, info: nil, reviewed: nil)?.expectedAttempt == 1)
    }

    @Test func candidateBadgeAndApprovalFollowTheReviewedMergeChain() throws {
        let store = WorkbenchStore(preview: true)
        store.selectedRunID = UUID()
        store.snapshot = try JSONDecoder().decode(SnapshotWire.self, from: Data(#"""
        {"tasks":[{"id":7,"agent":"integrator","instruction":"verify","status":"completed"}],"edges":[],
         "status":"completed","cursor":11,"active_review_task_id":7,"active_review_revision":4}
        """#.utf8))
        let gate = try #require(store.snapshot?.tasks.first)
        let first = conflict("resolved", agent: "claude", path: "left")
        let last = conflict("resolved", path: "right", previous: [first])
        store.conflictInfoByTask[gate.id] = first
        #expect(store.conflictPresentation(for: gate) == nil)
        var review = ReviewWire(taskID: 7, attempt: 3, commit: "tested-tip", reviewRevision: 4, diff: "",
                                diffTruncated: false, checkLog: nil, logTruncated: false)
        review.conflictResolution = last
        store.taskReviews[gate.id] = try JSONDecoder().decode(ReviewWire.self, from: JSONEncoder().encode(review))
        #expect(store.conflictPresentation(for: gate)?.phase == .aiResolved)
        #expect(store.taskReviews[7]?.conflictResolution?.previous?.first?.conflictedPaths == ["left"])
        #expect(store.taskReviews[7]?.conflictResolution?.conflictedPaths == ["right"])
        let target = try #require(ApprovalTarget(store: store, review: review))
        #expect(target.commit == "tested-tip" && target.reviewRevision == 4)
        review.conflictResolution = conflict("resolved")
        store.taskReviews[gate.id] = review
        #expect(store.conflictPresentation(for: gate)?.phase == .manuallyResolved)
        #expect(ConflictPresentation(task: task("integrator", "queued"), attempt: nil, info: conflict("resolving"), reviewed: nil)?.phase == .resolving)
    }

    @Test func contractBadgesUseActiveLocksAndCurrentFailureEvidence() throws {
        let report = try JSONDecoder().decode(ContractLocksWire.self, from: Data(#"""
        {"locks":[
          {"contract_task_id":7,"attempt":1,"commit_oid":"old","locked_paths":["old"],"red_verified":false,"active":false},
          {"contract_task_id":7,"attempt":2,"commit_oid":"spec","locked_paths":["tests/**"],"red_verified":true,"red_exit_code":23,"active":true}],
         "violations":[{"task_id":7,"attempt":1,"commit_oid":"bad","contract_task_id":2,"contract_attempt":3,"paths":["tests/file"]}]}
        """#.utf8))
        let done = ContractPresentation(task: task("codex", "completed"), attempt: nil, report: report)
        #expect(done.lock?.lockedPaths == ["tests/**"] && done.lock?.redVerified == true && done.lock?.redExitCode == 23)
        #expect(done.violations.isEmpty && !done.hasPathViolation)
        let failed = ContractPresentation(task: task("codex", "failed"), attempt: try attempt(1, "failed"), report: report)
        #expect(failed.lock == nil && failed.hasPathViolation && failed.violations.first?.contractTaskID == 2)
        #expect(failed.violations.first?.paths == ["tests/file"])
        let otherFailure = ContractPresentation(task: task("codex", "failed"), attempt: try attempt(2, "failed"), report: report)
        #expect(!otherFailure.hasPathViolation)
        #expect(ContractPresentation(task: task("agy", "failed", result: "contract_path_violation: [\"test\"]"),
                                     attempt: nil, report: nil).hasPathViolation)
        #expect(ContractPresentation(task: task("agy", "failed", result: "contract_red_check_unexpectedly_passed: exit 0"),
                                     attempt: nil, report: nil).redUnexpectedlyPassed)
    }

    @Test func editorKeepsCodingGatesAcrossDuplicationAndClearsIneligibleRoles() {
        let spec = PipelineNodeWire(id: "spec", agent: "codex", instruction: "spec", contractLockPaths: ["test files/**"],
                                    lockCreatedPaths: true, verifyRedCheck: ["sh", "a file", ""])
        var editor = PipelineEditorModel(pipeline: .init(nodes: [spec]))
        let copy = editor.duplicateNode(at: 0)
        #expect(editor.toPipelineWire().nodes[copy].verifyRedCheck == ["sh", "a file", ""])
        editor.setAgent(at: copy, to: "claude")
        #expect(editor.nodes[copy].contractLockPaths == ["test files/**"])
        editor.setRole(at: copy, to: "review")
        #expect(editor.nodes[copy].lockCreatedPaths == nil && editor.nodes[copy].verifyRedCheck == nil)
        editor.setAgent(at: 0, to: "integrator")
        #expect(editor.nodes[0].contractLockPaths == nil)
        editor.setConflictPolicy(at: 0, to: .init(agent: "agy-cli", maxAttempts: 3))
        editor.setAgent(at: 0, to: "agy")
        #expect(editor.nodes[0].onConflict == nil)
        editor.setAGYCoding(at: 0, enabled: true)
        editor.nodes[0].lockCreatedPaths = true
        editor.setAGYCoding(at: 0, enabled: false)
        #expect(editor.nodes[0].lockCreatedPaths == nil)
        #expect(ContractGateEditor.parsePaths(" tests/**,path with spaces\n\n  more/* , ") == ["tests/**", "path with spaces", "more/*"])
        #expect(ContractGateEditor.parsePaths("  ,\n") == nil)
        let literalPaths = ["tests/a,b", "  tests/a file", "tests/one'word"]
        #expect(ContractGateEditor.parsePaths(ContractGateEditor.displayPaths(literalPaths)) == literalPaths)
    }

    @Test func disablingInheritedAutoResolutionPreservesOtherIntegrators() {
        var pipeline = PipelineWire(nodes: [
            .init(id: "gate1", agent: "integrator", instruction: "test"),
            .init(id: "gate2", agent: "integrator", instruction: "test again"),
            .init(id: "override", agent: "integrator", instruction: "test", onConflict: .init(agent: "agy-cli"))
        ])
        let inherited = OnConflictWire(agent: "claude", maxAttempts: 2, model: "custom", reasoningEffort: "high")
        pipeline.onConflict = inherited
        var editor = PipelineEditorModel(pipeline: pipeline)
        #expect(editor.toPipelineWire() == pipeline && editor.conflictPolicy(at: 0) == inherited)
        editor.setConflictPolicy(at: 0, to: nil)
        let draft = editor.toPipelineWire()
        #expect(draft.onConflict == nil && draft.nodes[0].onConflict == nil)
        #expect(draft.nodes[1].onConflict == inherited && draft.nodes[2].onConflict == .init(agent: "agy-cli"))
    }
}
