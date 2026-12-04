import Foundation
import Testing
@testable import QiaoKit

@Suite("Phase 1 desktop backend contracts")
struct Phase1DesktopWireTests {
    private func decode<T: Decodable>(_ type: T.Type, _ json: String) throws -> T {
        try JSONDecoder().decode(type, from: Data(json.utf8))
    }

    @Test func optionalObservationFieldsWorkWithBothHelperVersions() throws {
        let old = try decode(AttemptWire.self, #"{"number":1,"status":"completed"}"#)
        let complete = try decode(AttemptWire.self, #"{"number":2,"status":"completed","started_at_ms":100,"ended_at_ms":2245}"#)
        let running = try decode(AttemptWire.self, #"{"number":3,"status":"claimed","started_at_ms":3000}"#)
        let reversed = try decode(AttemptWire.self, #"{"number":4,"status":"failed","started_at_ms":3000,"ended_at_ms":2000}"#)
        #expect(old.duration == nil && running.duration == nil && reversed.duration == nil)
        #expect(complete.duration == .milliseconds(2145))
        #expect(running.startedAtMs == 3000)

        let page = try decode(ActivityPageWire.self, #"""
        {"events":[{"seq":1,"kind":"turn_started","timestamp":"t"},
                   {"seq":2,"kind":"tool_completed","timestamp":"t","tool_name":"read","detail":"src/main.rs"}],
         "next_cursor":2,"truncated":false}
        """#)
        #expect(page.events[0].toolName == nil && page.events[0].detail == nil)
        #expect(page.events[1].toolName == "read" && page.events[1].detail == "src/main.rs")
    }

    @Test func projectOverviewReadsOptionalMetadata() throws {
        let overview = try decode(ProjectRunsOverviewWire.self, #"""
        {"library":"/lib","project":"/repo","runs":[
         {"database":"a","base":"aaa","status":"completed","task_counts":{"completed":3},
          "approved":true,"created_at":"2026-11-01","latest_activity":"2026-11-03","request_summary":"Fix login"},
         {"database":"b","base":"bbb","status":"pending","task_counts":{"queued":1}}],
         "skipped":0,"other_projects":0,"unbound":0,"truncated":false}
        """#)
        let fresh = overview.runs[0], old = overview.runs[1]
        #expect(fresh.approved == true && fresh.requestSummary == "Fix login")
        #expect(fresh.latestActivity == "2026-11-03" && fresh.createdAt == "2026-11-01")
        #expect(old.approved == nil && old.requestSummary == nil && old.latestActivity == nil)
    }

    @Test func statusTracksDependenciesRolesAndDistinctRuns() throws {
        var run = RunRecord(title: "A", databasePath: "/library/a", workDirPath: "/work", projectPath: nil, checkCommand: [])
        let snapshot = try decode(SnapshotWire.self, #"""
        {"cursor":1,"status":"running","tasks":[
         {"id":1,"agent":"agy","instruction":"Plan","status":"queued"},
         {"id":2,"agent":"reviewer","instruction":"Review","status":"queued"},
         {"id":3,"agent":"codex","instruction":"Code","status":"completed"},
         {"id":4,"agent":"claude","instruction":"Select a model","status":"queued"}],"edges":[{"from":1,"to":2}]}
        """#)
        let policy = try decode(ModelPolicyWire.self, #"{"require_choice":true,"awaiting":[{"task_id":4,"agent":"claude","attempt":1}]}"#)
        let driver = try decode(DriverStatusWire.self, #"{"state":"interrupted","log":""}"#)
        let agy = try decode(MCPSessionWire.self, #"{"session_id":"1","agent":"agy","client_name":"test","source":"mcp-stdio","connected_at_ms":0,"last_seen_ms":1}"#)
        #expect(snapshot.readyExternalTasks.map(\.id) == [1])
        run.updateStatus(snapshot: snapshot, driver: driver, models: policy, sessions: [])
        #expect(run.attentionReasons == [.interrupted, .awaitingModel, .waitingMCP])
        #expect(run.sidebarStatus.completed == 1 && run.sidebarStatus.total == 4)
        let restored = try JSONDecoder().decode(RunRecord.self, from: JSONEncoder().encode(run))
        #expect(restored == run)
        var archived = run
        archived.id = UUID()
        archived.isArchived = true
        #expect(RunAttentionTracker.pendingAttentionBadgeCount(for: [run, archived]) == 1)

        run.updateStatus(snapshot: snapshot, driver: nil, models: nil, sessions: [agy])
        #expect(run.attentionReasons == [.interrupted, .awaitingModel])
        let nativeAGYPlan = try decode(SnapshotWire.self, #"""
        {"cursor":2,"status":"pending","tasks":[
         {"id":1,"agent":"agy-cli","role":"plan","instruction":"Plan","status":"queued"}],"edges":[]}
        """#)
        #expect(nativeAGYPlan.readyExternalTasks.isEmpty)
        run.updateStatus(snapshot: nativeAGYPlan, driver: nil, models: nil, sessions: [])
        #expect(run.sidebarStatus.awaitingModel == true)
        #expect(run.sidebarStatus.waitingMCP == false)
        run.lastKnownStatus = "cancelled"
        #expect(run.attentionReasons.isEmpty)
    }

    @Test func approvalPayloadPinsEvidenceAndOnlySendsApplicableOptions() throws {
        func payload(_ delivery: ApprovalDelivery) throws -> [String: Any] {
            let wire = ApproveOpPayload(project: "/repo", task: 3, expect: "tested", reviewRevision: 2, delivery: delivery)
            return try #require(try JSONSerialization.jsonObject(with: JSONEncoder().encode(wire)) as? [String: Any])
        }
        let ff = try payload(.init(mode: .ffOnly, targetBranch: "unused", message: "unused"))
        #expect(ff["mode"] == nil && ff["target_branch"] == nil && ff["message"] == nil)
        #expect(ff["expect"] as? String == "tested" && ff["review_revision"] as? Int == 2)
        let branch = try payload(.init(mode: .branch, targetBranch: " feature/login ", message: "unused"))
        #expect(branch["mode"] as? String == "branch" && branch["target_branch"] as? String == "feature/login")
        #expect(branch["message"] == nil)
        let squash = try payload(.init(mode: .squash, targetBranch: "   ", message: " Fix login\n"))
        #expect(squash["target_branch"] == nil && squash["message"] as? String == "Fix login")
        #expect(squash["mode"] as? String == "squash")
        let export = try payload(.init(mode: .export, targetBranch: "unused", message: "unused", targetDir: "/folder with spaces"))
        #expect(export["mode"] as? String == "export" && export["target_dir"] as? String == "/folder with spaces")
        #expect(export["target_branch"] == nil && export["message"] == nil)
        let apply = try payload(.init(mode: .apply, targetDir: "unused"))
        #expect(apply["mode"] as? String == "apply" && apply["target_dir"] == nil)
        let folder = try decode(ApprovalWire.self, #"{"task_id":3,"commit":"tested","mode":"apply","target_dir":"/folder","rollback_dir":"/backup"}"#)
        #expect(folder.targetDir == "/folder" && folder.rollbackDir == "/backup")
        let receipt = try decode(ApprovalWire.self, #"{"task_id":3,"commit":"tested","mode":"squash","target_branch":"main","delivered_commit":"shipped"}"#)
        #expect(receipt.commit == "tested" && receipt.deliveredCommit == "shipped" && receipt.targetBranch == "main")
    }

    @Test func workspaceAndCheckModesRoundTripWithLegacyDefaults() throws {
        let legacy = try decode(ProjectWire.self, #"{"root":"/repo","base":"a","branch":null}"#)
        #expect(legacy.workspaceKind == .git)
        let folder = try decode(ProjectWire.self, #"{"root":"/folder","base":"b","workspace_kind":"folder"}"#)
        #expect(folder.workspaceKind == .folder)
        #expect(try JSONDecoder().decode(ProjectWire.self, from: JSONEncoder().encode(folder)) == folder)
        let prior = try decode(RunConfigWire.self, #"{"work_dir":"/work","check":["make","test"]}"#)
        #expect(prior.effectiveCheckMode == .custom)
        let config = try decode(RunConfigWire.self, #"{"work_dir":"/work","check_mode":"ai_review_only","check":[]}"#)
        #expect(config.effectiveCheckMode == .aiReviewOnly)
        let explicitAuto = RunRecord(title: "CLI Auto with override", databasePath: "/db", workDirPath: "/work",
                                     projectPath: "/folder", checkCommand: ["make", "test"], checkMode: .auto)
        #expect(explicitAuto.checkCommand == ["make", "test"])
        #expect(explicitAuto.checkMode.editorSelection(check: explicitAuto.checkCommand) == .custom)
        let run = RunRecord(title: "Deferred", databasePath: "/db", workDirPath: "/work",
                            projectPath: "/folder", checkCommand: [], checkMode: .aiReviewOnly)
        #expect(try JSONDecoder().decode(RunRecord.self, from: JSONEncoder().encode(run)) == run)
    }

    @Test @MainActor func developerPreferenceDefaultsToStandardAndPersists() throws {
        let name = "qiao.dev-mode-" + UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: name))
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer {
            defaults.removePersistentDomain(forName: name)
            try? FileManager.default.removeItem(at: root)
        }
        let store = WorkbenchStore(customStorageRoot: root, preferences: defaults)
        #expect(store.developerMode == false)
        store.developerMode = true
        #expect(defaults.bool(forKey: "io.qiao.developerMode"))
        #expect(WorkbenchStore(customStorageRoot: root, preferences: defaults).developerMode)
        store.developerMode = false
        #expect(!defaults.bool(forKey: "io.qiao.developerMode"))
    }

    @Test @MainActor func launchPreferenceRestoresLastViewedNonArchivedRun() {
        let store = WorkbenchStore(preview: true)
        let newest = RunRecord(title: "New", databasePath: "/b", workDirPath: "/work", projectPath: nil, checkCommand: [])
        var viewed = RunRecord(title: "Viewed", databasePath: "/a", workDirPath: "/work", projectPath: nil, checkCommand: [])
        viewed.lastViewedAt = Date(timeIntervalSince1970: 100)
        var archived = viewed
        archived.id = UUID()
        archived.isArchived = true
        archived.lastViewedAt = Date(timeIntervalSince1970: 200)
        store.runs = [newest, archived, viewed]
        store.restoreLaunchDestination("home")
        #expect(store.selectedRunID == nil)
        store.restoreLaunchDestination("lastRun")
        #expect(store.selectedRunID == viewed.id)
        store.selectedRunID = newest.id
        store.restoreLaunchDestination("lastRun")
        #expect(store.selectedRunID == newest.id)
    }

    @Test func externalScanCacheExpiresOnSourceChangeOrAfterOneMinute() throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try fm.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: root) }
        let roots = ExternalAgentDiscovery.SearchRoots(codexDirectory: root, claudeDirectory: root, antigravityDirectory: root)
        let start = ContinuousClock.now
        func stamp(after seconds: Int) -> ExternalAgentDiscovery.ScanStamp {
            .init(roots: roots, modificationDates: roots.modificationDates(), time: start.advanced(by: .seconds(seconds)))
        }
        let first = stamp(after: 0)
        #expect(first.isFresh(comparedTo: stamp(after: 59)))
        #expect(!first.isFresh(comparedTo: stamp(after: 60)))
        try Data("{}".utf8).write(to: root.appendingPathComponent("session_index.jsonl"))
        #expect(!first.isFresh(comparedTo: stamp(after: 1)))
    }

    @Test @MainActor func copiedConfigurationConnectsARealLibraryHostAndUpdatesAttention() async throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let store = WorkbenchStore(customStorageRoot: root, persistsIndex: false)
        defer { try? fm.removeItem(at: root) }
        let bin = try #require(store.resolvedExecutableURL)
        let paths = try store.allocateManagedRunPaths()
        let run = RunRecord(title: "Guide fixture", databasePath: paths.dbPath, workDirPath: paths.workDirPath, projectPath: nil, checkCommand: [])
        let client = QiaoIPCClient(executableURL: bin, databaseURL: URL(fileURLWithPath: paths.dbPath))
        let task = try await client.enqueue(agent: "agy", instruction: "Plan")
        store.runs = [run]
        store.selectedRunID = run.id
        await store.manualRefresh()
        #expect(store.selectedRun?.sidebarStatus.waitingMCP == true)

        struct Server: Decodable { let command: String; let args: [String] }
        struct Config: Decodable { let mcpServers: [String: Server] }
        let json = try #require(store.onboardingMCPConfig(for: run, task: task))
        let server = try #require(try decode(Config.self, json).mcpServers["qiao"])
        let host = Process(), input = Pipe()
        host.executableURL = URL(fileURLWithPath: server.command)
        host.arguments = server.args
        host.standardInput = input
        host.standardOutput = FileHandle.nullDevice
        try host.run()
        defer { if host.isRunning { host.terminate() } }
        let handshake = #"""
        {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","clientInfo":{"name":"desktop-test","version":"1"},"capabilities":{}}}
        {"jsonrpc":"2.0","method":"notifications/initialized"}
        """#
        try input.fileHandleForWriting.write(contentsOf: Data((handshake + "\n").utf8))
        let deadline = ContinuousClock.now + .seconds(5)
        while try await client.sessions().isEmpty && host.isRunning && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(25))
        }
        await store.manualRefresh()
        #expect(store.sessions.contains { $0.agent == "agy" && $0.clientName == "desktop-test" })
        #expect(store.selectedRun?.needsAttention == false)
        await store.refreshEnvironmentDiagnostics()
        #expect(store.backendVersion?.hasPrefix("qiao ") == true)
        #expect(store.discoveredTools.map(\.id).contains("agy-cli"))
        #expect(store.environmentInventory?.agents.contains { $0.id == "agy-cli" && $0.adapter == "native" } == true)
        #expect(store.environmentInventory?.agents.first { $0.id == "agy" }?.sessions.first?.clientName == "desktop-test")
        try input.fileHandleForWriting.close()
        host.waitUntilExit()
        #expect(host.terminationStatus == 0)
        await store.manualRefresh()
        #expect(store.sessions.isEmpty && store.selectedRun?.needsAttention == true)
        await store.detach()
        await client.close()
    }
}
