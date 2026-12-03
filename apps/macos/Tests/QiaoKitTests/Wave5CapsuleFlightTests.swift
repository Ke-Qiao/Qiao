import Foundation
import Testing
@testable import QiaoKit

@Suite("Wave 5 session handoff and flight recorder IPC")
struct Wave5CapsuleFlightTests {
    let fm = FileManager.default

    private func directory() throws -> URL {
        let root = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try fm.createDirectory(at: root, withIntermediateDirectories: true)
        return root
    }

    private func execute(_ path: String, _ arguments: [String], in root: URL) throws {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: path)
        process.currentDirectoryURL = root
        process.arguments = arguments
        process.standardOutput = FileHandle.nullDevice
        try process.run()
        process.waitUntilExit()
        try #require(process.terminationStatus == 0)
    }

    @Test func discoversAndDistillsAllThreeLocalFormats() async throws {
        let root = try directory()
        defer { try? fm.removeItem(at: root) }
        let codex = root.appendingPathComponent("codex"), agy = root.appendingPathComponent("agy")
        let claude = root.appendingPathComponent("claude")
        let project = "/Users/demo/Wave5"
        let conversations = claude.appendingPathComponent("projects/demo")
        for folder in [codex, agy, conversations] { try fm.createDirectory(at: folder, withIntermediateDirectories: true) }
        let transcript = codex.appendingPathComponent("thread.jsonl")
        let recent = #"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Decision: edit src/parser.rs\nMust preserve UTF-8.\nWho reviews? Bearer codex-secret"}]}}"#
        let early = #"{"type":"event_msg","payload":{"type":"user_message","message":"Old text outside the tail"}}"#
        let bytes = Data((early + "\n" + String(repeating: "x", count: 70_000) + "\n" + recent + "\n").utf8)
        try bytes.write(to: transcript)
        let path = transcript.path.replacingOccurrences(of: "'", with: "''")
        try execute("/usr/bin/sqlite3", [codex.appendingPathComponent("state_5.sqlite").path, """
            CREATE TABLE threads(id TEXT,cwd TEXT,title TEXT,updated_at INTEGER,archived INTEGER,source TEXT,rollout_path TEXT);
            INSERT INTO threads VALUES('c','\(project)','Repair sk-title-secret',100,0,'cli','\(path)');
            """], in: root)
        try execute("/usr/bin/sqlite3", [agy.appendingPathComponent("conversation_summaries.db").path, """
            CREATE TABLE conversation_summaries(conversation_id,title,preview,last_modified_time,workspace_uris,status,nesting_depth,killed);
            INSERT INTO conversation_summaries VALUES('a','AGY title','必须检查 src/main.rs。 PASSWORD=agy-secret','2026-01-01T12:00:00Z','["file://\(project)"]','idle',0,0);
            """], in: root)
        let claudeLine = #"{"type":"user","sessionId":"s","cwd":"/Users/demo/Wave5","message":{"content":"Review schema"}}"#
        let claudeReply = #"{"type":"assistant","message":{"content":[{"type":"tool_use","input":{"text":"private-tool-input"}},{"type":"text","text":"Agreed to keep docs/api.md\nCan we ship?\nAPI_KEY=\"quoted secret\""}]}}"#
        try Data((claudeLine + "\n" + claudeReply).utf8).write(to: conversations.appendingPathComponent("s.jsonl"))

        let projects = await ExternalAgentDiscovery.scan(roots: .init(codexDirectory: codex, claudeDirectory: claude,
                                                                      antigravityDirectory: agy, requireDirectoryExists: false))
        let sessions = try #require(projects.first?.sessions)
        #expect(Set(sessions.map(\.agent)) == Set(["agy", "codex", "claude"]))
        for session in sessions {
            let draft = await SessionDistiller.distill(session)
            let json = String(decoding: try JSONEncoder().encode(draft), as: UTF8.self)
            for secret in ["codex-secret", "title-secret", "quoted secret", "agy-secret", "private-tool-input", "Old text outside"] {
                #expect(!json.contains(secret))
            }
            #expect(json.contains("[REDACTED]"))
            #expect(!draft.referencedFiles.isEmpty)
            if session.agent == "codex" {
                #expect(draft.decisions == ["Decision: edit src/parser.rs"])
                #expect(draft.constraints == ["Must preserve UTF-8."])
            }
            if session.agent == "claude" { #expect(draft.openQuestions.contains("Can we ship?")) }
        }
        #expect(try Data(contentsOf: transcript) == bytes)
    }

    @Test func missingTranscriptsUseRedactedMetadataAndRejectOutsidePaths() async throws {
        let root = try directory()
        defer { try? fm.removeItem(at: root) }
        let session = ExternalAgentSession(id: "qsvc_sessionsecret", agent: "codex", title: "ghp_title_secret",
                                          projectPath: root.path, updatedAt: Date(), transcriptURL: root.appendingPathComponent("missing.jsonl"))
        let draft = await SessionDistiller.distill(session)
        #expect(draft.distilledSummary == draft.sourceTitle)
        #expect(draft.sourceTitle == "[REDACTED]" && draft.sourceSessionID == "[REDACTED]")
        #expect(!fm.fileExists(atPath: root.appendingPathComponent("missing.jsonl").path))
        #expect(SessionDistiller.transcript(at: root.deletingLastPathComponent().appendingPathComponent("other.jsonl").path, under: root) == nil)
        let privateKey = "-----BEGIN PRIVATE KEY-----\nshould never appear\n-----END PRIVATE KEY-----"
        #expect(SessionDistiller.redact(privateKey) == "[REDACTED]")
        #expect(SessionDistiller.redact("--api-key 'space separated secret'") == "[REDACTED]")
        #expect(SessionDistiller.redact("PASSWORD=\"partial quoted secret") == "[REDACTED]")
    }

    @Test func capsuleDefaultsAndArchiveReviewSchema() throws {
        let capsule = #"{"source_agent":"agy","source_session_id":"s","source_title":"Title","distilled_summary":"Summary"}"#
        let decoder = JSONDecoder()
        let draft = try decoder.decode(ContextCapsuleWire.self, from: Data(capsule.utf8))
        #expect(draft.decisions.isEmpty && draft.constraints.isEmpty && draft.referencedFiles.isEmpty && draft.openQuestions.isEmpty)
        let envelope = #"""
        {"format":"qiaorun.v1","sha256":"fixture","payload":{
          "metadata":{"request_summary":"Archive"},
          "snapshot":{"tasks":[{"id":7,"agent":"codex","status":"completed","instruction":"Work","result":"Done"}],"edges":[],"cursor":4,"status":"completed"},
          "timeline":{"run_started_at":null,"run_ended_at":null,"total_duration_ms":0,"critical_path_task_ids":[7],"bottleneck_task_id":null,"spans":[]},
          "usage":{"agents":[]},"events":[],
          "reviews":[{"task_id":7,"attempt":2,"commit":"abc","diff":"+done","omitted_files":1,"check_log":"OK","log_truncated":true,"unavailable":["missing first check"]}],
          "approval":{"task_id":7,"commit":"abc","review_revision":2,"mode":"branch","target_branch":"work","delivered_commit":"def"}}}
        """#
        let bundle = try decoder.decode(QiaoRunBundleWire.self, from: Data(envelope.utf8))
        #expect(bundle.payload.snapshot.tasks.first?.result == "Done")
        #expect(bundle.payload.reviews.first?.attempt == 2 && bundle.payload.reviews.first?.logTruncated == true)
        #expect(bundle.payload.approval?.reviewRevision == 2 && bundle.payload.approval?.targetBranch == "work")
        #expect(bundle.payload.timeline.runStartedAt == nil)
    }

    @Test func unknownOperationsDowngradeIndividuallyAndLegacySubmitKeepsTheHandoff() async throws {
        let root = try directory()
        defer { try? fm.removeItem(at: root) }
        let helper = root.appendingPathComponent("legacy"), db = root.appendingPathComponent("probe")
        let script = #"""
        #!/usr/bin/perl
        use JSON::PP;
        use IO::Handle;
        $| = 1;
        open(my $log, '>', "$ARGV[1].requests") or die $!;
        $log->autoflush(1);
        while (<STDIN>) {
            my $envelope = decode_json($_);
            my $r = $envelope->{request};
            print $log encode_json($r), "\n";
            my %reply = (v => 1, id => $envelope->{id});
            if ($r->{op} eq 'analytics' && $r->{project} eq 'broken') {
                $reply{error} = { code => 'operation_failed', message => 'invalid library' };
            } elsif ($r->{op} eq 'submit_auto' && $r->{request} eq 'Unknown operation') {
                $reply{error} = { code => 'invalid_request', message => 'unknown variant submit_auto' };
            } elsif ($r->{op} =~ /^submit/) {
                my ($field) = grep { exists $r->{$_} } qw(context_capsule disable_playbook dispatch);
                if ($field) {
                    $reply{error} = { code => 'invalid_request', message => 'unknown field ' . chr(96) . $field . chr(96) };
                } else { $reply{result} = {task => 1}; }
            } else {
                $reply{error} = { code => 'invalid_request', message => "unknown variant $r->{op}" };
            }
            print encode_json(\%reply), "\n";
        }
        """#
        try Data(script.utf8).write(to: helper)
        try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: helper.path)
        let client = QiaoIPCClient(executableURL: helper, databaseURL: db)
        defer { Task { await client.close() } }
        await #expect(throws: QiaoAPIError(code: "operation_failed", message: "invalid library")) {
            try await client.analytics(project: "broken", library: root.path)
        }
        #expect(await client.supports(.analytics))
        #expect(try await client.contextCapsule() == nil)
        #expect(try await client.playbookRead(project: root.path) == nil)
        #expect(try await client.playbookDistill(project: root.path, library: root.path) == nil)
        #expect(try await client.timeline() == nil)
        #expect(try await client.timeline() == nil)
        #expect(try await client.analytics(project: root.path, library: root.path) == nil)
        #expect(try await client.exportBundle(out: db) == nil)
        #expect(try await client.inspectBundle(file: db) == nil)
        for capability: BackendCapability in [.contextCapsule, .playbookRead, .playbookDistill, .timeline, .analytics, .exportBundle, .inspectBundle] {
            #expect(await !client.supports(capability))
        }
        let draft = ContextCapsuleWire(sourceAgent: "agy", sourceSessionID: "s", sourceTitle: "t",
                                       distilledSummary: "Carry this decision. Bearer legacy-secret", constraints: ["Keep order"])
        let limit = DispatchWire(agents: ["claude"], maxTasks: 1)
        for goal in ["Unknown field", "Unknown operation"] {
            await #expect(throws: QiaoAPIError(code: "unsupported_dispatch", message: "请更新 Qiao 后端，以使用所选的助手和子任务上限。")) {
                try await client.submitAuto(request: goal, projectPath: root.path, dispatch: limit)
            }
        }
        #expect(try await client.submitAuto(request: "Go", projectPath: nil, contextCapsule: draft, disablePlaybook: true) == ["task": 1])
        await client.close()
        let log = try String(contentsOf: db.appendingPathExtension("requests"), encoding: .utf8)
        let frames = try log.split(separator: "\n").map { try #require(try JSONSerialization.jsonObject(with: Data($0.utf8)) as? [String: Any]) }
        #expect(frames.filter { $0["op"] as? String == "timeline" }.count == 1)
        let last = try #require(frames.last)
        #expect(last["context_capsule"] == nil && last["disable_playbook"] == nil && last["dispatch"] == nil)
        let request = try #require(last["request"] as? String)
        #expect(request.contains("Carry this decision") && request.contains("Keep order") && !request.contains("legacy-secret"))
    }

    @Test @MainActor func realHelperSubmitsBothModesAndReplaysAfterSourceRemoval() async throws {
        let root = try directory()
        defer { try? fm.removeItem(at: root) }
        let repo = root.appendingPathComponent("repo")
        try fm.createDirectory(at: repo, withIntermediateDirectories: true)
        try execute("/usr/bin/git", ["init", "-q", "-b", "main"], in: repo)
        try execute("/usr/bin/git", ["-c", "user.email=test@localhost", "-c", "user.name=Test", "-c", "commit.gpgSign=false",
                                     "commit", "-qm", "base", "--allow-empty"], in: repo)
        let binary = try #require(BackendLocator.resolve(customPath: ProcessInfo.processInfo.environment["QIAO_BIN"]))
        let preferences = try #require(UserDefaults(suiteName: UUID().uuidString))
        preferences.set(binary.path, forKey: BackendLocator.userDefaultsKey)
        let store = WorkbenchStore(customStorageRoot: root.appendingPathComponent("Qiao"), persistsIndex: false, preferences: preferences)
        let missing = try #require(try await store.projectPlaybook(repo.path))
        #expect(missing.markdown == nil)
        let book = URL(fileURLWithPath: missing.path)
        try fm.createDirectory(at: book.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("# Project Playbook\n- Handwritten rule\n".utf8).write(to: book)
        let capsule = ContextCapsuleWire(sourceAgent: "codex", sourceSessionID: "sid", sourceTitle: "Handoff",
                                         distilledSummary: "Edited draft", decisions: ["Retain format"], constraints: ["Keep the public contract"])
        try await store.createPipelineRun(title: "One", pipeline: PipelinePresets.teamPipeline, request: "Custom",
                                          projectPath: repo.path, checkCommand: [], contextCapsule: capsule, autoStartDriver: false)
        let first = try #require(store.selectedRun)
        let limit = DispatchWire(agents: ["claude"], maxTasks: 1)
        try await store.createAutoOrchestratedRun(title: "Two", request: "Auto", projectPath: repo.path, dispatch: limit, checkCommand: [],
                                                   contextCapsule: capsule, disablePlaybook: true, autoStartDriver: false)
        let second = try #require(store.selectedRun)
        for (run, bookEnabled) in [(first, true), (second, false)] {
            let client = QiaoIPCClient(executableURL: binary, databaseURL: URL(fileURLWithPath: run.databasePath))
            defer { Task { await client.close() } }
            #expect(try await client.contextCapsule() == capsule)
            let template = try #require(try await client.pipelineTemplate())
            #expect(template.contextCapsule == capsule && (template.disablePlaybook ?? false) == !bookEnabled)
            if run.id == second.id {
                let dispatch = try #require(template.nodes.first?.dispatch)
                #expect(dispatch.agents == limit.agents && dispatch.maxTasks == limit.maxTasks)
            }
            let snapshot = try await client.snapshot()
            let instructions = snapshot.tasks.map(\.instruction).joined()
            #expect(instructions.contains("Edited draft") && instructions.contains("Handwritten rule") == bookEnabled)
            let timeline = try #require(try await client.timeline())
            #expect(timeline.spans.count == snapshot.tasks.count)
            #expect(!timeline.criticalPathTaskIDs.isEmpty && timeline.runEndedAt == nil)
        }

        let before = try Data(contentsOf: book)
        let proposal = try #require(try await store.distillPlaybook(repo.path))
        #expect(proposal.scannedRuns == 2 && !proposal.written && proposal.candidates.contains("Keep the public contract"))
        #expect(try Data(contentsOf: book) == before)
        #expect(try await store.distillPlaybook(repo.path, write: true)?.written == true)
        #expect(try await store.projectPlaybook(repo.path)?.markdown?.contains("Keep the public contract") == true)
        let report = try #require(try await store.projectAnalytics(repo.path))
        #expect(report.summary.totalRuns == 2 && !report.groups.isEmpty)
        #expect(report.groups.allSatisfy { $0.attempts > 0 && $0.firstPassRate == 0 })
        let out = root.appendingPathComponent("review.qiaorun")
        let receipt = try #require(try await store.exportBundle(for: second, out: out))
        #expect(receipt.bytes == UInt64(try Data(contentsOf: out).count))
        await #expect(throws: QiaoAPIError.self) { try await store.exportBundle(for: second, out: out) }
        await store.detach()
        try fm.removeItem(at: store.runsDirectory)
        try fm.removeItem(at: repo)
        store.selectedRunID = nil
        let inspected = try #require(try await store.inspectBundle(out))
        #expect(inspected.sha256 == receipt.sha256 && inspected.format == "qiaorun.v1")
        #expect(inspected.payload.metadata.requestSummary == "Auto")
        #expect(!inspected.payload.events.isEmpty && !inspected.payload.timeline.spans.isEmpty)
        let json = try String(contentsOf: out, encoding: .utf8)
        try Data(json.replacingOccurrences(of: receipt.sha256, with: String(repeating: "0", count: 64)).utf8).write(to: out)
        await #expect(throws: QiaoAPIError.self) { try await store.inspectBundle(out) }
        #expect(!fm.fileExists(atPath: store.runsDirectory.path))
        #expect(store.selectedRun == nil && store.backendCapabilities.contains(.inspectBundle))
    }

    @Test func archiveReplyCanExceedTheIPCRequestLimit() async throws {
        let root = try directory()
        defer { try? fm.removeItem(at: root) }
        let binary = try #require(BackendLocator.resolve(customPath: ProcessInfo.processInfo.environment["QIAO_BIN"]))
        let client = QiaoIPCClient(executableURL: binary, databaseURL: root.appendingPathComponent("run.sqlite"))
        defer { Task { await client.close() } }
        let request = String(repeating: "Trace this example. ", count: 38_000)
        let pipeline = PipelineWire(nodes: (1...3).map {
            PipelineNodeWire(id: "report-\($0)", agent: "agy-cli", instruction: "Review the sample.", role: "report")
        })
        _ = try await client.submit(pipeline: pipeline, request: request, projectPath: nil)
        let file = root.appendingPathComponent("large.qiaorun")
        let receipt = try #require(try await client.exportBundle(out: file))
        #expect(receipt.bytes > UInt64(QiaoIPCClient.maxFrameBytes))
        let replay = try #require(try await client.inspectBundle(file: file))
        #expect(replay.sha256 == receipt.sha256)
        #expect(replay.payload.snapshot.tasks.count == 3)
        #expect(replay.payload.snapshot.tasks.allSatisfy { $0.instruction.contains(request) })
    }
}
