import Foundation
import Testing
@testable import QiaoKit

@Suite("Wave 1 radar and steering IPC")
struct Wave1RadarSteeringTests {
    private func temporaryDirectory() throws -> URL {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        return url
    }

    @Test func wireModelsMatchTheRustShapes() throws {
        let decoder = JSONDecoder()
        let report = try decoder.decode(CollisionReportWire.self, from: Data(#"""
        {"checked_at":"2026-12-02T09:40:00.123Z","parallel_tasks":[3,4,7],"unreadable_tasks":[7],"overlaps":[
          {"path":"src/中 文.swift","severity":"high","tasks":[
            {"task_id":3,"attempt":1,"agent":"codex","status":"completed","touch":"committed"},
            {"task_id":4,"attempt":2,"agent":"claude","status":"claimed","touch":"both"}]},
          {"path":"new file","severity":"warning","tasks":[
            {"task_id":3,"attempt":1,"agent":"codex","status":"completed","touch":"dirty"},
            {"task_id":4,"attempt":2,"agent":"claude","status":"claimed","touch":"dirty"}]}]}
        """#.utf8))
        #expect(report.checkedAt.hasSuffix(".123Z") && report.parallelTasks == [3, 4, 7] && report.unreadableTasks == [7])
        #expect(report.overlaps.map(\.severity) == [.high, .warning])
        #expect(report.overlaps[0].tasks.map(\.touch) == [.committed, .both])
        #expect(report.overlaps(for: 3).map(\.path) == ["src/中 文.swift", "new file"])
        #expect(report.overlaps(for: 7).isEmpty)
        let messages = try decoder.decode([GuidanceEntryWire].self, from: Data(#"""
        [{"guidance_id":4294967299,"task_id":4,"actor":"operator","content":"keep\nthis","effect_mode":"next_attempt",
          "target_attempt":null,"created_at_ms":1796184025000,"status":"pending","delivery_attempt":null,"delivered_at_ms":null,"acked_at_ms":null},
         {"guidance_id":4294967300,"task_id":4,"actor":"operator","content":"now","effect_mode":"supplement_in_flight",
          "target_attempt":2,"created_at_ms":1796184025001,"status":"delivered","delivery_attempt":2,"delivered_at_ms":1796184025100,"acked_at_ms":null},
         {"guidance_id":4294967301,"task_id":4,"actor":"operator","content":"replace","effect_mode":"hard_constraint",
          "target_attempt":3,"created_at_ms":1796184025002,"status":"acked","delivery_attempt":3,"delivered_at_ms":1796184025200,"acked_at_ms":1796184025201}]
        """#.utf8))
        #expect(messages.map(\.status) == [.pending, .delivered, .acked])
        #expect(messages.map(\.effectMode) == [.nextAttempt, .supplementInFlight, .hardConstraint])
        #expect(messages[0].id == 4_294_967_299 && messages[0].content == "keep\nthis")
        #expect(messages[0].targetAttempt == nil && messages[1].ackedAtMs == nil && messages[2].ackedAtMs == 1_796_184_025_201)
        let receipt = try decoder.decode(TakeoverReceiptWire.self, from: Data(#"""
        {"id":4,"agent":"agy-cli","role":"code","instruction":"edit","status":"queued","result":null,
         "attempt":3,"handoff_commit":null,"handoff_summary":null}
        """#.utf8))
        #expect(receipt.task.agent == "agy-cli" && receipt.attempt == 3 && receipt.handoffCommit == nil)
        let encoded = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(receipt)) as? [String: Any])
        #expect(encoded["id"] as? Int == 4 && encoded["task"] == nil && encoded["handoff_commit"] is NSNull)
    }

    @Test func capturePrefersTheRegisteredWorktreeAndFallsBackToTheNativeDirectory() throws {
        let attempts = try JSONDecoder().decode([AttemptWire].self, from: Data(#"""
        [{"number":1,"status":"failed","worktree":"/retained","native_process":{"cwd":"/launched","worker_pid":1,"native_pid":2}},
         {"number":2,"status":"failed","native_process":{"cwd":"/native","worker_pid":3,"native_pid":4}},
         {"number":3,"status":"queued"}]
        """#.utf8))
        #expect(attempts.map(\.interventionWorktreePath) == ["/retained", "/native", nil])
    }

    @Test @MainActor func realBackendReportsFileEditsWithoutAnEventAndAcceptsBothInterventions() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let repo = root.appendingPathComponent("project"), db = root.appendingPathComponent("run.sqlite")
        let work = root.appendingPathComponent("coding trees")
        try CodingTaskFixture.initializeProject(repo)
        let binary = try #require(BackendLocator.resolve(customPath: ProcessInfo.processInfo.environment["QIAO_BIN"]))
        let client = QiaoIPCClient(executableURL: binary, databaseURL: db)
        defer { Task { await client.close() } }
        let ids = try await client.submit(pipeline: .init(nodes: [
            .init(id: "left", agent: "agy", instruction: "first edit", role: "code"),
            .init(id: "right", agent: "agy", instruction: "second edit", role: "code")
        ]), request: "test parallel files", projectPath: repo.path)
        let left = try #require(ids["left"]), right = try #require(ids["right"])
        let store = WorkbenchStore(customStorageRoot: root.appendingPathComponent("library"), persistsIndex: false)
        store.activeClient = client
        store.selectedTaskID = left
        await store.refreshRun(using: client, full: true)
        #expect(store.collisionReport?.overlaps == [] && store.taskGuidance[left] == [])

        let text = "保留接口\n“shared file”"
        let sent = try #require(await store.sendGuidance(taskID: left, expectedAttempt: 1, message: text, mode: .nextTurn))
        let queued = try #require(store.taskGuidance[left]?.last)
        #expect(sent.guidanceID == queued.id && queued.status == .pending && queued.targetAttempt == 1)
        let token = try CodingTaskFixture.claimCodingTask(binary: binary, db: db, work: work, task: left)
        try CodingTaskFixture.claimCodingTask(binary: binary, db: db, work: work, task: right)
        await store.refreshRun(using: client, full: true)
        #expect(store.taskGuidance[left]?.last?.status == .acked)
        let routed = try #require(try await client.steer(task: left, message: "this attempt", expectedAttempt: 1, mode: .currentTurn))
        #expect(routed.outcome == "delivered_in_flight")
        await store.refreshRun(using: client, full: true)
        #expect(store.taskGuidance[left]?.last?.effectMode == .supplementInFlight)
        #expect(store.taskGuidance[left]?.last?.status == .pending)
        let steeringCursor = store.snapshot?.cursor
        let claim: [String: Any] = ["id": left, "attempt": 1, "token": token]
        _ = try CodingTaskFixture.call(binary: binary, db: db, work: work, tool: "code_status", arguments: claim)
        await store.refreshRun(using: client, full: false)
        #expect(store.taskGuidance[left]?.last?.status == .delivered && store.snapshot?.cursor == steeringCursor)
        var ack = claim
        ack["ack_guidance"] = [routed.guidanceID]
        _ = try CodingTaskFixture.call(binary: binary, db: db, work: work, tool: "code_status", arguments: ack)
        await store.refreshRun(using: client, full: false)
        #expect(store.taskGuidance[left]?.last?.status == .acked && store.taskGuidance[left]?.last?.ackedAtMs != nil)

        let leftTree = try #require(try await client.attempts(task: left).last?.worktree)
        let rightTree = try #require(try await client.attempts(task: right).last?.worktree)
        let inspected = try #require(store.liveTaskWork[left])
        #expect(inspected.worktreeExists && inspected.attempt == 1 && inspected.worktreePath == leftTree)
        let path = "共享 file.txt"
        let leftFile = URL(fileURLWithPath: leftTree).appendingPathComponent(path)
        try Data("left side".utf8).write(to: leftFile)
        try Data("right side".utf8).write(to: URL(fileURLWithPath: rightTree).appendingPathComponent(path))
        let before = store.collisionReport?.checkedAt
        store.nextCollisionCheck = .now.advanced(by: .seconds(30))
        _ = try await client.steer(task: right, message: "keep tests", expectedAttempt: 1)
        await store.refreshRun(using: client, full: false)
        #expect(store.collisionReport?.checkedAt == before)
        let cursor = store.snapshot?.cursor
        store.nextCollisionCheck = nil
        await store.refreshRun(using: client, full: false)
        let overlap = try #require(store.collisionReport?.overlaps.first)
        #expect(store.snapshot?.cursor == cursor && overlap.path == path && overlap.severity == .warning)
        #expect(Set(overlap.tasks.map(\.taskID)) == Set([left, right]) && overlap.tasks.allSatisfy { $0.touch == .dirty })

        let invalidated = try #require(await store.sendGuidance(taskID: left, expectedAttempt: 1,
            message: "重新检查接口", mode: .currentTurn, invalidateInFlight: true))
        let constraint = try #require(store.taskGuidance[left]?.last)
        #expect(invalidated.outcome == "queued_for_next_attempt")
        #expect(invalidated.inputVersion > sent.inputVersion)
        #expect(constraint.id == invalidated.guidanceID && constraint.effectMode == .hardConstraint)
        #expect(constraint.status == .pending && constraint.targetAttempt == 2)

        // No driver configuration exists in this fixture. A successful mutation still
        // returns its receipt if the separate resume operation fails.
        let handoff = try #require(await store.takeoverTask(taskID: left, expectedAttempt: 1, to: "claude",
                                                           reason: "finish tests", preserveWorktree: true))
        #expect(handoff.task.agent == "claude" && handoff.task.status == "queued" && handoff.attempt == 2)
        #expect(handoff.handoffCommit?.isEmpty == false && handoff.handoffSummary?.contains("finish tests") == true)
        #expect(try String(contentsOf: leftFile, encoding: .utf8) == "left side")
        #expect(store.bannerErrorMessage?.contains("任务已转交") == true && store.bannerErrorMessage?.contains("「启动」") == true)
        let stale = await store.takeoverTask(taskID: left, expectedAttempt: 1, to: "codex")
        #expect(stale == nil && store.bannerErrorMessage?.contains("stale attempt") == true)
        #expect(store.backendCapabilities.contains(.takeover))

        // A saved driver can resume both interventions. The native branch waits for
        // an explicit model choice throughout; only the external fixture edits files.
        let policy = try await client.setModelPolicy(requireChoice: true)
        try #require(policy.awaiting.contains { $0.taskID == left })
        _ = try await client.start(projectPath: repo.path, workDirPath: work.path, check: [])
        func cancelDriver() async throws {
            _ = try await client.cancel()
            let deadline = ContinuousClock.now + .seconds(5)
            let busy = ["starting", "running", "stopping"]
            var state = try await client.driver().state
            while busy.contains(state), ContinuousClock.now < deadline {
                try await Task.sleep(for: .milliseconds(50))
                state = try await client.driver().state
            }
            try #require(!busy.contains(state))
        }
        do {
            let continued = try #require(await store.takeoverTask(taskID: left, expectedAttempt: 2, to: "codex", preserveWorktree: true))
            #expect(continued.attempt == 3 && continued.handoffCommit == handoff.handoffCommit)
            #expect(store.modelPolicy?.awaiting.contains { $0.taskID == left } == true && store.bannerErrorMessage == nil)
            let patch = try #require(await store.submitHumanPatch(taskID: right, expectedAttempt: 1, summary: "manual fix"))
            #expect(patch.actor == "human" && patch.attempt == 1 && patch.task.id == right && patch.task.status == "completed")
            #expect(patch.task.result?.contains(patch.commit) == true && patch.task.result?.contains("manual fix") == true)
            #expect(store.bannerErrorMessage == nil)
            #expect(try await client.status(task: right).status == "completed")
        } catch {
            try? await cancelDriver()
            throw error
        }
        try await cancelDriver()
        #expect(store.collisionReport != nil && store.taskGuidance[left]?.isEmpty == false)
        store.resetAttachment()
        #expect(store.collisionReport == nil && store.taskGuidance.isEmpty)
    }

    @Test @MainActor func patchingTheLastTaskFinishesWithoutAResumeError() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let repo = root.appendingPathComponent("project"), db = root.appendingPathComponent("run.sqlite")
        try CodingTaskFixture.initializeProject(repo)
        let binary = try #require(BackendLocator.resolve(customPath: ProcessInfo.processInfo.environment["QIAO_BIN"]))
        let client = QiaoIPCClient(executableURL: binary, databaseURL: db)
        defer { Task { await client.close() } }
        let ids = try await client.submit(pipeline: .init(nodes: [
            .init(id: "edit", agent: "agy", instruction: "edit", role: "code")
        ]), request: "one patch", projectPath: repo.path)
        let id = try #require(ids["edit"])
        try CodingTaskFixture.claimCodingTask(binary: binary, db: db, work: root.appendingPathComponent("work"), task: id)
        let path = try #require(try await client.attempts(task: id).last?.interventionWorktreePath)
        try Data("done".utf8).write(to: URL(fileURLWithPath: path).appendingPathComponent("result"))
        let store = WorkbenchStore(preview: true, persistsIndex: false)
        store.activeClient = client
        let patch = try #require(await store.submitHumanPatch(taskID: id, expectedAttempt: 1))
        #expect(patch.task.status == "completed" && store.snapshot?.status == "completed")
        #expect(store.collisionReport == nil && store.bannerErrorMessage == nil)
    }

    @Test @MainActor func unavailableOperationsAreSilentAndNeverWakeTheDriver() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let trace = root.appendingPathComponent("requests")
        let binary = try recordingHelper(in: root)
        let client = QiaoIPCClient(executableURL: binary, databaseURL: trace)
        defer { Task { await client.close() } }
        let store = WorkbenchStore(preview: true, persistsIndex: false)
        store.activeClient = client
        for _ in 0..<2 {
            let guidance = await store.sendGuidance(taskID: 1, expectedAttempt: 2, message: "go", mode: .currentTurn,
                                                   invalidateInFlight: true)
            let takeover = await store.takeoverTask(taskID: 1, expectedAttempt: 2, to: "agy-cli", model: "m", effort: "high",
                                                   reason: "handoff", preserveWorktree: true, forceStop: true)
            let patch = await store.submitHumanPatch(taskID: 1, expectedAttempt: 2)
            #expect(guidance == nil && takeover == nil && patch == nil && store.bannerErrorMessage == nil)
        }
        store.selectedTaskID = 1
        await store.refreshRun(using: client, full: true)
        await store.refreshRun(using: client, full: true)
        #expect(store.backendCapabilities.isDisjoint(with: [.guidance, .steer, .takeover, .humanPatch, .collisions]))
        #expect(store.backendCapabilities.contains(.persistentGuidance))
        #expect(store.collisionReport == nil && store.bannerErrorMessage == nil)
        #expect(try await client.collisions() == nil && store.taskGuidance.isEmpty)
        #expect(try await client.guidance(task: 1) == nil)
        let persistent = await store.sendGuidance(taskID: 1, text: "persistent")
        #expect(persistent?.outcome == "queued_for_next_attempt")
        let frames = try recordedRequests(trace)
        func requests(_ op: String) -> [NSDictionary] { frames.filter { $0["op"] as? String == op } }
        #expect(requests("steer") == [["op":"steer", "task":1, "expected_attempt":2, "message":"go",
                                        "mode":"current_turn", "invalidate_in_flight":true] as NSDictionary])
        #expect(requests("takeover") == [["op":"takeover", "task":1, "expected_attempt":2, "to":"agy-cli",
                                          "model":"m", "effort":"high", "reason":"handoff", "preserve_worktree":true,
                                          "force_stop":true] as NSDictionary])
        #expect(requests("human_patch") == [["op":"human_patch", "task":1, "expected_attempt":2] as NSDictionary])
        #expect(requests("guidance") == [["op":"guidance", "task":1], ["op":"guidance", "task":1, "text":"persistent"]])
        #expect(requests("collisions").count == 1 && requests("resume").isEmpty)
        store.resetAttachment()
        #expect(store.taskGuidance.isEmpty && store.collisionReport == nil)
    }

    @Test @MainActor func driverResumesOnceAfterEachAcceptedChange() async throws {
        let root = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let trace = root.appendingPathComponent("accept-mutations")
        let client = QiaoIPCClient(executableURL: try recordingHelper(in: root), databaseURL: trace)
        defer { Task { await client.close() } }
        let store = WorkbenchStore(preview: true, persistsIndex: false)
        store.activeClient = client
        store.selectedTaskID = 1
        await store.refreshRun(using: client, full: true)
        #expect(store.backendCapabilities.isDisjoint(with: [.guidance, .persistentGuidance, .steer, .collisions]))
        #expect(store.backendCapabilities.isSuperset(of: [.takeover, .humanPatch]) && store.bannerErrorMessage == nil)
        let handoff = await store.takeoverTask(taskID: 1, expectedAttempt: 2, to: "claude")
        let patch = await store.submitHumanPatch(taskID: 2, expectedAttempt: 1, summary: "manual")
        #expect(handoff?.attempt == 3 && patch?.actor == "human" && store.bannerErrorMessage == nil)
        let operations = try recordedRequests(trace).compactMap { $0["op"] as? String }
        #expect(operations.filter { ["takeover", "human_patch", "resume"].contains($0) } == ["takeover", "resume", "human_patch", "resume"])
    }

    private func recordedRequests(_ trace: URL) throws -> [NSDictionary] {
        try String(contentsOf: trace, encoding: .utf8).split(separator: "\n").map {
            try #require(JSONSerialization.jsonObject(with: Data($0.utf8)) as? NSDictionary)
        }
    }

    private func recordingHelper(in root: URL) throws -> URL {
        let binary = root.appendingPathComponent("api-fixture")
        try Self.recordingAPI.write(to: binary, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: binary.path)
        return binary
    }

    private static let recordingAPI = #"""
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
        my @tasks = map { +{id=>$_,agent=>'agy',role=>'code',instruction=>'edit',status=>'claimed'} } (1,2);
        my %results = (snapshot=>{tasks=>\@tasks,edges=>[],status=>'running',cursor=>0},
                       driver=>{state=>'idle',log=>''}, run_config=>undef, inventory=>{agents=>[]},
                       model_policy=>{require_choice=>JSON::PP::false,awaiting=>[]}, sessions=>[],
                       usage=>{agents=>[]}, attempts=>[{number=>2,status=>'claimed'}]);
        my $accepts_mutations = $ARGV[1] =~ /accept-mutations$/;
        if ($accepts_mutations) {
            $results{takeover} = {%{$tasks[0]},agent=>'claude',status=>'queued',attempt=>3,handoff_commit=>undef,handoff_summary=>undef};
            $results{human_patch} = {%{$tasks[1]},status=>'completed',attempt=>1,actor=>'human',commit=>'abc'};
            $results{resume} = {state=>'running',log=>''};
        }
        my $reply = {v=>1,id=>$frame->{id}};
        if ($op eq 'guidance' && exists $r->{text} && !$accepts_mutations) {
            $reply->{result} = {task_id=>1,guidance_id=>1,input_version=>1,outcome=>'queued_for_next_attempt'};
        } elsif (exists $results{$op}) {
            $reply->{result} = $results{$op};
        } else {
            my $quote = chr(96);
            my $message = $op eq 'guidance' ? "missing field ${quote}text${quote}" : "unknown variant ${quote}$op${quote}";
            if ($accepts_mutations) {
                my $variants = join(', ', map { $quote . $_ . $quote } sort keys %results);
                $message = "unknown variant ${quote}$op${quote}, expected one of $variants";
            }
            $reply->{error} = {code=>'invalid_request',message=>$message};
        }
        print encode_json($reply), "\n";
    }
    """#
}
