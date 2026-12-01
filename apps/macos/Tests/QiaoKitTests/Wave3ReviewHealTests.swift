import Foundation
import Testing
@testable import QiaoKit

@Suite("Wave 3 review and auto-heal IPC")
struct Wave3ReviewHealTests {
    private func decode<T: Decodable>(_ type: T.Type, _ json: String) throws -> T {
        try JSONDecoder().decode(type, from: Data(json.utf8))
    }

    @Test func flattenedVerdictsAndPerTargetLedgerRowsDecodeLosslessly() throws {
        let records = try decode([ReviewVerdictWire].self, """
        [{"task_id":9,"attempt":2,"created_at":"now","verdict":"changes_requested","summary":"Check bounds",
          "findings":[{"file":"src/a.rs","line":42,"severity":"critical","comment":"Guard empty input","target_node":"api"},
                      {"file":"src/a.rs","line":43,"severity":"minor","comment":"Clarify the label"}]}]
        """)
        let record = try #require(records.first)
        #expect(record.taskID == 9 && record.attempt == 2 && record.createdAt == "now")
        #expect(record.verdict == .changesRequested && record.summary == "Check bounds")
        #expect(record.findings.map(\.targetNode) == ["api", nil])
        #expect(record.findings.first?.line == 42 && record.findings.first?.severity == .critical)

        let status = try decode(HealStatusWire.self, """
        {"policy":{"max_revisions":2,"on_check_failure":true,"max_tokens":18446744073709551615},
         "rounds_used":1,"tokens_used":18446744073709551615,"usage_complete":false,
         "budget_exhausted":true,"exhausted_reason":"usage_unknown","ledger":[
         {"round":1,"trigger_task_id":9,"trigger_attempt":2,"trigger_kind":"check_failure","target_task_id":3,
          "revised_attempt":4,"tokens_used_snapshot":18446744073709551614,"feedback_summary":"Check bounds","created_at":"then"}]}
        """)
        #expect(status.isVisible && status.policy?.maxTokens == UInt64.max && status.tokensUsed == UInt64.max)
        #expect(status.roundsUsed == 1 && !status.usageComplete && status.exhaustedReason == "usage_unknown")
        let row = try #require(status.ledger.first)
        #expect(row.triggerTaskID == 9 && row.triggerAttempt == 2 && row.triggerKind == .checkFailure)
        #expect(row.targetTaskID == 3 && row.revisedAttempt == 4 && row.tokensUsedSnapshot == UInt64.max - 1)
        #expect(row.feedbackSummary == "Check bounds" && row.createdAt == "then")
        #expect(try JSONDecoder().decode(HealStatusWire.self, from: JSONEncoder().encode(status)) == status)
    }

    @Test func policiesUseRustDefaultsAndRoundTripWithTheCanonicalKey() throws {
        let nodes = #""nodes":[{"id":"audit","agent":"agy","role":"review","instruction":"inspect"}]"#
        let legacy = try decode(PipelineWire.self, "{\(nodes)}")
        #expect(legacy.autoHeal == nil && !legacy.requiresProject)
        #expect(!String(decoding: try JSONEncoder().encode(legacy), as: UTF8.self).contains("auto_heal"))
        #expect(try decode(PipelineWire.self, "{\(nodes),\"auto_heal\":{}}").autoHeal == AutoHealPolicyWire())
        let pipeline = try decode(PipelineWire.self, "{\(nodes),\"heal_budget\":{\"max_revisions\":5,\"min_severity\":\"critical\"}}")
        let data = try PipelineTemplateStore.encodePurePipeline(pipeline)
        let json = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
        let policy = try #require(json["auto_heal"] as? [String: Any])
        #expect(json["heal_budget"] == nil && policy["max_revisions"] as? Int == 5)
        #expect(policy["min_severity"] as? String == "critical" && policy["on_review_reject"] as? Bool == false)
        #expect(try JSONDecoder().decode(PipelineWire.self, from: data) == pipeline)
        for bad in [#""auto_heal":{},"heal_budget":{}"#, #""auto_heal":{"max_revision":4}"#, #""auto_heal":{"on_check_failure":null}"#] {
            #expect(throws: DecodingError.self) { try decode(PipelineWire.self, "{\(nodes),\(bad)}") }
        }
        var invalid = pipeline
        invalid.autoHeal?.maxRevisions = 6
        #expect(throws: QiaoAPIError.self) { try PipelineDraftAnalyzer.validateStructure(invalid).get() }
    }

