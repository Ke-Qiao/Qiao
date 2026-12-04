import Foundation
import Testing
@testable import QiaoKit

@Suite("Run selection, recovery and event history")
@MainActor
struct RunStoreRecoveryTests {
    @Test("A rejected background start keeps the submitted pipeline in the sidebar")
    func submittedRunSurvivesStartError() async throws {
        let root = try tempRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let project = try makeProject(in: root)
        let store = WorkbenchStore(customStorageRoot: root.appendingPathComponent("Qiao"))
        try await store.createPipelineRun(
            title: "Retained project", pipeline: PipelinePresets.dynamicDispatchPipeline(),
            request: "test", projectPath: project.path, checkCommand: [], checkMode: .custom, autoStartDriver: true
        )
        let record = try #require(store.selectedRun)
        #expect(store.runs.count == 1)
        #expect(store.bannerErrorMessage?.contains("integrator requires a test command") == true)
        #expect(FileManager.default.fileExists(atPath: record.databasePath))
        await store.manualRefresh()
        #expect(store.snapshot?.tasks.count == 3)
        #expect(store.snapshot?.status == "pending")
        await store.detach()
    }

    @Test("Pinned inherited retry stays in its attempt and keeps a successful requeue on resume failure")
    func requeueThenResumeFailure() async throws {
        let root = try tempRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let bin = try #require(BackendLocator.resolve())
        let project = try makeProject(in: root)
        let db = root.appendingPathComponent("run.sqlite")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: db)
        let ids = try await client.submit(
            pipeline: PipelineWire(nodes: [.init(id: "code", agent: "claude", instruction: "fixture")]),
            request: "test", projectPath: project.path
        )
        let task = try #require(ids["code"])
        let process = Process()
        process.executableURL = bin
        process.arguments = ["--db", db.path, "start", "--project", project.path,
                             "--work-dir", root.appendingPathComponent("work").path]
        var environment = ProcessInfo.processInfo.environment
        environment["QIAO_CLAUDE_BIN"] = "/usr/bin/false"
        process.environment = environment
        process.standardOutput = FileHandle.nullDevice
        try process.run()
        process.waitUntilExit()
        try #require(process.terminationStatus == 0)
        let clock = ContinuousClock()
        let deadline = clock.now + .seconds(10)
        while try await client.driver().state != "failed" && clock.now < deadline {
            try await Task.sleep(for: .milliseconds(40))
        }
        try #require(try await client.attempts(task: task).last?.status == "failed")
        try FileManager.default.moveItem(at: project, to: root.appendingPathComponent("relocated"))

        let store = WorkbenchStore(customStorageRoot: root.appendingPathComponent("Qiao"))
        try await store.openExistingDatabase(at: db)
        await store.manualRefresh()
        await store.retryTask(task, expectedAttempt: 2, choice: .inherit)
        #expect(store.bannerErrorMessage?.contains("stale attempt") == true)
        #expect(try await client.attempts(task: task).count == 1)

