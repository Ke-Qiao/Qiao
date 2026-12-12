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

    @Test func lanScanConnectAndExtendedHubStatusWireDecode() throws {
        // Backward-compatible HubStatusWire without relay fields
        let legacyStatus = try JSONDecoder().decode(HubStatusWire.self, from: Data(#"""
        {"initialized":true,"running":false,"pid":null,"addr":null,"pin":null,"transport":null,"nodes_total":0,"nodes_online":0}
        """#.utf8))
        #expect(legacyStatus.relayAddr == nil && legacyStatus.relayConnected == nil)

        // Extended HubStatusWire with relay fields
        let relayStatus = try JSONDecoder().decode(HubStatusWire.self, from: Data(#"""
        {"initialized":true,"running":true,"pid":9001,"addr":"0.0.0.0:7443","pin":"sha256:def","transport":"tls",
         "nodes_total":3,"nodes_online":2,"relay_addr":"relay.example.com:7445","relay_connected":true}
        """#.utf8))
        #expect(relayStatus.relayAddr == "relay.example.com:7445" && relayStatus.relayConnected == true)

        // HubScanWire with explicit and defaulted pairing flags
        let scanData = Data(#"""
        {"peers":[
          {"device_id":"dev-mac","name":"Studio Mac","os":"macos","arch":"aarch64","ip":"192.168.1.20","offer_port":7444,
           "tools":["codex","claude"],"labels":["xcode"],"max_concurrency":4,"already_paired":true,"paired_this_hub":true},
          {"device_id":"dev-win","name":"Win GPU","os":"windows","arch":"x86_64","ip":"192.168.1.33","offer_port":7444,
           "tools":["codex"],"labels":["gpu=cuda","rust"],"max_concurrency":2}
        ]}
        """#.utf8)
        let scan = try JSONDecoder().decode(HubScanWire.self, from: scanData)
        #expect(scan.peers.count == 2)
        #expect(scan.peers[0].id == "dev-mac-192.168.1.20-7444")
        #expect(scan.peers[0].alreadyPaired && scan.peers[0].pairedThisHub)
        #expect(scan.peers[1].id == "dev-win-192.168.1.33-7444")
        #expect(scan.peers[1].os == .windows && scan.peers[1].arch == .x86_64)
        #expect(!scan.peers[1].alreadyPaired && !scan.peers[1].pairedThisHub)
        #expect(!scan.peers[0].canAcceptLanOffer && scan.peers[1].canAcceptLanOffer)

        let otherHubPeer = DiscoveredLanPeerWire(
            deviceID: "dev-other",
            name: "Other Hub Box",
            os: .linux,
            arch: .x86_64,
            ip: "192.168.1.99",
            offerPort: 0,
            alreadyPaired: true,
            pairedThisHub: false
        )
        #expect(!otherHubPeer.canAcceptLanOffer)

        // HubConnectResultWire for LAN direct, relay tunnel, and rejected attempts
        let lanResult = try JSONDecoder().decode(HubConnectResultWire.self, from: Data(#"""
        {"connected":true,"node_id":"node-win","name":"Win GPU","sas_code":"482 917","addr":"192.168.1.33:7444","mode":"lan","relay_addr":null}
        """#.utf8))
        #expect(lanResult.connected && lanResult.nodeID == "node-win" && lanResult.sasCode == "482 917")
        #expect(!lanResult.isRelayed && lanResult.modeDisplayLabel == "直连")

        let relayResult = try JSONDecoder().decode(HubConnectResultWire.self, from: Data(#"""
        {"connected":true,"node_id":"node-remote","name":"Office Linux","sas_code":"113 509","addr":null,"mode":"relay","relay_addr":"relay.example.com:7445"}
        """#.utf8))
        #expect(relayResult.connected && relayResult.isRelayed && relayResult.modeDisplayLabel == "中继加密隧道")
        #expect(relayResult.relayAddr == "relay.example.com:7445")

        let rejected = try JSONDecoder().decode(HubConnectResultWire.self, from: Data(#"{"connected":false}"#.utf8))
        #expect(!rejected.connected && rejected.nodeID == nil && rejected.sasCode == nil)
    }

    @Test func assistCodeInputNormalizesAndSplitsCombinedFormats() {
        #expect(NormalizedAssistInput.normalize(code: "   ") == nil)

        // Direct assist code preserves exact base64url payload case and omits passcode
        let direct = NormalizedAssistInput.normalize(code: "  qiao-d1-AbCdEf_123-XyZ  ", passcode: "IGNORED")
        #expect(direct == NormalizedAssistInput(kind: .direct, code: "QIAO-D1-AbCdEf_123-XyZ", passcode: nil))
        #expect(NormalizedAssistInput.splitCombinedPaste("QIAO-D1-AbCdEf_123-XyZ") == nil)

        // Combined formats split cleanly into XXX-XXX-XXX + 6-char uppercase passcode
        let combinedSamples = [
            "QIAO-482917305-K7M4P9",
            "qiao-482-917-305-k7m4p9",
            "482-917-305 K7M4P9",
            "482-917-305/k7m4p9",
            "482917305 k7m-4p9",
            "482 917 305 K7M4P9"
        ]
        for sample in combinedSamples {
            let parsed = NormalizedAssistInput.normalize(code: sample)
            #expect(parsed == NormalizedAssistInput(kind: .relay, code: "482-917-305", passcode: "K7M4P9"))
            let split = NormalizedAssistInput.splitCombinedPaste(sample)
            #expect(split?.code == "482-917-305" && split?.passcode == "K7M4P9")
        }

        // Combined code with digit-leading passcode works because separator is present
        let digitPasscode = NormalizedAssistInput.normalize(code: "QIAO-482917305-2K7M4P")
        #expect(digitPasscode == NormalizedAssistInput(kind: .relay, code: "482-917-305", passcode: "2K7M4P"))

        // Separate 9-digit code + separate passcode
        let separate = NormalizedAssistInput.normalize(code: "482917305", passcode: "k7m 4p9")
        #expect(separate == NormalizedAssistInput(kind: .relay, code: "482-917-305", passcode: "K7M4P9"))
        #expect(NormalizedAssistInput.splitCombinedPaste("482-917-305") == nil)

        // 10 consecutive digits without separator must NOT falsely split as 9-digit + passcode
        let tenDigits = NormalizedAssistInput.normalize(code: "1234567890")
        #expect(tenDigits == NormalizedAssistInput(kind: .relay, code: "1234567890", passcode: nil))
        #expect(NormalizedAssistInput.splitCombinedPaste("1234567890") == nil)
    }

    @Test @MainActor func hubLanAndAssistIPCRequestsMatchContractAndDowngradeGracefully() async throws {
        let root = try directory()
        let suite = "qiao-wave6-lan-" + UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { try? FileManager.default.removeItem(at: root); defaults.removePersistentDomain(forName: suite) }

        let helper = root.appendingPathComponent("mock-hub")
        try #"""
        #!/usr/bin/perl
        use JSON::PP;
        exit 0 unless $ARGV[0] eq '--db';
        my $legacy = -e "$0.legacy";
        $|=1;
        while (<STDIN>) {
            my $f = decode_json($_);
            my $r = $f->{request};
            my $op = $r->{op};
            open(my $log, '>>', "$ARGV[1].requests") or die $!;
            print $log encode_json($r), "\n";
            close($log);
            my $reply;
            if ($legacy && ($op eq 'hub_scan' || $op eq 'hub_connect_lan' || $op eq 'hub_connect_assist')) {
                $reply = { error => { code => 'invalid_request', message => "unknown variant '$op'" } };
            } elsif ($op eq 'hub_nodes') {
                $reply = { result => { nodes => [] } };
            } elsif ($op eq 'hub_status') {
                $reply = { result => {
                    initialized => JSON::PP::true, running => JSON::PP::true, pid => 1234,
                    addr => '0.0.0.0:7443', pin => 'sha256:abc', transport => 'tls',
                    nodes_total => 1, nodes_online => 1,
                    relay_addr => 'relay.example.com:7445', relay_connected => JSON::PP::true
                }};
            } elsif ($op eq 'hub_start') {
                $reply = { result => {
                    initialized => JSON::PP::true, running => JSON::PP::true, pid => 1234,
                    addr => ($r->{bind} // '0.0.0.0:7443'), pin => 'sha256:abc', transport => 'tls',
                    nodes_total => 0, nodes_online => 0,
                    relay_addr => $r->{relay}, relay_connected => defined($r->{relay}) ? JSON::PP::true : JSON::PP::false
                }};
            } elsif ($op eq 'hub_scan') {
                $reply = { result => { peers => [{
                    device_id => 'dev-linux', name => 'Build Linux', os => 'linux', arch => 'x86_64',
                    ip => '192.168.1.50', offer_port => 7444, tools => ['codex'], labels => ['docker'],
                    max_concurrency => 4, already_paired => JSON::PP::false, paired_this_hub => JSON::PP::false
                }]}};
            } elsif ($op eq 'hub_connect_lan') {
                $reply = { result => {
                    connected => JSON::PP::true, node_id => 'node-linux', name => 'Build Linux',
                    sas_code => '654 321', addr => "$r->{ip}:$r->{offer_port}", mode => 'lan'
                }};
            } elsif ($op eq 'hub_connect_assist') {
                $reply = { result => {
                    connected => JSON::PP::true, node_id => 'node-office', name => 'Office Win',
                    sas_code => '908 112', mode => 'relay', relay_addr => $r->{relay}
                }};
            } else {
                $reply = { error => { code => 'invalid_request', message => "unknown variant '$op'" } };
            }
            print encode_json({ v => 1, id => $f->{id}, %$reply }), "\n";
        }
        """#.write(to: helper, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: helper.path)

        defaults.set(helper.path, forKey: BackendLocator.userDefaultsKey)
        let store = WorkbenchStore(customStorageRoot: root, persistsIndex: false, preferences: defaults)

        // 1. hub_start omits relay when blank and sends relay when provided
        let noRelay = try #require(try await store.startHub(bind: "0.0.0.0:7443", advertiseMDNS: true, relay: "   "))
        #expect(noRelay.running && noRelay.relayAddr == nil)
        let withRelay = try #require(try await store.startHub(bind: "0.0.0.0:7443", advertiseMDNS: true, relay: "relay.example.com:7445"))
        #expect(withRelay.relayAddr == "relay.example.com:7445" && withRelay.relayConnected == true)

        // 2. LAN scan + connect updates discoveredLanPeers and lastConnectionBanner
        await store.scanLanPeers(timeoutMs: 1500)
        #expect(store.hasScannedLanPeers && store.lanScanError == nil && store.discoveredLanPeers.count == 1)
        let peer = try #require(store.discoveredLanPeers.first)
        let closedPortPeer = DiscoveredLanPeerWire(
            deviceID: "dev-other",
            name: "Other Hub Box",
            os: .linux,
            arch: .x86_64,
            ip: "192.168.1.99",
            offerPort: 0,
            alreadyPaired: true,
            pairedThisHub: false
        )
        await #expect(throws: QiaoAPIError.self) {
            _ = try await store.connectLanPeer(closedPortPeer)
        }
        let lanReply = try await store.connectLanPeer(peer)
        #expect(lanReply.connected && lanReply.sasCode == "654 321")
        #expect(store.discoveredLanPeers.first?.pairedThisHub == true)
        #expect(store.lastConnectionBanner?.contains("654 321") == true)

        // 3. Cross-LAN assist code normalizes combined paste & passes relay
        let assistReply = try await store.connectAssistCode("QIAO-482917305-K7M4P9", passcode: nil, relay: "relay.example.com:7445")
        #expect(assistReply.connected && assistReply.isRelayed && assistReply.modeDisplayLabel == "中继加密隧道")
        #expect(store.lastConnectionBanner?.contains("Office Win") == true)
        #expect(store.lastConnectionBanner?.contains("中继加密隧道") == true)

        // Verify exact wire JSON payloads logged by mock helper
        let logText = try String(contentsOfFile: root.appendingPathComponent("probe-nonexistent.sqlite.requests").path, encoding: .utf8)
        let logged = try logText.split(separator: "\n").map {
            try #require(JSONSerialization.jsonObject(with: Data($0.utf8)) as? [String: Any])
        }
        let startRequests = logged.filter { ($0["op"] as? String) == "hub_start" }
        #expect(startRequests.count == 2)
        #expect(startRequests[0]["relay"] == nil && (startRequests[0]["advertise_mdns"] as? Bool) == true)
        #expect((startRequests[1]["relay"] as? String) == "relay.example.com:7445")

        let scanRequest = try #require(logged.first { ($0["op"] as? String) == "hub_scan" })
        #expect((scanRequest["timeout_ms"] as? Int) == 1500)

        let lanRequest = try #require(logged.first { ($0["op"] as? String) == "hub_connect_lan" })
        #expect((lanRequest["ip"] as? String) == "192.168.1.50" && (lanRequest["offer_port"] as? Int) == 7444)
        #expect((lanRequest["device_id"] as? String) == "dev-linux")

        let assistRequest = try #require(logged.first { ($0["op"] as? String) == "hub_connect_assist" })
        #expect((assistRequest["assist_code"] as? String) == "482-917-305")
        #expect((assistRequest["passcode"] as? String) == "K7M4P9")
        #expect((assistRequest["relay"] as? String) == "relay.example.com:7445")

        // 4. Legacy helper gracefully downgrades new operations
        try Data().write(to: URL(fileURLWithPath: helper.path + ".legacy"))
        await store.reloadBackendConfiguration()
        await store.scanLanPeers()
        #expect(!store.backendCapabilities.contains(.hubScan))
        #expect(store.lanScanError == nil && store.discoveredLanPeers.isEmpty)
        await #expect(throws: QiaoAPIError.self) {
            _ = try await store.connectLanPeer(peer)
        }
        #expect(!store.backendCapabilities.contains(.hubConnectLan))
        await #expect(throws: QiaoAPIError.self) {
            _ = try await store.connectAssistCode("482-917-305", passcode: "K7M4P9", relay: nil)
        }
        #expect(!store.backendCapabilities.contains(.hubConnectAssist))
        await store.detach()
    }

    @Test func compiledHelperHandlesHubStatusScanAndAssistErrorsBeforeCreatingRunDatabase() async throws {
        let root = try directory()
        defer { try? FileManager.default.removeItem(at: root) }
        let bin = try #require(BackendLocator.resolve(customPath: ""))
        let db = root.appendingPathComponent("unused.sqlite")
        let hub = root.appendingPathComponent("Hub")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: db)
        defer { Task { await client.close() } }

        // 1. hub_status decodes extended relay_addr / relay_connected cleanly on real binary
        let status = try #require(try await client.hubStatus(stateDir: hub))
        #expect(!status.initialized && !status.running)
        #expect(status.relayAddr == nil && status.relayConnected != true)

        // 2. hub_scan succeeds over real IPC and decodes HubScanWire cleanly
        let scan = try #require(try await client.hubScan(timeoutMs: 250, stateDir: hub))
        #expect(await client.supports(.hubScan))
        _ = scan.peers

        // 3. hub_connect_assist with an invalid code returns a real backend error (NOT unknown op downgrade)
        var assistError: QiaoAPIError?
        do {
            _ = try await client.hubConnectAssist(
                assistCode: "INVALID-ASSIST-CODE",
                passcode: nil,
                relay: nil,
                stateDir: hub
            )
        } catch let error as QiaoAPIError {
            assistError = error
        }
        let captured = try #require(assistError)
        #expect(!captured.isUnsupportedOperation)
        #expect(!captured.message.isEmpty)
        #expect(await client.supports(.hubConnectAssist))

        // Must not create a run database
        #expect(!FileManager.default.fileExists(atPath: db.path))
    }
}
