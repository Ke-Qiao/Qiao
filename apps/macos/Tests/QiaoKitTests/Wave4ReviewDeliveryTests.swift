import CryptoKit
import Foundation
import Testing
@testable import QiaoKit

@Suite("Wave 4 review and delivery IPC")
struct Wave4ReviewDeliveryTests {
    @Test func wireSpansNullSidesAndFlatPRReceipts() throws {
        let decoder = JSONDecoder()
        let attribution = try decoder.decode(DiffAttributionWire.self, from: Data(#"""
        {"task_id":3,"commit":"abc","files":[{"path":"old file","owners":[{"task_id":2,"node_slug":"ui","agent":"agy","attempt":4}],
        "hunks":[{"new_start":0,"new_count":0,"attributed_task_id":null,"attributed_agent":null,"ambiguous":true}]}]}
        """#.utf8))
        #expect(attribution.files.first?.owners.first?.attempt == 4)
        #expect(attribution.files.first?.hunks.first?.lines == 1...1)
        #expect(attribution.files.first?.hunks.first?.attributedAgent == nil)

        let pairs = try decoder.decode(PreviewArtifactsWire.self, from: Data(#"""
        {"pairs":[{"name":"a.jpg","changed":true,"status":"added","baseline_path":null,"candidate_path":"/b/a.jpg",
        "candidate_sha256":"abcd","candidate_width":24,"candidate_height":32}]}
        """#.utf8)).pairs
        #expect(pairs.first?.candidateHeight == 32 && pairs.first?.baselinePath == nil)
        let wire = try decoder.decode(CreatePRWire.self, from: Data(#"""
        {"title":"T","body":"# Proof\n","task_id":3,"commit":"abc","review_revision":7,"check_log_sha256":"digest",
         "commands":[["gh","pr","create","--title","two words"]],"recovery_command":["gh","pr","view","topic"],
         "mode":"branch","target_branch":"topic","dry_run":false,"url":"https://example.org/pr/1"}
        """#.utf8))
        #expect(wire.draft.body == "# Proof\n" && wire.commands[0].last == "two words" && !wire.dryRun)
        #expect(try decoder.decode(CreatePRWire.self, from: JSONEncoder().encode(wire)) == wire)
        let comment = InlineDiffCommentWire(file: "src/a", lineStart: 3, lineEnd: 5, body: "反馈")
        let batch = ReviseCommentsRequest(integrationTask: 9, comments: [comment], model: "model", reasoningEffort: "high")
        let encoded = try #require(JSONSerialization.jsonObject(with: JSONEncoder().encode(batch)) as? [String: Any])
        let entry = try #require((encoded["comments"] as? [[String: Any]])?.first)
        #expect(encoded["integration_task"] as? Int == 9 && encoded["reasoning_effort"] as? String == "high")
        #expect(entry["line_start"] as? Int == 3 && entry["line_end"] as? Int == 5 && entry["override_task_id"] == nil)
    }

    @MainActor @Test func olderHelperDowngradesOnceAndBusinessErrorsRemainVisible() async throws {
        let root = try temporaryRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let helper = root.appendingPathComponent("older")
        try privateFile(Data(#"""
        #!/usr/bin/perl
        use strict; use JSON::PP;
        $| = 1;
        open my $log, '>>', "$ARGV[1].calls" or die $!;
        while (<STDIN>) {
            my $f = decode_json($_); my $op = $f->{request}{op}; print $log "$op\n"; $log->flush();
            my $e = $op eq 'delivery_status' ? {code=>'operation_failed',message=>'project moved'}
                                             : {code=>'invalid_request',message=>"unknown variant '$op'"};
            print encode_json({v=>1,id=>$f->{id},error=>$e}), "\n";
        }
        """#.utf8), at: helper, mode: 0o700)
        let client = QiaoIPCClient(executableURL: helper, databaseURL: root.appendingPathComponent("db"))
        defer { Task { await client.close() } }
        let store = WorkbenchStore(customStorageRoot: root, preview: true)
        let run = UUID()
        store.selectedRunID = run
        store.activeClient = client
        #expect(try await store.previewArtifacts(runID: run, task: 2, attempt: 1) == nil)
        #expect(!store.backendCapabilities.contains(.previewArtifacts) && store.bannerErrorMessage == nil)
        #expect(try await client.previewArtifacts(task: 2) == nil)
        #expect(try await client.diffAttribution(task: 2) == nil)
        #expect(try await client.reviseComments(integrationTask: 2, comments: []) == nil)
        #expect(try await client.rebaseVerify(project: "/repo", task: 2, expect: "abc", reviewRevision: 1) == nil)
        #expect(try await client.prDraft(project: "/repo", task: 2) == nil)
        #expect(try await client.createPR(project: "/repo", task: 2, expect: "abc", reviewRevision: 1, targetBranch: "topic") == nil)
        for _ in 0..<2 {
            await #expect(throws: QiaoAPIError(code: "operation_failed", message: "project moved")) {
                try await client.deliveryStatus(project: "/repo", task: 2)
            }
        }
        let calls = try String(contentsOf: root.appendingPathComponent("db.calls"), encoding: .utf8).split(separator: "\n")
        #expect(calls.filter { $0 == "preview_artifacts" }.count == 1)
        #expect(calls.filter { $0 == "delivery_status" }.count == 2)
    }

    @Test func explicitPushAndRunOptionsKeepExactArgumentBoundaries() async throws {
        let root = try temporaryRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let helper = root.appendingPathComponent("capture")
        try privateFile(Data(#"""
        #!/usr/bin/perl
        use JSON::PP; $|=1;
        open my $log, '>>', "$ARGV[1].calls" or die $!;
        while (<STDIN>) {
            my $f=decode_json($_); my $r=$f->{request}; print $log encode_json($r),"\n"; $log->flush();
            my $v=$r->{op} eq 'start' ? {state=>'idle',log=>''} :
              {title=>'T',body=>'proof',task_id=>$r->{task},commit=>$r->{expect},review_revision=>$r->{review_revision},
               check_log_sha256=>'digest',commands=>[],recovery_command=>[],mode=>'branch',
               target_branch=>$r->{target_branch},dry_run=>$r->{dry_run}};
            print encode_json({v=>1,id=>$f->{id},result=>$v}),"\n";
        }
        """#.utf8), at: helper, mode: 0o700)
        let client = QiaoIPCClient(executableURL: helper, databaseURL: root.appendingPathComponent("db"))
        defer { Task { await client.close() } }
        _ = try await client.start(projectPath: nil, workDirPath: "/work", check: [])
        _ = try await client.start(projectPath: "/repo", workDirPath: "/work", check: ["make", "test"],
                                   previewOptions: .init(snapshotCommand: ["./capture screens", "{out_dir}"],
                                                         snapshotDir: "{out_dir}/ui", previewCommand: ["./smoke", "two words"]))
        _ = try await client.createPR(project: "/repo", task: 9, expect: "abc", reviewRevision: 5, targetBranch: "topic")
        _ = try await client.createPR(project: "/repo", task: 9, expect: "abc", reviewRevision: 5, targetBranch: "topic",
                                      baseBranch: "release", push: true, dryRun: false)
        _ = try await client.start(projectPath: "/folder", workDirPath: "/work", check: ["make", "lint"], checkMode: .auto)
        _ = try await client.start(projectPath: "/folder", workDirPath: "/work", check: ["make", "lint"], checkMode: .aiReviewOnly)
        let calls = try String(contentsOf: root.appendingPathComponent("db.calls"), encoding: .utf8)
            .split(separator: "\n").map { try #require(JSONSerialization.jsonObject(with: Data($0.utf8)) as? [String: Any]) }
        try #require(calls.count == 6)
        #expect(calls[4]["check_mode"] as? String == "auto" && calls[4]["check"] as? [String] == ["make", "lint"])
        #expect(calls[5]["check_mode"] as? String == "ai_review_only" && calls[5]["check"] as? [String] == [])
        #expect(calls[0]["snapshot_command"] == nil && calls[0]["preview_command"] == nil)
        #expect(calls[1]["snapshot_command"] as? [String] == ["./capture screens", "{out_dir}"])
        #expect(calls[1]["preview_command"] as? [String] == ["./smoke", "two words"])
        #expect(calls[2]["dry_run"] as? Bool == true && calls[2]["push"] as? Bool == false && calls[2]["base_branch"] == nil)
        #expect(calls[3]["dry_run"] as? Bool == false && calls[3]["push"] as? Bool == true)
        #expect(calls[3]["review_revision"] as? Int == 5 && calls[3]["base_branch"] as? String == "release")
    }

    @MainActor @Test func liveHelperRoutesCommentsReplaysChecksAndPreviewsTheEvidencePR() async throws {
        let root = try temporaryRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let repo = root.appendingPathComponent("project")
        let db = root.appendingPathComponent("run.sqlite")
        let binary = try compiledHelper()
        let client = QiaoIPCClient(executableURL: binary, databaseURL: db)
        defer { Task { await client.close() } }
        let review = try await completedReview(root: root, repo: repo, db: db, client: client)
        let task = review.taskID
        let revision = try #require(review.reviewRevision)
        let store = WorkbenchStore(customStorageRoot: root, preview: true)
        let run = RunRecord(title: "Fixture", databasePath: db.path, workDirPath: root.path, projectPath: repo.path, checkCommand: [])
        store.runs = [run]
        store.selectedRunID = run.id
        store.activeClient = client
        store.snapshot = try await client.snapshot()
        store.taskReviews[task] = review
        let original = try #require(ReviewCandidate(store: store, review: review))
        let attribution = try #require(try await store.diffAttribution(for: original))
        #expect(attribution.commit == review.commit && attribution.files.first?.hunks.first?.attributedAgent == "codex")
        #expect(try await client.previewArtifacts(task: task, attempt: 1)?.pairs == [])
        #expect(try await client.deliveryStatus(project: repo.path, task: task)?.canFastForward == true)

        try "ahead".write(to: repo.appendingPathComponent("notes"), atomically: true, encoding: .utf8)
        try git(["add", "notes"], in: repo)
        try git(["commit", "-m", "advance main"], in: repo)
        let head = try git(["rev-parse", "HEAD"], in: repo)
        let diverged = try #require(try await store.deliveryStatus(for: original))
        #expect(diverged.headDiverged && diverged.behindCommits == 1 && diverged.worktreeClean && !diverged.canFastForward)
        let replay = try #require(try await store.rebaseVerify(original))
        #expect(replay.base == head && replay.attempt == 2 && replay.reviewRevision > revision)
        let candidate = try #require(ReviewCandidate(store: store, review: store.taskReviews[task]))
        #expect(candidate.reviewRevision == replay.reviewRevision && !original.isCurrent(in: store))
        let image = try #require(try await store.previewArtifacts(runID: run.id, task: task, attempt: 2)?.pairs.first)
        #expect(image.name == "screen.svg" && image.changed && image.status == .changed)
        #expect(image.baselineSHA256 != image.candidateSHA256 && image.baselineWidth == nil)
        let pr = try #require(try await store.prDraft(for: candidate))
        #expect(pr.commit == replay.commit && pr.reviewRevision == replay.reviewRevision)
        let imageDigest = try #require(image.candidateSHA256)
        #expect(pr.body.contains(pr.checkLogSHA256) && pr.body.contains(imageDigest))
        let dry = try #require(try await store.createPR(for: candidate, targetBranch: "review/ui", baseBranch: nil))
        #expect(dry.draft == pr && dry.dryRun && dry.url == nil && dry.commands.count == 2)
        #expect(try git(["branch", "--list", "review/ui"], in: repo).isEmpty)
        #expect(try git(["rev-parse", "HEAD"], in: repo) == head)
        await #expect(throws: QiaoAPIError.self) {
            try await client.createPR(project: repo.path, task: task, expect: review.commit, reviewRevision: revision, targetBranch: "old")
        }

        let comment = InlineDiffCommentWire(file: "screen.svg", lineStart: 1, lineEnd: 1, body: "Check contrast")
        store.addInlineComment(comment, to: candidate)
        store.addInlineComment(.init(file: "absent", lineStart: 1, lineEnd: 1, body: "Unroutable"), to: candidate)
        await #expect(throws: QiaoAPIError.self) { try await store.reviseComments(for: candidate) }
        #expect(store.inlineComments[candidate]?.count == 2 && candidate.isCurrent(in: store))
        store.removeInlineComment(at: 1, from: candidate)
        let routed = try #require(try await store.reviseComments(for: candidate))
        #expect(routed.revisedTasks.first?.newAttempt == 2 && routed.revisedTasks.first?.commentCount == 1)
        #expect(store.inlineComments[candidate] == nil && store.snapshot?.activeReviewRevision == nil)
        // This fixture has no saved driver. The batch still commits once and resume reports separately.
        #expect(store.bannerErrorMessage?.contains("评论已送达") == true)
        #expect(try await client.status(task: try #require(routed.revisedTasks.first?.taskID)).status == "queued")
    }

    @MainActor @Test func deferredRunsAndRerunDraftsRetainVisualAndRuntimeCommands() async throws {
        let root = try temporaryRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let repo = root.appendingPathComponent("project")
        try FileManager.default.createDirectory(at: repo, withIntermediateDirectories: true)
        try git(["init", "-b", "main"], in: repo)
        try git(["-c", "user.name=Fixture", "-c", "user.email=test@localhost", "commit", "--allow-empty", "-m", "base"], in: repo)
        let store = WorkbenchStore(customStorageRoot: root.appendingPathComponent("Qiao"), preview: true)
        store.resolvedExecutableURL = try compiledHelper()
        let gates = PreviewGateOptions(snapshotCommand: ["./capture", "{out_dir}"], snapshotDir: "{out_dir}/ui",
                                       previewCommand: ["./probe", "two words"])
        let chosenWorkDir = root.appendingPathComponent("chosen work").path
        for automatic in [false, true] {
            if automatic {
                try await store.createAutoOrchestratedRun(title: "Auto", request: "Check preview", projectPath: repo.path,
                    checkCommand: ["make", "test"], workDirOverride: chosenWorkDir, previewOptions: gates, autoStartDriver: false)
            } else {
                try await store.createPipelineRun(title: "Custom", pipeline: PipelinePresets.teamPipeline, request: "Check preview",
                    projectPath: repo.path, checkCommand: ["make", "test"], workDirOverride: chosenWorkDir, previewOptions: gates, autoStartDriver: false)
            }
            let record = try #require(store.selectedRun)
            #expect(record.workDirPath == chosenWorkDir)
            let encoded = try JSONEncoder().encode(record)
            #expect(try JSONDecoder().decode(RunRecord.self, from: encoded).previewOptions == gates)
            var old = try #require(JSONSerialization.jsonObject(with: encoded) as? [String: Any])
            old.removeValue(forKey: "previewOptions")
            #expect(try JSONDecoder().decode(RunRecord.self, from: JSONSerialization.data(withJSONObject: old)).previewOptions == .init())
            #expect(try await store.draftForRerun(record).previewOptions == gates)
        }
    }

    @MainActor @Test func explicitPushDeliversExactCommitAndBodyToLocalOrigin() async throws {
        let root = try temporaryRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let repo = root.appendingPathComponent("repo")
        let db = root.appendingPathComponent("run.sqlite")
        let origin = root.appendingPathComponent("origin.git")
        try git(["init", "--bare", origin.path], in: root)
        let helper = root.appendingPathComponent("qiao-with-local-gh")
        try FileManager.default.createSymbolicLink(at: root.appendingPathComponent("qiao-bin"),
                                                   withDestinationURL: try compiledHelper())
        try privateFile(Data(#"""
        #!/bin/sh
        export PATH="${0%/*}:$PATH"
        exec "${0%/*}/qiao-bin" "$@"
        """#.utf8), at: helper, mode: 0o700)
        try privateFile(Data(#"""
        #!/bin/sh
        set -eu
        test "$1 $2 $3" = "pr create --draft"
        cat > "${0%/*}/body.md"
        echo 'https://example.invalid/pull/1'
        """#.utf8), at: root.appendingPathComponent("gh"), mode: 0o700)
        let client = QiaoIPCClient(executableURL: helper, databaseURL: db)
        defer { Task { await client.close() } }
        let review = try await completedReview(root: root, repo: repo, db: db, client: client)
        try git(["remote", "add", "origin", root.appendingPathComponent("unavailable.git").path], in: repo)
        let store = WorkbenchStore(customStorageRoot: root, preview: true)
        let run = RunRecord(title: "Local origin", databasePath: db.path, workDirPath: root.path, projectPath: repo.path, checkCommand: [])
        store.runs = [run]
        store.selectedRunID = run.id
        store.activeClient = client
        store.snapshot = try await client.snapshot()
        store.taskReviews[review.taskID] = review
        let candidate = try #require(ReviewCandidate(store: store, review: review))
        let draft = try #require(try await store.prDraft(for: candidate))
        await #expect(throws: QiaoAPIError.self) {
            try await store.createPR(for: candidate, targetBranch: "review/evidence", baseBranch: "main", push: true)
        }
        #expect(ReviewCandidate(approvedBranchIn: store) == candidate && !candidate.isCurrent(in: store))
        #expect(store.selectedRun?.pullRequestURL == nil)
        try git(["remote", "set-url", "origin", origin.path], in: repo)
        #expect(try await store.prDraft(for: candidate) == draft)
        let receipt = try #require(try await store.createPR(for: candidate, targetBranch: "review/evidence", baseBranch: "main", push: true))
        #expect(!receipt.dryRun && receipt.draft == draft && receipt.url == "https://example.invalid/pull/1")
        #expect(try Data(contentsOf: root.appendingPathComponent("body.md")) == Data(draft.body.utf8))
        #expect(try git(["rev-parse", "refs/heads/review/evidence"], in: origin) == candidate.commit)
        #expect(store.snapshot?.approval?.commit == candidate.commit && store.selectedRun?.pullRequestURL?.absoluteString == receipt.url)
    }

    /// Seed only the first completed attempt. From the review onwards the compiled helper operates on real Git objects,
    /// generates the before/after images, reruns the recorded commands and publishes all subsequent receipts.
    private func completedReview(root: URL, repo: URL, db: URL, client: QiaoIPCClient) async throws -> ReviewWire {
        try FileManager.default.createDirectory(at: repo, withIntermediateDirectories: true)
        try git(["init", "-b", "main"], in: repo)
        try git(["config", "user.name", "Review fixture"], in: repo)
        try git(["config", "user.email", "review@localhost"], in: repo)
        func draw(_ color: String, in dir: URL) throws {
            try "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"12\" height=\"12\"><rect width=\"12\" height=\"12\" fill=\"\(color)\"/></svg>\n"
                .write(to: dir.appendingPathComponent("screen.svg"), atomically: true, encoding: .utf8)
        }
        try draw("red", in: repo)
        try git(["add", "screen.svg"], in: repo)
        try git(["commit", "-m", "baseline"], in: repo)
        let graph = PipelineWire(nodes: [.init(id: "code", agent: "codex", instruction: "Update the screen"),
                                         .init(id: "verify", agent: "integrator", instruction: "Check it", needs: ["code"])])
        let ids = try await client.submit(pipeline: graph, request: "Review fixture", projectPath: repo.path)
        let code = try #require(ids["code"]), verify = try #require(ids["verify"])
        let project = try #require(try await client.snapshot().project)
        let projectJSON = try JSONSerialization.jsonObject(with: JSONEncoder().encode(project))
        let worker = root.appendingPathComponent("worker"), integration = root.appendingPathComponent("verify")
        try git(["worktree", "add", "--detach", worker.path, project.base], in: repo)
        try draw("blue", in: worker)
        try git(["add", "screen.svg"], in: worker)
        try git(["commit", "-m", "change screen"], in: worker)
        let commit = try git(["rev-parse", "HEAD"], in: worker)
        try git(["worktree", "add", "--detach", integration.path, commit], in: repo)
        func result(_ dir: URL, log: String?) throws -> String {
            let admin = URL(fileURLWithPath: try git(["rev-parse", "--absolute-git-dir"], in: dir))
            try privateFile(JSONEncoder().encode(project), at: admin.appendingPathComponent("qiao-origin.json"))
            let worktree = try git(["rev-parse", "--show-toplevel"], in: dir)
            let data = try json(["project": projectJSON, "worktree": worktree, "commit": commit, "summary": "Fixture",
                                 "diffstat": "screen.svg", "check_log": log as Any])
            if log != nil { try privateFile(Data(data.utf8), at: admin.appendingPathComponent("qiao-integration.json")) }
            return data
        }
        let admin = URL(fileURLWithPath: try git(["rev-parse", "--absolute-git-dir"], in: integration))
        let log = admin.appendingPathComponent("qiao-check.log")
        let check = ["/bin/test", "-s", "screen.svg"]
        let logData = Data(("Qiao check 00000000000000000000000000000001\nCommand " + (try json(check)) + "\n=== check ===\n").utf8)
        try privateFile(logData, at: log)
        let codeResult = try result(worker, log: nil), verifyResult = try result(integration, log: log.path)
        let upstream = try json([["agent": "codex", "attempt": 1, "result": codeResult, "task_id": code] as [String: Any]])
        let metadata = try FileManager.default.attributesOfItem(atPath: log.path)
        let identity = try json(["path": log.path, "device": try #require(metadata[.systemNumber]),
                                 "inode": try #require(metadata[.systemFileNumber]), "nonce": 1])
        let recipe = try json(["command": check, "steps": [], "wall": 30, "visual": [
            "snapshot_command": ["/bin/cp", "screen.svg", "{out_dir}/screen.svg"], "preview_command": check]] as [String: Any])
        let digest = SHA256.hash(data: logData).map { String(format: "%02x", $0) }.joined()
        func sql(_ s: String) -> String { "'" + s.replacingOccurrences(of: "'", with: "''") + "'" }
        _ = try run("/usr/bin/sqlite3", [db.path, """
        BEGIN;
        UPDATE inbox_tasks SET status='completed', result=\(sql(codeResult)) WHERE id=\(code);
        UPDATE inbox_tasks SET status='completed', result=\(sql(verifyResult)) WHERE id=\(verify);
        INSERT INTO qiao_input_snapshots(task_id,attempt,input_version,base_commit_oid,upstream_json,redacted_paths_json,
          omitted_manifest_json,export_policy_id) SELECT \(verify),1,1,\(sql(project.base)),\(sql(upstream)),'[]','[]',MIN(policy_id) FROM qiao_export_policies;
        INSERT INTO qiao_review_candidates(integrator_task_id,integrator_attempt,snapshot_id,commit_oid,created_at_ms)
          VALUES(\(verify),1,last_insert_rowid(),\(sql(commit)),0);
        CREATE TABLE qiao_review_checks(task_id INTEGER,attempt INTEGER,commit_oid TEXT,recipe TEXT,log_identity TEXT,sha256 TEXT,
          PRIMARY KEY(task_id,attempt));
        INSERT INTO qiao_review_checks VALUES(\(verify),1,\(sql(commit)),\(sql(recipe)),\(sql(identity)),\(sql(digest)));
        COMMIT;
        """], in: root)
        return try await client.review(task: verify)
    }

    private func json(_ object: Any) throws -> String {
        String(decoding: try JSONSerialization.data(withJSONObject: object, options: [.sortedKeys, .withoutEscapingSlashes]), as: UTF8.self)
    }

    private func temporaryRoot() throws -> URL {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        return url.resolvingSymlinksInPath()
    }

    private func compiledHelper() throws -> URL {
        if let path = ProcessInfo.processInfo.environment["QIAO_BIN"] {
            var binary = URL(fileURLWithPath: path).standardizedFileURL
            if !(path as NSString).isAbsolutePath, !FileManager.default.isExecutableFile(atPath: binary.path) {
                let tests = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
                binary = tests.appendingPathComponent("../../../..").appendingPathComponent(path).standardizedFileURL
            }
            try #require(FileManager.default.isExecutableFile(atPath: binary.path))
            return binary
        }
        return try #require(BackendLocator.resolve())
    }

    private func privateFile(_ contents: Data, at url: URL, mode: Int = 0o600) throws {
        try contents.write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: mode], ofItemAtPath: url.path)
    }

    @discardableResult private func git(_ args: [String], in dir: URL) throws -> String {
        try run("/usr/bin/git", ["-c", "core.hooksPath=/dev/null", "-c", "commit.gpgSign=false"] + args, in: dir)
    }

    private func run(_ executable: String, _ args: [String], in dir: URL) throws -> String {
        let process = Process(), output = Pipe()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = args
        process.currentDirectoryURL = dir
        process.standardOutput = output
        try process.run()
        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else { throw QiaoAPIError(code: "fixture", message: "\(executable) exited \(process.terminationStatus)") }
        return String(decoding: data, as: UTF8.self).trimmingCharacters(in: .newlines)
    }
}
