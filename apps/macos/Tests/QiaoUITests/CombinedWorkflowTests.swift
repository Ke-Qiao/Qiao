import Foundation
import Testing
@testable import QiaoKit
@testable import QiaoUI

@MainActor
struct CombinedWorkflowTests {
    @Test func repositoryRecipeSurvivesInlineEditingAndBackendValidation() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let directory = root.appendingPathComponent(".qiao/recipes")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let source = #"""
        {"id":"contract-review","source":"repo","name":"Contract review","description":"Verify a change","tags":[],
         "recommended_check":["make","visual checks"],"pipeline":{
           "worker_pool":"auto","auto_heal":{"max_revisions":2,"on_review_reject":true},
           "disable_playbook":true,
           "context_capsule":{"source_agent":"codex","source_session_id":"fixture","source_title":"Handoff",
                              "distilled_summary":"Keep the original contract"},
           "nodes":[{"id":"code","agent":"codex","instruction":"Implement","allow_takeover":true,
                     "contract_lock_paths":["tests/**"],"lock_created_paths":true,"verify_red_check":["make","red"],
                     "runs_on":{"os":"linux","labels":["ci"]},"redispatch_policy":"require_verified_stop"},
                    {"id":"gate","agent":"integrator","instruction":"Verify","needs":["code"],
                     "on_conflict":{"agent":"claude","max_attempts":2},
                     "checks":[{"name":"Visual checks","command":["make","visual checks"]}]}]}}
        """#
        try Data(source.utf8).write(to: directory.appendingPathComponent("contract-review.json"))
        let client = QiaoIPCClient(executableURL: try #require(BackendLocator.resolve(customPath: "")),
                                   databaseURL: root.appendingPathComponent("probe.sqlite"))
        defer { Task { await client.close() } }
        let recipes = try await client.recipes(project: root.path)
        let recipe = try #require(recipes?.first { $0.id == "contract-review" })
        let ui = UIState()
        ui.openRecipe(recipe, project: root.path)
        #expect(ui.prefilledCheck == ["make", "visual checks"])
        var editor = PipelineEditorModel(pipeline: try #require(ui.prefilledPipeline))
        editor.nodes[0].id = "implementation"
        editor.tokenLimitText = "500"
        let draft = editor.toPipelineWire()
        var expected = recipe.pipeline
        expected.nodes[0].id = "implementation"
        expected.nodes[1].needs = ["implementation"]
        expected.autoHeal?.maxTokens = 500
        #expect(draft == expected)
        #expect(draft.contextCapsule?.sourceSessionID == "fixture" && draft.disablePlaybook == true)
        #expect(draft.nodes[0].allowTakeover == true && draft.nodes[0].verifyRedCheck == ["make", "red"])
        #expect(draft.nodes[0].runsOn?.os == .linux && draft.workerPool == .auto)
        #expect(draft.nodes[1].onConflict?.agent == "claude" && draft.integratorsHaveChecks)
        let encoded = try PipelineTemplateStore.encodePurePipeline(draft)
        #expect(try JSONDecoder().decode(PipelineWire.self, from: encoded) == draft)
        #expect(try await client.validate(pipeline: draft))
    }

    @Test func rejectedReviewInvalidatesDeliveryAndMenuBarApproval() throws {
        let store = WorkbenchStore(preview: true)
        var run = RunRecord(title: "Review", databasePath: "/fixture", workDirPath: "/work",
                            projectPath: nil, checkCommand: [])
        store.selectedRunID = run.id
        var snapshot = try JSONDecoder().decode(SnapshotWire.self, from: Data(#"""
        {"tasks":[{"id":3,"agent":"integrator","instruction":"Verify","status":"completed"}],"edges":[],
         "status":"completed","cursor":5,"active_review_task_id":3,"active_review_revision":2,"review_gate_passed":true}
        """#.utf8))
        store.snapshot = snapshot
        var review = ReviewWire(taskID: 3, attempt: 1, commit: "tested", reviewRevision: 2, diff: "",
                                diffTruncated: false, checkLog: nil, logTruncated: false)
        store.taskReviews[3] = review
        let candidate = try #require(ReviewCandidate(store: store, review: review))
        run.updateStatus(snapshot: snapshot, driver: nil, models: nil, sessions: nil)
        #expect(MenuBarRunSummary(runs: [run]).attention.map(\.item.taskID) == [3])

        review.reviewGatePassed = false
        store.taskReviews[3] = review
        #expect(!candidate.isCurrent(in: store))
        snapshot.reviewGatePassed = false
        store.snapshot = snapshot
        run.updateStatus(snapshot: snapshot, driver: nil, models: nil, sessions: nil)
        #expect(run.sidebarStatus.awaitingApproval == false && MenuBarRunSummary(runs: [run]).attention.isEmpty)
    }
}
