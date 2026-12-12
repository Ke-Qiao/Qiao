import Foundation
import Testing
@testable import QiaoKit

@Suite("Wave 6 Hub and recipe contracts")
struct Wave6HubRecipesTests {
    private func directory() throws -> URL {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true,
                                                attributes: [.posixPermissions: 0o700])
        return root
    }

    @Test func placementRoundTripAndUnannotatedLegacyKeys() throws {
        let source = #"{"worker_pool":"auto","nodes":[{"id":"check","agent":"codex","instruction":"review","runs_on":{"os":"linux","arch":"x86_64","labels":["gpu=cuda","docker","docker"],"node":"ci-1"},"redispatch_policy":"require_verified_stop"}]}"#
        let pipeline = try JSONDecoder().decode(PipelineWire.self, from: Data(source.utf8))
        let placement = PlacementWire(os: .linux, arch: .x86_64, labels: ["docker", "gpu=cuda"], node: "ci-1")
        #expect(pipeline.workerPool == .auto && pipeline.nodes.first?.runsOn == placement)
        #expect(pipeline.nodes.first?.redispatchPolicy == .requireVerifiedStop)
        let encoded = try PipelineTemplateStore.encodePurePipeline(pipeline)
        #expect(try JSONDecoder().decode(PipelineWire.self, from: encoded) == pipeline)
        let json = try #require(JSONSerialization.jsonObject(with: encoded) as? [String: Any])
        let node = try #require((json["nodes"] as? [[String: Any]])?.first)
        let selector = try #require(node["runs_on"] as? [String: Any])
        #expect(json["worker_pool"] as? String == "auto" && node["redispatch_policy"] as? String == "require_verified_stop")
        #expect(selector["labels"] as? [String] == ["docker", "gpu=cuda"])
        #expect(try JSONEncoder().encode(PlacementWire()) == Data("{}".utf8))
        #expect(throws: DecodingError.self) {
            try JSONDecoder().decode(PlacementWire.self, from: Data(#"{"label":["docker"]}"#.utf8))
        }
        let legacy = try JSONDecoder().decode(PipelineWire.self, from: Data(#"{"nodes":[{"id":"a","agent":"agy","instruction":"go"}]}"#.utf8))
        let legacyText = String(decoding: try JSONEncoder().encode(legacy), as: UTF8.self)
        #expect(!legacyText.contains("worker_pool") && !legacyText.contains("runs_on") && !legacyText.contains("redispatch_policy"))
    }

    @Test func flattenedRegistryAndEnrollmentDecode() throws {
        let data = Data(#"""
        [{"node_id":"local","name":"Mac","os":"macos","arch":"aarch64","tools":["codex"],"labels":["xcode"],"is_local":true,
          "online":true,"last_seen_ms":200,"used":1,"max_concurrency":3,"cooldown_until_ms":0,"rtt_ms":null},
         {"node_id":"ci","name":"PC","os":"windows","arch":"x86_64","tools":[],"labels":["gpu=cuda","docker"],"is_local":false,
          "online":false,"last_seen_ms":120,"used":2,"max_concurrency":4,"cooldown_until_ms":640,"rtt_ms":7}]
        """#.utf8)
        let nodes = try JSONDecoder().decode([HubNodeWire].self, from: data)
        #expect(nodes[0].isLocal && nodes[0].arch == .aarch64 && nodes[0].rttMs == nil)
        #expect(!nodes[1].online && nodes[1].id == "ci" && nodes[1].os == .windows)
        #expect(nodes[1].used == 2 && nodes[1].maxConcurrency == 4 && nodes[1].cooldownUntilMs == 640)
        let invite = try JSONDecoder().decode(HubEnrollWire.self, from: Data(#"{"pairing_uri":"qiao-pair://v1?addr=host:7443&token=sample","expires_at_ms":1500,"addr":"host:7443","pin":"sha256:sample"}"#.utf8))
        #expect(invite.expiresAt.timeIntervalSince1970 == 1.5)
        #expect(invite.pairCommand == "qiao worker pair \"\(invite.pairingURI)\"")
        #expect(PipelinePresets.tokenizeCommand(invite.pairCommand) == ["qiao", "worker", "pair", invite.pairingURI])
    }

    @Test func editorAndRustAcceptTheSamePlacementLabelsAndNodeIDs() async throws {
        let root = try directory()
        defer { try? FileManager.default.removeItem(at: root) }
        let client = QiaoIPCClient(executableURL: try #require(BackendLocator.resolve(customPath: "")),
                                   databaseURL: root.appendingPathComponent("run.sqlite"))
        defer { Task { await client.close() } }
        let maximum = String(repeating: "a", count: 64)
        let selectors: [(PlacementWire, Bool)] = [
            (.init(labels: Set((1...32).map { "label-\($0)" }), node: maximum), true),
            (.init(labels: ["gpu=cuda", "build.tool/linux-x86_64"]), true),
            (.init(labels: Set((1...33).map { "label-\($0)" })), false),
            (.init(labels: ["GPU"]), false), (.init(labels: ["硬件"]), false),
            (.init(node: ""), false), (.init(node: maximum + "a"), false)
        ]
        for (selector, valid) in selectors {
            let draft = PipelineWire(nodes: [.init(id: "review", agent: "codex", instruction: "Review",
                                                    role: "review", runsOn: selector)])
            let local = PipelineDraftAnalyzer.validateStructure(draft)
            #expect(((try? local.get()) != nil) == valid)
            if valid { #expect(try await client.validate(pipeline: draft)) }
            else { await #expect(throws: QiaoAPIError.self) { try await client.validate(pipeline: draft) } }
        }
    }

    @Test @MainActor func oldHelperDowngradesOnlyUnknownOperationsAndCachesThem() async throws {
        let root = try directory()
        let suite = "qiao-wave6-" + UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { try? FileManager.default.removeItem(at: root); defaults.removePersistentDomain(forName: suite) }
        let helper = root.appendingPathComponent("legacy")
        try #"""
        #!/usr/bin/perl
        use JSON::PP;
        exit 0 unless $ARGV[0] eq '--db';
        my $upgraded = -e "$0.ready";
        $|=1;
        while (<STDIN>) {
            my $f=decode_json($_); my $r=$f->{request}; my $op=$r->{op};
            open(my $log,'>>',"$ARGV[1].ops") or die $!; print $log "$op\n"; close($log);
            my $error = defined($r->{state_dir})
              ? {code=>'operation_failed',message=>'registry is busy'}
              : {code=>'invalid_request',message=>"unknown variant '$op'"};
            my $reply = $upgraded && $op eq 'hub_nodes' ? {result=>{nodes=>[]}} : {error=>$error};
            print encode_json({v=>1,id=>$f->{id},%$reply}),"\n";
        }
        """#.write(to: helper, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: helper.path)
        let db = root.appendingPathComponent("probe")
        let client = QiaoIPCClient(executableURL: helper, databaseURL: db)
        defer { Task { await client.close() } }
        await #expect(throws: QiaoAPIError(code: "operation_failed", message: "registry is busy")) {
            try await client.hubNodes(stateDir: root)
        }
        #expect(try await client.hubNodes() == nil)
        #expect(try await client.hubNodes() == nil)
        #expect(try String(contentsOfFile: db.path + ".ops", encoding: .utf8) == "hub_nodes\nhub_nodes\n")
        defaults.set(helper.path, forKey: BackendLocator.userDefaultsKey)
        let store = WorkbenchStore(customStorageRoot: root, persistsIndex: false, preferences: defaults)
        await store.refreshWorkerNodes()
        #expect(!store.backendCapabilities.contains(.hubNodes) && store.backendCapabilities.contains(.hubEnroll))
        #expect(try await store.enrollWorker(host: nil, port: nil) == nil)
        #expect(try await store.recipes(project: nil) == nil)
        #expect(store.backendCapabilities.isDisjoint(with: [.hubNodes, .hubEnroll, .recipes]))
        #expect(store.workerNodesError == nil && store.bannerErrorMessage == nil)
        let configuration = store.hubConfigurationID
        try Data().write(to: URL(fileURLWithPath: helper.path + ".ready"))
        await store.reloadBackendConfiguration()
        #expect(store.resolvedExecutableURL == helper && store.hubConfigurationID != configuration)
        await store.refreshWorkerNodes()
        #expect(store.backendCapabilities.contains(.hubNodes) && store.workerNodes == [])
        await store.detach()
    }

    @Test func compiledHelperReadsBothCatalogsAndRegistryBeforeCreatingRunDatabase() async throws {
        let root = try directory()
        defer { try? FileManager.default.removeItem(at: root) }
        let bin = try #require(BackendLocator.resolve(customPath: ""))
        let db = root.appendingPathComponent("unused.sqlite")
        let hub = root.appendingPathComponent("Hub")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: db)
        defer { Task { await client.close() } }
        let builtins = try #require(try await client.recipes())
        #expect(Set(builtins.map(\.id)) == ["adversarial-heal", "bug-detective", "contract-refactor", "cross-platform-gate", "feature-duo"])
        #expect(builtins.allSatisfy { $0.source == .builtin })
        let gate = try #require(builtins.first { $0.id == "cross-platform-gate" })
        #expect(gate.pipeline.workerPool == .auto && Set(gate.pipeline.nodes.compactMap(\.runsOn?.os)) == [.macos, .linux, .windows])
        #expect(try await client.validate(pipeline: gate.pipeline))
        let folder = root.appendingPathComponent(".qiao/recipes", isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let file = folder.appendingPathComponent("local.json")
        let recipe = #"{"id":"local-check","name":"项目检查","description":"Check the API","tags":["review"],"source":"repo","pipeline":{"nodes":[{"id":"review","agent":"codex","role":"review","instruction":"Review","runs_on":{"node":"local"}}]},"recommended_check":["make","two words"]}"#
        try Data(recipe.utf8).write(to: file)
        let merged = try #require(try await client.recipes(project: root.path))
        let local = try #require(merged.first { $0.source == .repo })
        #expect(merged.count == builtins.count + 1 && local.id == "local-check")
        #expect(local.pipeline.nodes.first?.runsOn == PlacementWire(node: "local") && local.recommendedCheck == ["make", "two words"])
        try Data("{}".utf8).write(to: file)
        await #expect(throws: QiaoAPIError.self) { try await client.recipes(project: root.path) }
        #expect(try await client.recipes() == builtins)
        #expect(try await client.hubNodes(stateDir: hub) == [])
        #expect(!FileManager.default.fileExists(atPath: db.path) && !FileManager.default.fileExists(atPath: hub.path))

        var edited = local.pipeline
        edited.workerPool = .auto
        edited.nodes[0].runsOn = PlacementWire(os: .linux, arch: .x86_64, labels: ["docker", "gpu=cuda"])
        edited.nodes[0].redispatchPolicy = .requireVerifiedStop
        _ = try await client.submit(pipeline: edited, request: "Check the recipe", projectPath: nil)
        #expect(try await client.pipelineTemplate() == edited)
    }

    @Test func compiledHelperIssuesAnExpiringInvitationInAnIsolatedHub() async throws {
        let root = try directory()
        defer { try? FileManager.default.removeItem(at: root) }
        let bin = try #require(BackendLocator.resolve(customPath: ""))
        let parent = root.appendingPathComponent("state", isDirectory: true)
        let alias = root.appendingPathComponent("linked state", isDirectory: true)
        try FileManager.default.createDirectory(at: parent, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        try FileManager.default.createSymbolicLink(at: alias, withDestinationURL: parent)
        let hub = alias.appendingPathComponent("Hub")
        let initialize = Process()
        initialize.executableURL = bin
        initialize.arguments = ["hub", "init", "--state-dir", hub.path]
        initialize.standardOutput = FileHandle.nullDevice
        try initialize.run()
        initialize.waitUntilExit()
        try #require(initialize.terminationStatus == 0)
        let client = QiaoIPCClient(executableURL: bin, databaseURL: root.appendingPathComponent("unused.sqlite"))
        defer { Task { await client.close() } }
        let start = Date.now
        let invitation = try #require(try await client.hubEnroll(host: "127.0.0.1", port: 7341, ttlSecs: 90, stateDir: hub))
        #expect(invitation.addr == "127.0.0.1:7341" && invitation.pin.hasPrefix("sha256:"))
        #expect(invitation.expiresAt.timeIntervalSince(start) >= 89 && invitation.expiresAt.timeIntervalSinceNow <= 91)
        let components = try #require(URLComponents(string: invitation.pairingURI))
        #expect(components.scheme == "qiao-pair" && components.host == "v1")
        #expect(components.queryItems?.first { $0.name == "pin" }?.value == invitation.pin)
        #expect(try await client.hubNodes(stateDir: hub) == [])
        #expect(FileManager.default.fileExists(atPath: parent.appendingPathComponent("Hub/hub.sqlite").path))
    }

    @Test @MainActor func backgroundMenuRetriesACompletedRunUntilItsReviewTaskIsKnown() async throws {
        struct Sample: RunStatusMonitorDataSource {
            let overview: ProjectRunsOverviewWire
            let details: FineInspectedRun?
            func scanProjectRuns(projectPath: String?, libraryPath: String) async throws -> ProjectRunsOverviewWire { overview }
            func inspectRunDetails(databasePath: String) async throws -> FineInspectedRun {
                guard let details else { throw QiaoAPIError(code: "operation_failed", message: "database is busy") }
                return details
            }
        }
        let library = "/managed", project = "/project"
        let record = RunRecord(title: "Gate", databasePath: library + "/gate/run.sqlite", workDirPath: library + "/gate/work",
                               projectPath: project, checkCommand: [])
        let item = ProjectRunWire(database: record.databasePath, base: "abc", branch: nil, status: "completed",
                                  taskCounts: ["completed": 1], driverState: nil, liveSessions: nil, usage: nil)
        let overview = ProjectRunsOverviewWire(project: project, library: library, runs: [item])
        let monitor = RunStatusMonitor()
        func poll(_ runs: [RunRecord], details: FineInspectedRun?) async -> [RunRecord] {
            let result = await monitor.performTick(runs: runs, managedLibraryPath: library, ignoredDiscoveredDatabases: [],
                                                   activeViewedRunIDs: [], isAppActive: false,
                                                   dataSource: Sample(overview: overview, details: details))
            return result.updatedRuns
        }
        let first = await poll([record], details: nil)
        #expect(first.first?.lastKnownStatus == "completed" && first.first?.sidebarStatus.attentionTasks == nil)
        let task = TaskWire(id: 9, agent: "integrator", instruction: "Check", status: "completed", token: nil, result: nil)
        var snapshot = SnapshotWire(project: nil, tasks: [task], edges: [], status: "completed", cursor: 7, approval: nil)
        snapshot.activeReviewRevision = 2
        snapshot.activeReviewTaskID = task.id
        let second = await poll(first, details: .init(snapshot: snapshot, driverStatus: nil, modelPolicy: nil,
                                                      sessions: nil, failedAttemptNumbers: [:]))
        #expect(second.first?.sidebarStatus.attentionTasks == [.init(kind: .review, taskID: task.id)])
    }

    @Test func hubStatusAndRemoteWorkerWireDecode() throws {
        let statusData = Data(#"""
        {"initialized":true,"running":true,"pid":4242,"addr":"0.0.0.0:7443","pin":"sha256:abc","transport":"tls","nodes_total":2,"nodes_online":1}
        """#.utf8)
        let status = try JSONDecoder().decode(HubStatusWire.self, from: statusData)
        #expect(status.initialized && status.running && status.pid == 4242)
        #expect(status.addr == "0.0.0.0:7443" && status.transport == "tls")
        #expect(status.nodesTotal == 2 && status.nodesOnline == 1)

        let taskData = Data(#"""
        {"id":3,"agent":"codex","instruction":"Check","status":"completed","result":"ok","role":"review",
         "remote_worker":{
           "worker_node_id":"node-1234","worker_name":"win-box","worker_os":"windows","worker_arch":"x86_64",
           "hub_job_id":"job-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
           "check_receipt":{
             "candidate_commit_oid":"1111111111111111111111111111111111111111",
             "review_revision":1,
             "exported_test_tree_oid":"2222222222222222222222222222222222222222",
             "worker_node_id":"node-1234",
             "os":"windows",
             "arch":"x86_64",
             "containment_level":"strict_job_object",
             "exit_code":0,
             "log_sha256":"3333333333333333333333333333333333333333333333333333333333333333"
           }
         }}
        """#.utf8)
        let task = try JSONDecoder().decode(TaskWire.self, from: taskData)
        let remote = try #require(task.remoteWorker)
        #expect(remote.workerNodeID == "node-1234" && remote.workerName == "win-box")
        #expect(remote.workerOS == "windows" && remote.workerArch == "x86_64")
        #expect(remote.checkReceipt?.exitCode == 0 && remote.checkReceipt?.os == .windows)
    }
}