    @Test @MainActor func olderHelperDowngradesEachReadOnceAndStillRefreshesTheRun() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let helper = root.appendingPathComponent("legacy")
        let trace = root.appendingPathComponent("ops")
        try #"""
        #!/usr/bin/perl
        use JSON::PP;
        $| = 1;
        my $heal_reads = 0;
        while (<STDIN>) {
            my $f = decode_json($_);
            my $op = $f->{request}->{op};
            open my $log, '>>', $ARGV[1] or die $!; print $log "$op\n"; close $log;
            my $reply = {v=>1, id=>$f->{id}};
            if ($op eq 'review_verdicts' || $op eq 'heal_status') {
                $reply->{error} = ($op eq 'heal_status' && ++$heal_reads == 1)
                    ? {code=>'operation_failed',message=>'database locked'}
                    : {code=>'invalid_request',message=>"unknown variant `$op`"};
            } else {
                $reply->{result} = $op eq 'snapshot' ? {tasks=>[],edges=>[],status=>'pending',cursor=>0}
                    : $op eq 'run_config' ? undef : $op eq 'sessions' ? [] : {};
            }
            print encode_json($reply), "\n";
        }
        """#.write(to: helper, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: helper.path)
        let client = QiaoIPCClient(executableURL: helper, databaseURL: trace)
        let store = WorkbenchStore(preview: true)
        store.activeClient = client
        await #expect(throws: QiaoAPIError(code: "operation_failed", message: "database locked")) {
            try await client.healStatus()
        }
        #expect(try await client.reviewVerdicts().isEmpty)
        #expect(await client.unsupportedCapabilities == [.reviewVerdicts])
        await store.manualRefresh()
        await store.manualRefresh()
        #expect(store.snapshot?.status == "pending" && store.bannerErrorMessage == nil)
        #expect(store.reviewVerdicts.isEmpty && store.healStatus == nil)
        #expect(!store.backendCapabilities.contains(.reviewVerdicts) && !store.backendCapabilities.contains(.healStatus))
        #expect(store.backendCapabilities.contains(.usage))
        let calls = try String(contentsOf: trace, encoding: .utf8).split(separator: "\n")
        #expect(calls.filter { $0 == "review_verdicts" }.count == 1)
        #expect(calls.filter { $0 == "heal_status" }.count == 2)
        await store.detach()
    }

    @Test(arguments: [ReviewVerdictWire.Decision.approve, .changesRequested])
    @MainActor func liveQiaoRecordsAReviewAndRequeuesItsTarget(secondVerdict: ReviewVerdictWire.Decision) async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let binary = try #require(BackendLocator.resolve(), "Build qiao before running the IPC tests.")
        let db = root.appendingPathComponent("run.sqlite")
        let repo = root.appendingPathComponent("repo")
        let work = root.appendingPathComponent("trees")
        let git = URL(fileURLWithPath: "/usr/bin/git")
        try run(git, ["init", "-q", repo.path])
        try run(git, ["-C", repo.path, "-c", "user.name=Fixture", "-c", "user.email=test@example.com",
                      "-c", "commit.gpgSign=false", "commit", "-qm", "base", "--allow-empty"])
        let client = QiaoIPCClient(executableURL: binary, databaseURL: db)
        let store = WorkbenchStore(preview: true)
        store.activeClient = client
        let policy = AutoHealPolicyWire(maxRevisions: 1, onReviewReject: true)
        let pipeline = PipelineWire(nodes: [
            .init(id: "api", agent: "agy", instruction: "Write the example", role: "code"),
            .init(id: "audit", agent: "reviewer", instruction: "Read the example", needs: ["api"], role: "review")
        ], autoHeal: policy)
        #expect(try await client.validate(pipeline: pipeline))
        let ids = try await client.submit(pipeline: pipeline, request: "Exercise review", projectPath: repo.path)
        let api = try #require(ids["api"]), audit = try #require(ids["audit"])
        #expect(try await client.pipelineTemplate()?.autoHeal == policy)
        #expect(try await client.reviewVerdicts().isEmpty)
        let initial = try #require(try await client.healStatus())
        #expect(initial.policy == policy && initial.roundsUsed == 0 && initial.ledger.isEmpty)

        let coder = try FixtureMCP(binary: binary, db: db, arguments: ["--agent", "agy", "--coding-work-dir", work.path])
        defer { coder.close() }
        let reviewer = try FixtureMCP(binary: binary, db: db, arguments: ["--agent", "reviewer"])
        defer { reviewer.close() }

        func deliver(_ attempt: Int) throws {
            let claim = try coder.call("claim_code", ["id": api, "attempt": attempt])
            let tree = try #require(claim["worktree"] as? String)
            let token = try #require((claim["task"] as? [String: Any])?["token"] as? String)
            try "revision \(attempt)".write(to: URL(fileURLWithPath: tree).appendingPathComponent("answer.txt"),
                                           atomically: true, encoding: .utf8)
            _ = try coder.call("finish_code", ["id": api, "attempt": attempt, "token": token, "summary": "example"])
        }
        func review(_ json: String) throws {
            let claim = try reviewer.call("claim_task", [:])
            let token = try #require((claim["task"] as? [String: Any])?["token"] as? String)
            _ = try reviewer.call("complete_task", ["id": audit, "token": token, "result": json])
        }
        let rejection = #"{"verdict":"changes_requested","summary":"Update example","findings":[{"file":"answer.txt","line":1,"severity":"major","target_node":"api","comment":"Use the revised example"}]}"#
        try deliver(1)
        try review(rejection)
        await store.manualRefresh()
        let rejected = try #require(store.snapshot?.tasks.first { $0.id == audit })
        #expect(store.currentVerdict(for: rejected)?.findings.first?.targetNode == "api")
        #expect(store.snapshot?.reviewGatePassed == false)

        // Exit 2 means drive has queued the revision and is waiting for the external worker.
        let drive = ["--db", db.path, "drive", "--wait", "0", "--work-dir", work.path]
        try run(binary, drive, expecting: 2)
        await store.refreshRun(using: client, full: false)
        let requeued = try #require(store.snapshot?.tasks.first { $0.id == audit })
        #expect(store.currentVerdict(for: requeued) == nil && store.reviewVerdicts.count == 1)
        let healing = try #require(store.healStatus)
        let row = try #require(healing.ledger.first)
        #expect(healing.roundsUsed == 1 && !healing.budgetExhausted && row.triggerKind == .reviewReject)
        #expect(row.triggerTaskID == audit && row.targetTaskID == api && row.revisedAttempt == 2)
        #expect(row.feedbackSummary.contains("Use the revised example"))

        try deliver(2)
        try review(secondVerdict == .approve ? #"{"verdict":"approve","summary":"Example fixed","findings":[]}"# : rejection)
        try run(binary, drive, expecting: secondVerdict == .approve ? 0 : 1)
        await store.refreshRun(using: client, full: false)
        let reviewed = try #require(store.snapshot?.tasks.first { $0.id == audit })
        #expect(store.currentVerdict(for: reviewed)?.verdict == secondVerdict)
        #expect(store.reviewVerdicts.map(\.attempt) == [1, 2] && store.snapshot?.reviewGatePassed == (secondVerdict == .approve))
        let final = try #require(store.healStatus)
        #expect(final.roundsUsed == 1 && final.ledger == healing.ledger)
        #expect(final.budgetExhausted == (secondVerdict == .changesRequested))
        #expect(final.exhaustedReason == (secondVerdict == .changesRequested ? "max_revisions" : nil))
        store.resetAttachment()
        #expect(store.reviewVerdicts.isEmpty && store.healStatus == nil)
        await client.close()
    }

    private func temporaryDirectory() throws -> URL {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        return root
    }

    private func run(_ binary: URL, _ arguments: [String], expecting status: Int32 = 0) throws {
        let process = Process()
        process.executableURL = binary
        process.arguments = arguments
        var environment = ProcessInfo.processInfo.environment
        environment.removeValue(forKey: "QIAO_ON_EXTERNAL_READY")
        process.environment = environment
        process.standardOutput = FileHandle.nullDevice
        try process.run()
        process.waitUntilExit()
        try #require(process.terminationStatus == status)
    }
}

/// Local stdio peer for the same claim and completion tools used by an MCP review host.
private final class FixtureMCP {
    private let process = Process(), input = Pipe(), output = Pipe()
    private var nextID = 0

    init(binary: URL, db: URL, arguments: [String]) throws {
        process.executableURL = binary
        process.arguments = ["--db", db.path, "mcp"] + arguments
        process.standardInput = input
        process.standardOutput = output
        try process.run()
        do {
            _ = try request("initialize", ["protocolVersion": "2025-11-25", "clientInfo": ["name": "wave3-test", "version": "1"], "capabilities": [:]])
            try send(["jsonrpc": "2.0", "method": "notifications/initialized"])
        } catch {
            close()
            throw error
        }
    }

    func close() {
        try? input.fileHandleForWriting.close()
        process.waitUntilExit()
    }

    func call(_ tool: String, _ arguments: [String: Any]) throws -> [String: Any] {
        let result = try request("tools/call", ["name": tool, "arguments": arguments])
        return try #require(result["structuredContent"] as? [String: Any], "Expected a successful \(tool) reply")
    }

    private func send(_ frame: [String: Any]) throws {
        var bytes = try JSONSerialization.data(withJSONObject: frame)
        bytes.append(10)
        try input.fileHandleForWriting.write(contentsOf: bytes)
    }

    private func request(_ method: String, _ params: [String: Any]) throws -> [String: Any] {
        nextID += 1
        try send(["jsonrpc": "2.0", "id": nextID, "method": method, "params": params])
        var data = Data()
        while let byte = try output.fileHandleForReading.read(upToCount: 1)?.first, byte != 10 { data.append(byte) }
        let reply = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
        try #require(reply["id"] as? Int == nextID)
        return try #require(reply["result"] as? [String: Any])
    }
}
