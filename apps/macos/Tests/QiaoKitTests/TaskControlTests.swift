import Foundation
import Testing
@testable import QiaoKit

@Suite("Desktop conflict and single-task controls")
struct TaskControlTests {
    private func temporaryDirectory() throws -> URL {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        return url
    }

    @Test func statusSnapshotAndAttemptHistoryDecodeConflictAndOlderFailures() throws {
        let conflict = #"""
        {"conflicted_files":["src/a file.rs","中.swift"],"worktree":"/work/3-integration-1",
         "summary":"2 unmerged paths\n@@@ -4,2 -5,1 +4,5 @@@","parent_commits":["left","right"],"merge_bases":["base"]}
        """#
        let failed = #"{"id":3,"agent":"integrator","instruction":"merge","status":"failed","conflict":\#(conflict)}"#
        let decoder = JSONDecoder()
        let status = try decoder.decode(TaskWire.self, from: Data(failed.utf8))
        let snapshot = try decoder.decode(SnapshotWire.self, from: Data(
            #"{"tasks":[\#(failed)],"edges":[],"status":"failed","cursor":15}"#.utf8))
        let attempts = try decoder.decode([AttemptWire].self, from: Data(
            #"[{"number":1,"status":"failed","conflict":\#(conflict)},{"number":2,"status":"queued"}]"#.utf8))
        let metadata = try #require(status.conflict)
        #expect(snapshot.tasks.first?.conflict == metadata && attempts.first?.conflict == metadata)
        #expect(metadata.conflictedFiles == ["src/a file.rs", "中.swift"])
        #expect(metadata.worktree == "/work/3-integration-1" && metadata.summary.contains("\n@@@"))
        #expect(metadata.parentCommits == ["left", "right"] && metadata.mergeBases == ["base"])
        #expect(attempts.last?.conflict == nil)
        let old = try decoder.decode(TaskWire.self, from: Data(
            #"{"id":3,"agent":"integrator","instruction":"merge","status":"failed","result":"old error"}"#.utf8))
        #expect(old.conflict == nil && old.result == "old error")
    }

    @Test @MainActor func ipcUsesExactTaskAttemptsAndResumesConfiguredConflictRuns() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let helper = root.appendingPathComponent("fixture")
        let trace = root.appendingPathComponent("requests")
        // Record the real client's NDJSON frames. The fixture has no model or Git side effects.
        try #"""
        #!/usr/bin/perl
        use strict;
        use JSON::PP;
        $| = 1;
        while (my $line = <STDIN>) {
            my $frame = decode_json($line);
            my $r = $frame->{request};
            open(my $trace, '>>', $ARGV[1]) or die $!;
            print $trace encode_json($r), "\n";
            close($trace);
            my $op = $r->{op};
            my $result = {id=>3,agent=>'integrator',instruction=>'merge',status=>'completed'};
            if ($op eq 'run_config') { $result = {work_dir=>'/fixture',check=>['true']}; }
            if ($op eq 'resume' || $op eq 'driver') { $result = {state=>'idle',log=>''}; }
            if ($op eq 'snapshot') { $result = {tasks=>[],edges=>[],cursor=>0,status=>'completed'}; }
            if ($op eq 'sessions') { $result = []; }
            if ($op eq 'model_policy') { $result = {require_choice=>JSON::PP::false,awaiting=>[]}; }
            if ($op eq 'inventory' || $op eq 'usage') { $result = {agents=>[]}; }
            if ($op eq 'guidance') { $result = {task_id=>$r->{task},guidance_id=>11,input_version=>2,outcome=>'queued_for_next_attempt'}; }
            if ($op eq 'reclaim') { $result = {task=>{id=>8,attempt=>4,token=>'fixture'},worktree=>'/work/kept'}; }
            print encode_json({v=>1,id=>$frame->{id},result=>$result}), "\n";
        }
        """#.write(to: helper, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: helper.path)
        let client = QiaoIPCClient(executableURL: helper, databaseURL: trace)
        let store = WorkbenchStore(preview: true, persistsIndex: false)
        store.activeClient = client
        await store.resolveConflict(taskID: 3, expectedAttempt: 2, agent: "claude", model: "fixture-model", reasoningEffort: "high")
        await store.continueIntegration(taskID: 3, expectedAttempt: 3)
        _ = try await client.resolveConflict(task: 3, expectedAttempt: 4, agent: "codex")
        let receipt = try await client.guidance(task: 8, text: "quote \"a\"\nnext")
        #expect(receipt.taskID == 8 && receipt.outcome == "queued_for_next_attempt")
        #expect(receipt.guidanceID == 11 && receipt.inputVersion == 2)
        _ = try await client.cancelTask(task: 8)
        _ = try await client.retry(task: 8, expectedAttempt: 3, feedback: "once")
        _ = try await client.retry(task: 8, expectedAttempt: 4)
        let reclaimed = try await client.reclaim(task: 8, expectedAttempt: 3)
        #expect(reclaimed.task.attempt == 4 && reclaimed.worktree == "/work/kept")
        _ = try await client.status(task: 8)
        await client.close()
        let requests = try String(contentsOf: trace, encoding: .utf8).split(separator: "\n").map {
            try #require(JSONSerialization.jsonObject(with: Data($0.utf8)) as? NSDictionary)
        }
        let controlOps = ["resolve_conflict", "resume", "continue_integration", "guidance", "cancel_task", "retry", "reclaim", "status"]
        let controls = requests.filter { controlOps.contains($0["op"] as? String ?? "") }
        let expected: [NSDictionary] = [
            ["op":"resolve_conflict", "task":3, "expected_attempt":2, "agent":"claude", "model":"fixture-model", "reasoning_effort":"high"],
            ["op":"resume"], ["op":"continue_integration", "task":3, "expected_attempt":3], ["op":"resume"],
            ["op":"resolve_conflict", "task":3, "expected_attempt":4, "agent":"codex"],
            ["op":"guidance", "task":8, "text":"quote \"a\"\nnext"], ["op":"cancel_task", "task":8],
            ["op":"retry", "task":8, "expected_attempt":3, "abandon_claim":false, "default_model":false, "feedback":"once"],
            ["op":"retry", "task":8, "expected_attempt":4, "abandon_claim":false, "default_model":false],
            ["op":"reclaim", "task":8, "expected_attempt":3, "keep_worktree":true], ["op":"status", "task":8]
        ]
        #expect(controls == expected)
    }

    @Test func realExternalClaimKeepsEditsAndOnlyTheSelectedTaskStops() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let binary = try #require(BackendLocator.resolve())
        let project = root.appendingPathComponent("project")
        let db = root.appendingPathComponent("run.sqlite")
        let work = root.appendingPathComponent("work")
        try CodingTaskFixture.initializeProject(project)

        let client = QiaoIPCClient(executableURL: binary, databaseURL: db)
        defer { Task { await client.close() } }
        let ids = try await client.submit(pipeline: .init(nodes: [
            .init(id: "edit", agent: "agy", instruction: "edit", role: "code"),
            .init(id: "other", agent: "agy", instruction: "other", role: "report")
        ]), request: "fixture", projectPath: project.path)
        let id = try #require(ids["edit"])
        let other = try #require(ids["other"])
        let receipt = try await client.guidance(task: id, text: "keep the existing edits")
        #expect(receipt.outcome == "queued_for_next_attempt")
        try CodingTaskFixture.claimCodingTask(binary: binary, db: db, work: work, task: id)
        let attempt = try #require(try await client.attempts(task: id).last)
        let path = try #require(attempt.worktree)
        let edit = URL(fileURLWithPath: path).appendingPathComponent("partial.txt")
        try Data("saved work".utf8).write(to: edit)
        let newClaim = try await client.reclaim(task: id, expectedAttempt: attempt.number)
        #expect(newClaim.worktree == path && newClaim.task.attempt == 2)
        #expect(newClaim.task.instruction?.contains("keep the existing edits") == true)
        #expect(try String(contentsOf: edit, encoding: .utf8) == "saved work")
        await #expect(throws: QiaoAPIError.self) { try await client.reclaim(task: id, expectedAttempt: attempt.number) }
        let cancelled = try await client.cancelTask(task: id)
        #expect(cancelled.id == id && cancelled.status == "failed")
        #expect(try await client.status(task: other).status == "queued")
        #expect(try await client.retry(task: id, expectedAttempt: 2, feedback: "use smaller steps").status == "queued")
        #expect(try await client.attempts(task: id).last?.number == 3)
    }

    @Test @MainActor func cancelledWorktreeSurvivesPreviewAndIsRemovedOnlyAfterConfirming() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let project = root.appendingPathComponent("repo")
        try CodingTaskFixture.initializeProject(project)
        let store = WorkbenchStore(customStorageRoot: root.appendingPathComponent("library"))
        let paths = try store.allocateManagedRunPaths()
        let db = URL(fileURLWithPath: paths.dbPath), work = URL(fileURLWithPath: paths.workDirPath)
        let binary = try #require(BackendLocator.resolve())
        let client = QiaoIPCClient(executableURL: binary, databaseURL: db)
        defer { Task { await client.close() } }
        let ids = try await client.submit(pipeline: .init(nodes: [.init(id: "code", agent: "agy", instruction: "code", role: "code")]),
                                          request: "fixture", projectPath: project.path)
        let id = try #require(ids["code"])
        try CodingTaskFixture.claimCodingTask(binary: binary, db: db, work: work, task: id)
        let active = try await client.cleanup(dryRun: true)
        #expect(active.skippedActiveRuns == [ProjectRunsScanner.canonicalPath(db.path)] && active.plannedWorktrees.isEmpty)
        let path = try #require(try await client.attempts(task: id).last?.worktree)
        _ = try await client.cancelTask(task: id)
        _ = try await client.cancel()
        let preview = try await store.previewStorageCleanup()
        let candidate = try #require(preview.candidates.first)
        #expect(candidate.report.plannedWorktrees == [path] && candidate.report.removedWorktrees.isEmpty)
        #expect(FileManager.default.fileExists(atPath: path))
        let result = try await store.applyStorageCleanup(preview)
        #expect(result.worktrees == 1 && result.reclaimedBytes == candidate.report.plannedBytes && result.errors.isEmpty)
        #expect(!FileManager.default.fileExists(atPath: path))
        #expect(FileManager.default.fileExists(atPath: project.appendingPathComponent(".git").path))
        #expect(try await client.snapshot().status == "cancelled")
    }
}

enum CodingTaskFixture {
    static func initializeProject(_ project: URL) throws {
        for args in [["init", "-q", project.path],
                     ["-C", project.path, "-c", "user.name=Fixture", "-c", "user.email=fixture@example.com",
                      "-c", "commit.gpgsign=false", "commit", "-qm", "base", "--allow-empty"]] {
            let git = Process()
            git.executableURL = URL(fileURLWithPath: "/usr/bin/git")
            git.arguments = args
            try git.run()
            git.waitUntilExit()
            try #require(git.terminationStatus == 0)
        }
    }

    @discardableResult
    static func claimCodingTask(binary: URL, db: URL, work: URL, task: Int64) throws -> String {
        let result = try call(binary: binary, db: db, work: work, tool: "claim_code", arguments: ["id": task, "attempt": 1])
        let claim = try #require(result["task"] as? [String: Any])
        return try #require(claim["token"] as? String)
    }

    static func call(binary: URL, db: URL, work: URL? = nil, tool: String, arguments: [String: Any]) throws -> [String: Any] {
        let process = Process(), input = Pipe(), output = Pipe()
        process.executableURL = binary
        process.arguments = ["--db", db.path, "mcp", "--agent", "agy"] + (work.map { ["--coding-work-dir", $0.path] } ?? [])
        process.standardInput = input
        process.standardOutput = output
        try process.run()
        defer {
            try? input.fileHandleForWriting.close()
            process.waitUntilExit()
        }
        func send(_ value: [String: Any]) throws {
            var data = try JSONSerialization.data(withJSONObject: value)
            data.append(10)
            try input.fileHandleForWriting.write(contentsOf: data)
        }
        func response() throws -> [String: Any] {
            var data = Data()
            while let byte = try output.fileHandleForReading.read(upToCount: 1)?.first, byte != 10 { data.append(byte) }
            let frame = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
            return try #require(frame["result"] as? [String: Any])
        }
        try send(["jsonrpc":"2.0", "id":1, "method":"initialize", "params":[
            "protocolVersion":"2025-11-25", "clientInfo":["name":"desktop-test","version":"1"], "capabilities":[:]]])
        _ = try response()
        try send(["jsonrpc":"2.0", "method":"notifications/initialized"])
        try send(["jsonrpc":"2.0", "id":2, "method":"tools/call", "params":[
            "name":tool, "arguments":arguments]])
        let reply = try response()
        try #require(reply["isError"] as? Bool != true)
        return try #require(reply["structuredContent"] as? [String: Any])
    }
}
