import Foundation
import Observation
import Testing
@testable import QiaoKit
@testable import QiaoUI

@Test @MainActor func sidebarShowsProjectsAndStandaloneInboxesAwaitingImport() throws {
    let store = WorkbenchStore(preview: true)
    let project = "/repos/FirstCLIProject"
    let item = DiscoveredProjectRun(canonicalDatabasePath: "/managed/first/run.sqlite", projectPath: project,
                                    base: "abc", branch: nil, status: "pending", taskCounts: [:])
    let inbox = DiscoveredProjectRun(canonicalDatabasePath: "/managed/inbox.sqlite", projectPath: nil,
                                     base: nil, branch: nil, status: "running", taskCounts: [:])
    store.discoveredProjectRuns = [project: [item], "__standalone__": [inbox]]
    let sidebar = SidebarView(store: store, ui: UIState())
    #expect(store.runs.isEmpty)
    let group = try #require(sidebar.projectGroups.first { $0.key == project })
    #expect(group.name == "FirstCLIProject" && group.runs.isEmpty)
    #expect(store.discoveredProjectRuns[group.key] == [item])
    #expect(sidebar.projectGroups.first { $0.isStandalone }?.name == "独立收件箱")
}

@Suite
struct ComposerInboxRoleTests {
    @Test @MainActor func allowsOnlyRoutableMCPRoles() throws {
        let json = #"{"agents":[{"id":"preview","adapter":"discovery_only","tasks":[],"sessions":[]}]}"#
        let inventory = try JSONDecoder().decode(InventoryWire.self, from: Data(json.utf8))
        for role in ["agy", "Reviewer_2", "-review.1"] {
            #expect(ComposerSheet.canAssignInboxTask(to: role, inventory: inventory))
        }
        for role in ["codex", "claude", "agy-cli", "integrator", "aider", "preview", "", "bad role", "评审", String(repeating: "a", count: 129)] {
            #expect(!ComposerSheet.canAssignInboxTask(to: role, inventory: inventory))
        }
    }
}

@Suite("SplitPane @Observable & Metadata Sync Tests")
struct SplitPaneObservationTests {

    @Test("Mutating SplitPane.side triggers Swift Observation tracking (D1)")
    @MainActor
    func splitPaneSideIsObservable() {
        let store = WorkbenchStore(preview: true)
        let run = RunRecord(
            title: "Split Target",
            databasePath: "/tmp/split/tasks.db",
            workDirPath: "/tmp/split/work",
            projectPath: "/tmp/repo",
            checkCommand: []
        )
        let pane = SplitPane(run: run, side: .trailing, sourceStore: store)

        final class Flag: @unchecked Sendable {
            var didChange = false
        }
        let flag = Flag()

        withObservationTracking {
            _ = pane.side
        } onChange: {
            flag.didChange = true
        }

        #expect(flag.didChange == false)
        pane.side = .leading
        #expect(flag.didChange == true)
    }

    @Test("Bidirectional metadata sync keeps primaryStore and splitPane.store aligned (D3)")
    @MainActor
    func bidirectionalSplitMetadataSync() async throws {
        let fm = FileManager.default
        let tempDir = fm.temporaryDirectory.appendingPathComponent("qiao-ui-sync-\(UUID().uuidString)", isDirectory: true)
        try fm.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: tempDir) }

        let primaryStore = WorkbenchStore(customStorageRoot: tempDir, persistsIndex: false)
        let runA = RunRecord(
            title: "Primary Run",
            databasePath: "/tmp/a/tasks.db",
            workDirPath: "/tmp/a/work",
            projectPath: "/tmp/repo",
            checkCommand: []
        )
        let runB = RunRecord(
            title: "Split Run",
            databasePath: "/tmp/b/tasks.db",
            workDirPath: "/tmp/b/work",
            projectPath: "/tmp/repo",
            checkCommand: []
        )
        primaryStore.runs = [runA, runB]
        primaryStore.selectedRunID = runA.id

        let ui = UIState()
        ui.openSplit(run: runB, side: .trailing, in: primaryStore)
        let split = try #require(ui.splitPane)
        #expect(primaryStore.activeSecondaryRunID == runB.id)

        // Mutating in secondary split store forwards status/approval to primaryStore
        split.store.onMetadataSync?(runB.id, "completed", true, "/tmp/repo")

        let syncedInPrimary = try #require(primaryStore.runs.first { $0.id == runB.id })
        #expect(syncedInPrimary.lastKnownStatus == "completed")
        #expect(syncedInPrimary.isApproved == true)

        // Mutating in primaryStore syncs title/pin into split.store via syncSplitMetadata
        primaryStore.renameRun(runB.id, title: "Renamed Split Run")
        ui.syncSplitMetadata(from: primaryStore.runs)
        #expect(split.store.runs.first?.title == "Renamed Split Run")

        ui.closeSplit(in: primaryStore)
        #expect(ui.splitPane == nil)
        #expect(primaryStore.activeSecondaryRunID == nil)
    }
}

