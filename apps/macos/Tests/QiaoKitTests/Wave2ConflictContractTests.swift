import Foundation
import Testing
@testable import QiaoKit

@Suite("Wave 2 conflict and contract IPC")
struct Wave2ConflictContractTests {
    @Test func pipelineRoundTripPreservesOptionalFieldsAndArguments() throws {
        let source = #"""
        {"on_conflict":{"agent":"claude"},"nodes":[
          {"id":"spec","agent":"agy","role":"code","instruction":"Specify","contract_lock_paths":["test files/**"],
           "lock_created_paths":true,"verify_red_check":["sh","test files/check.sh",""]},
          {"id":"join","agent":"integrator","instruction":"Test","needs":["spec"],
           "on_conflict":{"agent":"agy-cli","model":"selected","reasoning_effort":"high","max_attempts":3}}]}
        """#
        let pipeline = try JSONDecoder().decode(PipelineWire.self, from: Data(source.utf8))
        #expect(pipeline.onConflict == .init(agent: "claude"))
        #expect(pipeline.nodes[1].onConflict == .init(agent: "agy-cli", maxAttempts: 3, model: "selected", reasoningEffort: "high"))
        #expect(pipeline.nodes[0].lockCreatedPaths == true)
        #expect(pipeline.nodes[0].contractLockPaths == ["test files/**"])
        #expect(pipeline.nodes[0].verifyRedCheck == ["sh", "test files/check.sh", ""])
        let encoded = try PipelineTemplateStore.encodePurePipeline(pipeline)
        #expect(try JSONDecoder().decode(PipelineWire.self, from: encoded) == pipeline)
        let legacy = try JSONDecoder().decode(PipelineNodeWire.self, from: Data(#"{"id":"old","agent":"codex","instruction":"work"}"#.utf8))
        let keys = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(legacy)) as? [String: Any])
        #expect(Set(keys.keys) == ["id", "agent", "instruction", "needs"])
        #expect(throws: DecodingError.self) {
            try JSONDecoder().decode(OnConflictWire.self, from: Data(#"{"agent":"codex","max_tries":2}"#.utf8))
        }
    }

    @Test @MainActor func unknownOperationsDowngradeIndependentlyAndNeverResume() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let helper = root.appendingPathComponent("legacy-helper")
        let trace = root.appendingPathComponent("requests")
        try #"""
        #!/usr/bin/perl
        use JSON::PP;
        $| = 1;
        while (my $line = <STDIN>) {
            my $frame = decode_json($line);
            my $op = $frame->{request}{op};
            open(my $out, '>>', $ARGV[1]) or die $!;
            print $out "$op\n";
            close $out;
            print encode_json({v=>1,id=>$frame->{id},error=>{code=>'invalid_request',message=>"unknown variant $op"}}), "\n";
        }
        """#.write(to: helper, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: helper.path)
        let client = QiaoIPCClient(executableURL: helper, databaseURL: trace)
        let store = WorkbenchStore(customStorageRoot: root, preview: true)
        store.activeClient = client
        let snap = try JSONDecoder().decode(SnapshotWire.self, from: Data(#"""
        {"tasks":[{"id":3,"agent":"integrator","instruction":"merge","status":"failed"}],"edges":[],"cursor":0,"status":"failed"}
        """#.utf8))
        store.snapshot = snap
        for _ in 0..<2 { await store.refreshConflictAndContractEvidence(using: client, snapshot: snap, changedTasks: nil) }
        #expect(!store.backendCapabilities.contains(.conflictInfo) && !store.backendCapabilities.contains(.contractLocks))
        #expect(store.backendCapabilities.contains(.resolveConflict))
        for _ in 0..<2 {
            await store.resolveConflict(taskID: 3, expectedAttempt: 1, agent: "codex", model: nil, reasoningEffort: nil)
        }
        // Direct callers share the client's cached negative response too.
        await #expect(throws: QiaoAPIError.self) { try await client.conflictInfo(task: 3) }
        #expect(!store.backendCapabilities.contains(.resolveConflict) && store.backendCapabilities.contains(.checkLog))
        #expect(store.bannerErrorMessage == nil)
        await client.close()
        #expect(try String(contentsOf: trace, encoding: .utf8).split(separator: "\n") == ["contract_locks", "conflict_info", "resolve_conflict"])
    }

    @Test @MainActor func unselectedIntegratorGetsItsReviewedResolutionAfterResume() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let helper = root.appendingPathComponent("review-fixture")
        try #"""
        #!/usr/bin/perl
        use strict;
        use JSON::PP;
        $| = 1;
        my $phase = 0;
        my $merge = {task_id=>7, attempt=>1, worktree_path=>'/conflict', ours_commit=>'left', theirs_commit=>'right',
                     conflicted_paths=>['file'], diff_truncated=>JSON::PP::false, status=>'conflicted'};
        while (my $line = <STDIN>) {
            my $frame = decode_json($line);
            my $op = $frame->{request}{op};
            if ($op eq 'resolve_conflict') {
                $merge->{status} = 'resolved';
                $merge->{resolution_commit} = 'intermediate';
                $merge->{resolver_agent} = $frame->{request}{agent};
            }
            $phase = 1 if $op eq 'resume';
            $phase = 2 if $op eq 'retry';
            my $task = {id=>7,agent=>'integrator',instruction=>'merge',status=>($phase ? 'completed' : 'failed')};
            my $result = $task;
            if ($op eq 'snapshot') { $result = {tasks=>[$task],edges=>[],cursor=>$phase,status=>$task->{status},active_review_revision=>$phase || undef,active_review_task_id=>7}; }
            if ($op eq 'events') { $result = {next_cursor=>$phase,events=>[{seq=>$phase,kind=>'completed',status=>'completed',task_id=>7,timestamp=>'1'}]}; }
            if ($op eq 'conflict_info') { $result = $merge; }
            if ($op eq 'review') { $result = {task_id=>7,attempt=>$phase+1,commit=>'tested',review_revision=>$phase,diff=>'',
                diff_truncated=>JSON::PP::false,log_truncated=>JSON::PP::false,conflict_resolution=>($phase == 1 ? $merge : undef)}; }
            if ($op eq 'contract_locks') { $result = {locks=>[],violations=>[]}; }
            if ($op eq 'run_config') { $result = {work_dir=>'/fixture',check=>['true']}; }
            if ($op eq 'driver' || $op eq 'resume') { $result = {state=>'idle',log=>''}; }
            if ($op eq 'sessions') { $result = []; }
            print encode_json({v=>1,id=>$frame->{id},result=>$result}), "\n";
        }
        """#.write(to: helper, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: helper.path)
        let store = WorkbenchStore(customStorageRoot: root, persistsIndex: false)
        let client = QiaoIPCClient(executableURL: helper, databaseURL: root.appendingPathComponent("fixture"))
        store.activeClient = client
        await store.refreshRun(using: client, full: true)
        #expect(store.conflictInfoByTask[7]?.status == "conflicted" && store.selectedTaskID == nil)
        await store.resolveConflict(taskID: 7, expectedAttempt: 1, agent: "claude", model: nil, reasoningEffort: nil)
        let reviewed = try #require(store.taskReviews[7])
        #expect(reviewed.conflictResolution?.resolverAgent == "claude" && reviewed.conflictResolution?.resolutionCommit == "intermediate")
        #expect(reviewed.commit == "tested" && reviewed.reviewRevision == 1)
        _ = try await client.retry(task: 7, expectedAttempt: 2)
        await store.refreshRun(using: client, full: false)
        let retry = try #require(store.taskReviews[7])
        #expect(retry.attempt == 3 && retry.conflictResolution == nil && store.conflictInfoByTask[7]?.resolutionCommit == "intermediate")
        await store.detach()
    }

    @Test @MainActor func realHelperLocksContractRejectsEditsAndRetainsMediationEvidence() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let repo = root.appendingPathComponent("repo")
        let db = root.appendingPathComponent("run.sqlite")
        let work = root.appendingPathComponent("work")
        let git = URL(fileURLWithPath: "/usr/bin/git")
        try #require(try run(git, ["init", "-q", "-b", "main", repo.path]) == 0)
        try #require(try run(git, ["-C", repo.path, "-c", "user.name=Fixture", "-c", "user.email=test@localhost",
                                  "-c", "commit.gpgSign=false", "commit", "--allow-empty", "-qm", "base"]) == 0)
        let compiled: URL
        if let path = ProcessInfo.processInfo.environment["QIAO_BIN"] {
            compiled = URL(fileURLWithPath: path)
            try #require(BackendLocator.isExecutableFile(atPath: compiled.path))
        } else {
            compiled = try #require(BackendLocator.resolve())
        }
        try FileManager.default.createSymbolicLink(at: root.appendingPathComponent("compiled-qiao"), withDestinationURL: compiled)
        let binary = root.appendingPathComponent("isolated-qiao")
        try #"""
        #!/bin/sh
        dir=${0%/*}
        export QIAO_CODEX_BIN="$dir/uninstalled" QIAO_CLAUDE_BIN="$dir/uninstalled" QIAO_AGY_BIN="$dir/uninstalled"
        unset QIAO_ON_EXTERNAL_READY
        exec "$dir/compiled-qiao" "$@"
        """#.write(to: binary, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: binary.path)
        let client = QiaoIPCClient(executableURL: binary, databaseURL: db)
        defer { Task { await client.close() } }
        let pipeline = PipelineWire(nodes: [
            .init(id: "spec", agent: "agy", instruction: "write test", role: "code", contractLockPaths: ["tests/**"],
                  lockCreatedPaths: true, verifyRedCheck: ["sh", "acceptance.sh"]),
            .init(id: "left", agent: "agy", instruction: "left", needs: ["spec"], role: "code"),
            .init(id: "right", agent: "agy", instruction: "right", needs: ["spec"], role: "code"),
            .init(id: "gate", agent: "integrator", instruction: "verify", needs: ["left", "right"])
        ])
        #expect(try await client.validate(pipeline: pipeline))
        var automatic = pipeline
        automatic.nodes[3].onConflict = .init(agent: "agy-cli", maxAttempts: 2, reasoningEffort: "high")
        #expect(try await client.validate(pipeline: automatic))
        automatic.nodes[3].onConflict?.maxAttempts = 4
        await #expect(throws: QiaoAPIError.self) { try await client.validate(pipeline: automatic) }
        let ids = try await client.submit(pipeline: pipeline, request: "test dependencies", projectPath: repo.path)
        let spec = try #require(ids["spec"]), left = try #require(ids["left"]), right = try #require(ids["right"])
        let gate = try #require(ids["gate"])
        #expect(try await client.pipelineTemplate() == pipeline)
        #expect(try await client.contractLocks().locks.isEmpty)
        #expect(try await client.conflictInfo(task: gate) == nil)
        let session = try CodingSession(binary: binary, db: db, work: work)
        defer { session.close() }
        let specClaim = try session.claim(spec, attempt: 1)
        try "test -f shared || exit 23\n".write(to: specClaim.tree.appendingPathComponent("acceptance.sh"), atomically: true, encoding: .utf8)
        #expect(try session.finish(specClaim))
        let lock = try #require(try await client.contractLocks().locks.first)
        #expect(lock.active && lock.redVerified && lock.redExitCode == 23 && lock.contractTaskID == spec)
        #expect(Set(lock.lockedPaths) == ["tests/**", "acceptance.sh"])
        let offending = try session.claim(left, attempt: 1)
        try "exit 0".write(to: offending.tree.appendingPathComponent("acceptance.sh"), atomically: true, encoding: .utf8)
        #expect(try !session.finish(offending))
        let violation = try #require(try await client.contractLocks().violations.first)
        #expect(violation.taskID == left && violation.attempt == 1 && violation.contractTaskID == spec)
        #expect(violation.paths == ["acceptance.sh"])
        #expect(try await client.status(task: left).result?.contains("contract_path_violation") == true)
        _ = try await client.retry(task: left, expectedAttempt: 1)
        for (id, number, content) in [(left, UInt32(2), "left"), (right, 1, "right")] {
            let claim = try session.claim(id, attempt: number)
            try content.write(to: claim.tree.appendingPathComponent("shared"), atomically: true, encoding: .utf8)
            #expect(try session.finish(claim))
        }
        #expect(try run(binary, ["--db", db.path, "drive", "--wait", "0", "--work-dir", work.path,
                                 "--", "./missing-green-check"]) != 0)
        let conflict = try #require(try await client.conflictInfo(task: gate))
        #expect(conflict.taskID == gate && conflict.attempt == 1 && conflict.status == "conflicted")
        #expect(conflict.conflictedPaths == ["shared"] && conflict.resolutionCommit == nil)
        await #expect(throws: QiaoAPIError.self) {
            try await client.resolveConflict(task: gate, expectedAttempt: 2, agent: "codex")
        }
        #expect(try await client.attempts(task: gate).count == 1)
        let store = WorkbenchStore(customStorageRoot: root, preview: true)
        store.activeClient = client
        await store.resolveConflict(taskID: gate, expectedAttempt: 1, agent: "codex", model: nil, reasoningEffort: "high")
        #expect(store.backendCapabilities.contains(.resolveConflict))
        #expect(store.bannerErrorMessage?.contains("CLI unavailable") == true)
        let failed = try #require(store.conflictInfoByTask[gate])
        #expect(failed.attempt == 2 && failed.status == "resolution_failed" && failed.resolverAgent == "codex")
        // A manual recovery captures a real remerge diff even when its subsequent Green command cannot start.
        try "both\n".write(to: URL(fileURLWithPath: failed.worktreePath).appendingPathComponent("shared"), atomically: true, encoding: .utf8)
        try #require(try run(git, ["-C", failed.worktreePath, "add", "--", "shared"]) == 0)
        try #require(try run(git, ["-C", failed.worktreePath, "-c", "user.name=Fixture", "-c", "user.email=test@localhost",
                                  "-c", "commit.gpgSign=false", "commit", "-qm", "resolve both sides"]) == 0)
        await #expect(throws: QiaoAPIError.self) { try await client.continueIntegration(task: gate, expectedAttempt: 2) }
        await store.refreshRun(using: client, full: true)
        let reviewed = try #require(store.failedConflictResolutions[gate])
        #expect(reviewed.status == "check_failed" && reviewed.resolutionDiffSummary?.contains("+both") == true)
        #expect(reviewed.conflictedPaths == ["shared"] && reviewed.resolutionCommit != nil)
        #expect(store.taskReviews[gate] == nil && store.snapshot?.activeReviewRevision == nil)
        #expect(store.contractLocks?.violations == [violation])
        store.resetAttachment()
        #expect(store.conflictInfoByTask.isEmpty && store.contractLocks == nil)
    }

    private func temporaryDirectory() throws -> URL {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        return root
    }

    private func run(_ binary: URL, _ args: [String]) throws -> Int32 {
        let process = Process()
        process.executableURL = binary
        process.arguments = args
        process.standardOutput = FileHandle.nullDevice
        try process.run()
        process.waitUntilExit()
        return process.terminationStatus
    }
}

/// A local MCP client edits only the temporary worktrees returned by the compiled helper.
private final class CodingSession {
    struct Claim {
        let task: Int64, attempt: UInt32, token: String, tree: URL
    }

    private let process = Process(), input = Pipe(), output = Pipe()
    private var nextID = 1

    init(binary: URL, db: URL, work: URL) throws {
        process.executableURL = binary
        process.arguments = ["--db", db.path, "mcp", "--agent", "agy", "--coding-work-dir", work.path]
        process.standardInput = input
        process.standardOutput = output
        try process.run()
        _ = try request("initialize", ["protocolVersion": "2025-11-25", "clientInfo": ["name": "test", "version": "1"], "capabilities": [:]])
        try send(["jsonrpc": "2.0", "method": "notifications/initialized"])
    }

    func claim(_ task: Int64, attempt: UInt32) throws -> Claim {
        let reply = try request("tools/call", ["name": "claim_code", "arguments": ["id": task, "attempt": attempt]])
        let data = try #require(reply["structuredContent"] as? [String: Any])
        let receipt = try #require(data["task"] as? [String: Any])
        let tree = try #require(data["worktree"] as? String), token = try #require(receipt["token"] as? String)
        return Claim(task: task, attempt: attempt, token: token, tree: URL(fileURLWithPath: tree))
    }

    func finish(_ claim: Claim) throws -> Bool {
        let reply = try request("tools/call", ["name": "finish_code", "arguments": [
            "id": claim.task, "attempt": claim.attempt, "token": claim.token, "summary": "fixture change"]])
        return reply["isError"] as? Bool != true
    }

    func close() {
        try? input.fileHandleForWriting.close()
        process.waitUntilExit()
    }

    private func send(_ frame: [String: Any]) throws {
        var data = try JSONSerialization.data(withJSONObject: frame)
        data.append(10)
        try input.fileHandleForWriting.write(contentsOf: data)
    }

    private func request(_ method: String, _ params: [String: Any]) throws -> [String: Any] {
        try send(["jsonrpc": "2.0", "id": nextID, "method": method, "params": params])
        nextID += 1
        var data = Data()
        while let byte = try output.fileHandleForReading.read(upToCount: 1)?.first, byte != 10 { data.append(byte) }
        let frame = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
        return try #require(frame["result"] as? [String: Any])
    }
}