        await store.retryTask(task, expectedAttempt: 1, choice: .inherit)
        #expect(try await client.attempts(task: task).map(\.status) == ["failed", "queued"])
        #expect(store.snapshot?.tasks.first?.status == "queued")
        #expect(store.bannerErrorMessage?.contains("任务已重新排队") == true)
        await store.detach()
        await client.close()
    }

    @Test("Opening and polling an event journal drains all pages, then switches cleanly to another database")
    func completeHistoryAndSwitch() async throws {
        let root = try tempRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let bin = try #require(BackendLocator.resolve())
        let db = root.appendingPathComponent("long.sqlite")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: db)
        // Long enough to cross both the old first-page and incremental-page limits.
        for number in 1...505 { _ = try await client.enqueue(agent: "agy", instruction: "task \(number)") }

        let store = WorkbenchStore(customStorageRoot: root.appendingPathComponent("Qiao"))
        try await store.openExistingDatabase(at: db)
        await store.manualRefresh()
        #expect(store.events.map(\.seq) == Array(1...505).map(Int64.init))
        for number in 506...730 { _ = try await client.enqueue(agent: "agy", instruction: "task \(number)") }
        let deadline = ContinuousClock.now + .seconds(10)
        while store.snapshot?.cursor != 730 && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(50))
        }
        #expect(store.events.map(\.seq) == Array(1...730).map(Int64.init))
        let secondDB = root.appendingPathComponent("second.sqlite")
        let secondClient = QiaoIPCClient(executableURL: bin, databaseURL: secondDB)
        _ = try await secondClient.enqueue(agent: "agy", instruction: "other run")
        let previousRefresh = Task { await store.manualRefresh() }
        await Task.yield()
        try await store.openExistingDatabase(at: secondDB)
        await previousRefresh.value
        await store.manualRefresh()
        #expect(store.snapshot?.tasks.map(\.instruction) == ["other run"])
        #expect(store.events.map(\.seq) == [1])
        #expect(store.bannerErrorMessage == nil)
        await store.detach()
        await client.close()
        await secondClient.close()
    }

    @Test("A standalone inbox accepts another role and survives removal from the sidebar")
    func appendAndRemoveExternalInbox() async throws {
        let root = try tempRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let backend = try #require(BackendLocator.resolve())
        let external = root.appendingPathComponent("inbox.sqlite")
        let client = QiaoIPCClient(executableURL: backend, databaseURL: external)
        _ = try await client.enqueue(agent: "agy", instruction: "first")
        let store = WorkbenchStore(customStorageRoot: root.appendingPathComponent("Qiao"))
        try await store.openExistingDatabase(at: external)
        await store.manualRefresh()
        #expect(store.snapshot?.canEnqueue == true)
        try await store.enqueueAdditionalStandaloneTask(agent: "reviewer", instruction: "second")
        #expect(store.snapshot?.tasks.map(\.agent) == ["agy", "reviewer"])
        let record = try #require(store.selectedRun)
        await store.deleteRunPermanently(record.id)
        #expect(store.runs.isEmpty)
        #expect(try await client.snapshot().tasks.map(\.status) == ["queued", "queued"])
        _ = try await client.cancel()
        #expect(try await client.snapshot().canEnqueue == false)
        await store.detach()
        await client.close()

        let (nestedPath, _) = try store.allocateManagedRunPaths(slug: "inbox")
        let nested = URL(fileURLWithPath: nestedPath)
        let nestedClient = QiaoIPCClient(executableURL: backend, databaseURL: nested)
        _ = try await nestedClient.enqueue(agent: "agy", instruction: "imported")
        try await store.openExistingDatabase(at: nested)
        let imported = try #require(store.selectedRun)
        await store.deleteRunPermanently(imported.id)
        #expect(try await nestedClient.snapshot().tasks.first?.status == "queued")
        #expect(FileManager.default.fileExists(atPath: nestedPath))
        await nestedClient.close()
        await store.detach()

        let frozen = QiaoIPCClient(executableURL: backend, databaseURL: root.appendingPathComponent("graph.sqlite"))
        _ = try await frozen.submit(
            pipeline: PipelineWire(nodes: [.init(id: "report", agent: "agy", instruction: "report")]),
            request: "check", projectPath: nil
        )
        #expect(try await frozen.snapshot().canEnqueue == false)
        await frozen.close()
    }

    @Test("Deleting a cancelled local claim keeps its live child's worktree")
    func cancelledLocalWorkerKeepsWorktree() async throws {
        let fm = FileManager.default
        let root = try tempRoot()
        defer { try? fm.removeItem(at: root) }
        let bin = try #require(BackendLocator.resolve())
        let project = try makeProject(in: root)
        let store = WorkbenchStore(customStorageRoot: root.appendingPathComponent("Qiao"))
        let (db, workDir) = try store.allocateManagedRunPaths()
        let record = RunRecord(title: "Fixture", databasePath: db, workDirPath: workDir,
                               projectPath: project.path, checkCommand: [])
        store.runs = [record]
        let client = QiaoIPCClient(executableURL: bin, databaseURL: URL(fileURLWithPath: db))
        defer { Task { await client.close() } }
        let task = try await client.enqueue(agent: "claude", instruction: "test")

        // A local CLI fixture leaves a child in a separate session, outside group cancellation.
        let fixture = root.appendingPathComponent("cli")
        try """
        #!/usr/bin/perl
        use strict;
        use POSIX qw(setsid);
        defined(my $pid = fork()) or die $!;
        if ($pid) { sleep 15; exit 0; }
        setsid() >= 0 or die $!;
        open(my $marker, '>', 'partial') or die $!;
        print $marker 'pending';
        close($marker);
        for (1..300) {
            if (-e "$ENV{FIXTURE_CONTROL}/continue") {
                open(my $ack, '>', 'after-delete') or die $!;
                print $ack 'alive';
                close($ack);
                exit 0;
            }
            select(undef, undef, undef, 0.05);
        }
        """.write(to: fixture, atomically: true, encoding: .utf8)
        try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: fixture.path)
        let tree = URL(fileURLWithPath: workDir)
        let worker = Process()
        worker.executableURL = bin
        worker.arguments = ["--db", db, "work", "--agent", "claude", "--project", project.path,
                            "--worktree", tree.path]
        worker.environment = ProcessInfo.processInfo.environment.merging([
            "QIAO_CLAUDE_BIN": fixture.path, "FIXTURE_CONTROL": root.path
        ]) { _, new in new }
        worker.standardOutput = FileHandle.nullDevice
        try worker.run()
        let release = root.appendingPathComponent("continue")
        defer { try? Data().write(to: release) }
        func waitForFile(_ name: String) async throws {
            let file = tree.appendingPathComponent(name)
            let deadline = ContinuousClock.now + .seconds(5)
            while !fm.fileExists(atPath: file.path) && ContinuousClock.now < deadline {
                try await Task.sleep(for: .milliseconds(25))
            }
            try #require(fm.fileExists(atPath: file.path))
        }
        try await waitForFile("partial")
        _ = try await client.cancel()
        worker.waitUntilExit()
        try #require(try await client.attempts(task: task.id).last?.status == "blocked")
        try #require(try await client.driver().state == "idle")

        await store.deleteRunPermanently(record.id)
        #expect(store.runs.map(\.id) == [record.id])
        #expect(store.bannerErrorMessage?.contains("可将运行归档") == true)
        #expect(fm.fileExists(atPath: db))
        try Data().write(to: release)
        try await waitForFile("after-delete")

        // An unclaimed local task has a recorded queued → blocked transition and can be removed.
        let (queuedDB, queuedDir) = try store.allocateManagedRunPaths()
        let queued = RunRecord(title: "Queued", databasePath: queuedDB, workDirPath: queuedDir,
                               projectPath: project.path, checkCommand: [])
        let queuedClient = QiaoIPCClient(executableURL: bin, databaseURL: URL(fileURLWithPath: queuedDB))
        _ = try await queuedClient.enqueue(agent: "codex", instruction: "queued")
        await queuedClient.close()
        store.runs.append(queued)
        await store.deleteRunPermanently(queued.id)
        #expect(store.runs.map(\.id) == [record.id])
        #expect(!fm.fileExists(atPath: queuedDB))
    }

    @Test("Completed activity and integration logs reach their final page without a new run event")
    func terminalInspectorStreams() async throws {
        let root = try tempRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let project = try makeProject(in: root)
        let binary = try #require(BackendLocator.resolve())
        let db = root.appendingPathComponent("run.sqlite")
        let client = QiaoIPCClient(executableURL: binary, databaseURL: db)
        defer { Task { await client.close() } }
        let ids = try await client.submit(pipeline: PipelineWire(nodes: [
            .init(id: "code", agent: "codex", instruction: "Write a file"),
            .init(id: "check", agent: "integrator", instruction: "Check", needs: ["code"])
        ]), request: "test", projectPath: project.path)
        let code = try #require(ids["code"])
        let check = try #require(ids["check"])
        let store = WorkbenchStore(customStorageRoot: root, preview: true)
        store.activeClient = client
        store.selectedTaskID = code
        store.snapshot = try await client.snapshot()
        let queued = try #require(store.selectedTask)
        store.taskAttempts[code] = try await client.attempts(task: code)
        await store.refreshTaskActivity(for: queued, attempt: 1, using: client)

        let worker = root.appendingPathComponent("fixture-codex")
        try """
        #!/bin/sh
        if [ "$1" = "mcp" ]; then echo '[]'; exit; fi
        cat >/dev/null
        echo done > result
        /usr/bin/perl -e 'print qq({"type":"item.completed","item":{"type":"agent_message","text":"done"}}\\n) x 450'
        echo '{"type":"turn.completed"}'
        """.write(to: worker, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: worker.path)
        func execute(_ args: [String]) throws {
            let proc = Process()
            proc.executableURL = binary
            proc.arguments = ["--db", db.path] + args
            var environment = ProcessInfo.processInfo.environment
            environment["QIAO_CODEX_BIN"] = worker.path
            proc.environment = environment
            proc.standardOutput = FileHandle.nullDevice
            try proc.run()
            proc.waitUntilExit()
            try #require(proc.terminationStatus == 0)
        }
        try execute(["work", "--agent", "codex", "--project", project.path, "--worktree", root.appendingPathComponent("code").path])
        try execute(["integrate", "--project", project.path, "--worktree", root.appendingPathComponent("check").path,
                     "--", "/usr/bin/perl", "-e", #"print "line\n" x 60000, "LAST LINE\n""#])

        store.snapshot = try await client.snapshot()
        let done = try #require(store.selectedTask)
        #expect(done.status == "completed")
        store.taskAttempts[code] = try await client.attempts(task: code)
        await store.refreshTaskActivity(for: done, attempt: 1, using: client)
        let activity = try #require(store.taskActivityStreams[code])
        #expect(activity.events.count == 451)
        #expect(activity.events.last?.kind == "turn_completed")
        store.selectedTaskID = check
        await store.refreshRun(using: client, full: true)
        #expect(store.taskCheckLogStreams[check]?.reachedTerminalEOF == false)
        await store.refreshRun(using: client, full: false)
        let log = try #require(store.taskCheckLogStreams[check])
        #expect(log.reachedTerminalEOF && log.isTrimmed)
        #expect(log.text.contains("LAST LINE"))
    }

    private func tempRoot() throws -> URL {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true,
                                                attributes: [.posixPermissions: 0o700])
        return root
    }

    private func makeProject(in root: URL) throws -> URL {
        let project = root.appendingPathComponent("repo")
        try FileManager.default.createDirectory(at: project, withIntermediateDirectories: true)
        for args in [["init", "-q", "-b", "main"], ["-c", "user.name=Fixture", "-c", "user.email=fixture@localhost",
                                                    "commit", "--allow-empty", "-qm", "base"]] {
            let git = Process()
            git.executableURL = URL(fileURLWithPath: "/usr/bin/git")
            git.currentDirectoryURL = project
            git.arguments = args
            try git.run()
            git.waitUntilExit()
            try #require(git.terminationStatus == 0)
        }
        return project
    }
}