@Suite("PipelineEditorModel Stable-UID Editing Tests")
struct PipelineEditorModelTests {

    @Test("Imported service settings survive editing, submission and reopening the submitted template")
    @MainActor
    func advancedTemplateRoundTrip() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let source = #"""
        {
          "export_policy_toml":"version=1\ndeny_globs=[\"*.private\"]\nredact_patterns=[\"private_key_pem\"]\n",
          "services":{"chatgpt-web":{"default_mode":"thinking","lease_ttl_secs":180}},
          "attachments":[{"service":"dot","modes":["follow_up"],"events":["42"],
            "visible_scope":{"scope":"node_slugs","targets":["plan"]}}],
          "nodes":[
            {"id":"plan","agent":"chatgpt-web","role":"plan","model":"standard","instruction":"Plan",
             "allow_takeover":true,"dispatch":{"agents":["agy"],"max_tasks":3,"worker_allow_takeover":true}},
            {"id":"report","agent":"agy","instruction":"Report","needs":["plan"]}
          ]
        }
        """#
        let file = root.appendingPathComponent("advanced.json")
        try Data(source.utf8).write(to: file)
        var editor = PipelineEditorModel(pipeline: try PipelineTemplateStore.importPipeline(from: file))
        editor.nodes[1].instruction = "Edited report"
        let edited = editor.toPipelineWire()
        let encoded = try PipelineTemplateStore.encodePurePipeline(edited)
        let json = try #require(try JSONSerialization.jsonObject(with: encoded) as? NSDictionary)
        let sourceJSON = try #require(try JSONSerialization.jsonObject(with: Data(source.utf8)) as? NSDictionary)
        for key in ["export_policy_toml", "services", "attachments"] {
            #expect((json[key] as? NSObject)?.isEqual(sourceJSON[key]) == true)
        }
        #expect(edited.nodes[0].allowTakeover == true && edited.nodes[0].model == "standard")
        #expect(edited.nodes[0].dispatch?.workerAllowTakeover == true)

        let bin = try #require(BackendLocator.resolve())
        let db = root.appendingPathComponent("run.sqlite")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: db)
        defer { Task { await client.close() } }
        #expect(try await client.validate(pipeline: edited))
        _ = try await client.submit(pipeline: edited, request: "fixture", projectPath: nil)
        let store = WorkbenchStore(customStorageRoot: root, persistsIndex: false)
        let run = RunRecord(title: "Fixture", databasePath: db.path, workDirPath: root.path,
                            projectPath: nil, checkCommand: [])
        let restored = try await store.extractPipelineDraft(for: run)
        #expect(restored.nodes == edited.nodes)
        let reopened = try #require(try JSONSerialization.jsonObject(
            with: PipelineTemplateStore.encodePurePipeline(restored)) as? [String: Any])
        #expect(reopened["export_policy_toml"] as? String == json["export_policy_toml"] as? String)
        let services = try #require(reopened["services"] as? [String: [String: Any]])
        #expect(services["chatgpt-web"]?["default_mode"] as? String == "thinking")
        let attachments = try #require(reopened["attachments"] as? [[String: Any]])
        #expect(attachments.first?["visible_scope"] as? NSDictionary == ["scope": "node_slugs", "targets": ["plan"]] as NSDictionary)
        #expect(try await client.validate(pipeline: restored))

        editor.nodes[0].id = "renamed"
        let renamed = try #require(try JSONSerialization.jsonObject(
            with: PipelineTemplateStore.encodePurePipeline(editor.toPipelineWire())) as? [String: Any])
        let scope = (renamed["attachments"] as? [[String: Any]])?.first?["visible_scope"] as? [String: Any]
        #expect(scope?["targets"] as? [String] == ["renamed"])
    }

    @Test("Import rejects broken dependencies before the canvas can remove them")
    func importRejectsBrokenTopology() throws {
        let file = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: file) }
        let inputs = [
            #"{"nodes":[]}"#,
            #"{"nodes":[{"id":"step","agent":"agy","instruction":"run","needs":["missing"]}]}"#,
            #"{"nodes":[{"id":"a","agent":"codex","instruction":"code"},{"id":"b","agent":"agy","instruction":"summary","needs":["a"]},{"id":"c","agent":"integrator","instruction":"merge","needs":["a","b"]}]}"#
        ]
        for input in inputs {
            try Data(input.utf8).write(to: file)
            #expect(throws: QiaoAPIError.self) { try PipelineTemplateStore.importPipeline(from: file) }
        }
    }

    @Test("An AGY frontend or backend can be explicitly coded without altering other nodes")
    func switchAGYAssignment() throws {
        var model = PipelineEditorModel(pipeline: PipelinePresets.teamPipeline)
        let frontend = try #require(model.nodes.firstIndex { $0.id == "frontend" })
        model.setAgent(at: frontend, to: "agy")
        #expect(model.toPipelineWire().nodes[frontend].role == nil)
        model.setAGYCoding(at: frontend, enabled: true)
        let saved = model.toPipelineWire()
        #expect(saved.nodes[frontend].agent == "agy" && saved.nodes[frontend].role == "code")
        #expect(saved.nodes.first { $0.id == "backend" }?.agent == "codex")

        var reopened = PipelineEditorModel(pipeline: saved)
        let copy = reopened.duplicateNode(at: frontend)
        #expect(reopened.toPipelineWire().nodes[copy].role == "code")
        reopened.setAgent(at: frontend, to: "claude")
        #expect(reopened.toPipelineWire().nodes[frontend].role == nil)

        var dispatch = PipelineEditorModel(pipeline: PipelinePresets.dynamicDispatchPipeline())
        #expect(dispatch.nodes[0].agent == "agy-cli" && dispatch.nodes[0].role == "plan")
        for native in ["codex", "claude"] {
            dispatch.setAgent(at: 0, to: native)
            #expect(dispatch.nodes[0].role == "plan" && dispatch.nodes[0].dispatch != nil)
        }
        dispatch.setAgent(at: 0, to: "agy")
        #expect(dispatch.nodes[0].dispatch != nil)
        dispatch.setAGYCoding(at: 0, enabled: true)
        #expect(dispatch.toPipelineWire().nodes[0].dispatch == nil)
    }

    @Test("Clearing and renaming an upstream node ID preserves downstream needs via stable UUIDs (D7)")
    func stableUIDPreservesDownstreamDependencies() {
        var model = PipelineEditorModel(pipeline: PipelinePresets.teamPipeline)
        #expect(model.nodes.count == 5)
        #expect(model.nodes[0].id == "plan")

        // Simulate user clearing the TextField to "" mid-edit, then typing "plan_v2"
        model.nodes[0].id = ""
        let midEditWire = model.toPipelineWire()
        #expect(midEditWire.nodes[1].needs == [""])
        #expect(midEditWire.nodes[2].needs == [""])

        model.nodes[0].id = "plan_v2"
        let finalWire = model.toPipelineWire()
        let frontend = finalWire.nodes.first { $0.id == "frontend" }
        let backend = finalWire.nodes.first { $0.id == "backend" }
        #expect(frontend?.needs == ["plan_v2"])
        #expect(backend?.needs == ["plan_v2"])

        if case .success(let stages) = PipelineDraftAnalyzer.validateStructure(finalWire) {
            #expect(stages == 4)
        } else {
            Issue.record("Renamed pipeline should remain structurally valid")
        }
    }

    @Test("Duplicating, reordering, and deleting nodes maintain valid UID references (U2)")
    func duplicateReorderAndDeleteOperations() {
        var model = PipelineEditorModel(pipeline: PipelinePresets.teamPipeline)
        let dupIndex = model.duplicateNode(at: 1) // duplicate frontend -> frontend_copy
        #expect(model.nodes[dupIndex].id == "frontend_copy")
        #expect(model.nodes[dupIndex].dependencyUIDs == model.nodes[1].dependencyUIDs)

        let movedIndex = model.moveNode(from: dupIndex, offset: 1)
        #expect(movedIndex == dupIndex + 1)

        // Deleting plan removes its UID from downstream dependencyUIDs cleanly
        model.deleteNode(at: 0)
        let wire = model.toPipelineWire()
        #expect(!wire.nodes.contains { $0.id == "plan" })
        for node in wire.nodes {
            #expect(!node.needs.contains("plan"))
        }
    }
}

@Suite("UI Filters & HighlightedText Matching Tests")
struct FilterAndHighlightTests {

    @Test("HighlightedText.matchRanges finds case-insensitive and CJK substring matches cleanly (N2.3 / G4)")
    func highlightedTextMatchRanges() {
        let text = "重构 FYP 的 qiao project-runs 与 Qiao 侧边栏"
        let qiaoMatches = HighlightedText.matchRanges(in: text, query: "qiao")
        #expect(qiaoMatches.count == 2)
        #expect(String(text[qiaoMatches[0]]) == "qiao")
        #expect(String(text[qiaoMatches[1]]) == "Qiao")

        let cjkMatches = HighlightedText.matchRanges(in: text, query: "侧边栏")
        #expect(cjkMatches.count == 1)
        #expect(String(text[cjkMatches[0]]) == "侧边栏")

        #expect(HighlightedText.matchRanges(in: text, query: "   ").isEmpty)
        #expect(HighlightedText.matchRanges(in: text, query: "不存在").isEmpty)
    }

    @Test("SidebarRunFilter, ActivityEventFilter, and DiffParser multi-file parsing behave deterministically (G4)")
    func filterPredicates() async {
        let running = RunRecord(title: "R", databasePath: "/d1", workDirPath: "/w1", projectPath: nil, checkCommand: [], lastKnownStatus: "running")
        let pendingMerge = RunRecord(title: "M", databasePath: "/d2", workDirPath: "/w2", projectPath: nil, checkCommand: [], lastKnownStatus: "completed", isApproved: false)
        let approved = RunRecord(title: "A", databasePath: "/d3", workDirPath: "/w3", projectPath: nil, checkCommand: [], lastKnownStatus: "completed", isApproved: true)
        let failed = RunRecord(title: "F", databasePath: "/d4", workDirPath: "/w4", projectPath: nil, checkCommand: [], lastKnownStatus: "failed")
        let unread = RunRecord(title: "U", databasePath: "/d5", workDirPath: "/w5", projectPath: nil, checkCommand: [], lastKnownStatus: "completed", isApproved: true, isUnread: true)

        #expect(SidebarRunFilter.running.matches(running) == true)
        #expect(SidebarRunFilter.running.matches(pendingMerge) == false)
        #expect(SidebarRunFilter.needsAttention.matches(pendingMerge) == true)
        #expect(SidebarRunFilter.needsAttention.matches(failed) == true)
        #expect(SidebarRunFilter.needsAttention.matches(approved) == false)
        #expect(SidebarRunFilter.unread.matches(unread) == true)
        #expect(SidebarRunFilter.unread.matches(approved) == false)

        let statusEvent = RunEventWire(seq: 1, taskID: 2, kind: "task_status", status: "failed", timestamp: "2026-11-22T10:00:00Z")
        let modelEvent = RunEventWire(seq: 2, taskID: 2, kind: "model_selected", status: "gpt-5.4", timestamp: "2026-11-22T10:01:00Z")

        #expect(ActivityEventFilter.transitions.matches(statusEvent) == true)
        #expect(ActivityEventFilter.issues.matches(statusEvent) == true)
        #expect(ActivityEventFilter.modelsAndMerge.matches(statusEvent) == false)
        #expect(ActivityEventFilter.modelsAndMerge.matches(modelEvent) == true)

        let multiDiff = """
        diff --git a/src/a.rs b/src/a.rs
        --- a/src/a.rs
        +++ b/src/a.rs
        @@ -1 +1 @@
        -old
        +new
        diff --git a/src/b.rs b/src/b.rs
        new file mode 100644
        --- /dev/null
        +++ b/src/b.rs
        @@ -0,0 +1 @@
        +added
        """
        let parsedFiles = await DiffParser.shared.parse(multiDiff).files
        #expect(parsedFiles.count == 2)
        #expect(parsedFiles[0].path == "src/a.rs")
        #expect(parsedFiles[1].isNew == true)
    }
}
