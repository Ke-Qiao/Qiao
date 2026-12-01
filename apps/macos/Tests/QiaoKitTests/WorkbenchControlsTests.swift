import Darwin
import Foundation
import Testing
@testable import QiaoKit

@MainActor
@Suite("Phase 2 desktop run controls")
struct WorkbenchControlsTests {
    private struct Fixture {
        let root: URL
        let defaults: UserDefaults
        let suite = "qiao-workbench-" + UUID().uuidString
        init() throws {
            let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            root = URL(fileURLWithPath: ProjectRunsScanner.canonicalPath(directory.path), isDirectory: true)
            defaults = try #require(UserDefaults(suiteName: suite))
        }
        func remove() {
            defaults.removePersistentDomain(forName: suite)
            try? FileManager.default.removeItem(at: root)
        }
        @MainActor func store() -> WorkbenchStore {
            WorkbenchStore(customStorageRoot: root.appendingPathComponent("Qiao"), preferences: defaults)
        }
        func project(_ name: String) throws -> URL {
            let repo = root.appendingPathComponent(name)
            try FileManager.default.createDirectory(at: repo, withIntermediateDirectories: true)
            for args in [["init", "-q"], ["-c", "user.name=Fixture", "-c", "user.email=test@localhost",
                                          "-c", "commit.gpgSign=false", "commit", "--allow-empty", "-qm", "base"]] {
                let git = Process()
                git.executableURL = URL(fileURLWithPath: "/usr/bin/git")
                git.arguments = args
                git.currentDirectoryURL = repo
                try git.run()
                git.waitUntilExit()
                try #require(git.terminationStatus == 0)
            }
            return repo
        }
    }

    @Test func checkMemoryUsesCanonicalRepositoryAndPreservesArgumentsAcrossStores() throws {
        let f = try Fixture()
        defer { f.remove() }
        let repo = try f.project("a"), other = try f.project("b")
        try Data().write(to: repo.appendingPathComponent("Cargo.toml"))
        try Data().write(to: other.appendingPathComponent("Package.swift"))
        let sub = repo.appendingPathComponent("src"), alias = f.root.appendingPathComponent("alias")
        try FileManager.default.createDirectory(at: sub, withIntermediateDirectories: true)
        try FileManager.default.createSymbolicLink(at: alias, withDestinationURL: sub)
        let store = f.store()
        #expect(store.checkSuggestion(forProjectPath: alias.path).command == "cargo test --offline")
        store.runs = [RunRecord(title: "Old record", databasePath: "/fixture/run.sqlite", workDirPath: "/fixture/work",
                               projectPath: repo.path, checkCommand: ["cargo", "test", "--lib"])]
        #expect(store.checkSuggestion(forProjectPath: sub.path).command == "cargo test --lib")
        store.runs = []
        #expect(f.store().checkSuggestion(forProjectPath: repo.path).command == "cargo test --lib")
        let args = ["sh", "-c", "test -d 'two words'", "", "a'b"]
        store.rememberCheck(args, forProjectPath: alias.path)
        let next = f.store()
        #expect(PipelinePresets.tokenizeCommand(next.checkSuggestion(forProjectPath: repo.path).command) == args)
        #expect(next.checkSuggestion(forProjectPath: other.path).command == "swift test")
        next.rememberCheck(["make", "check"], forProjectPath: sub.path)
        #expect(store.checkSuggestion(forProjectPath: alias.path).command == "make check")
        next.rememberCheck(["unbound"], forProjectPath: nil)
        #expect(next.checkSuggestion(forProjectPath: "").command.isEmpty)
    }

    @Test func configuredStepsSupersedeMemoryAndInferenceWithoutFlatteningTheChecks() async throws {
        let f = try Fixture()
        defer { f.remove() }
        let repo = try f.project("repo"), store = f.store()
        let file = repo.appendingPathComponent(".qiao.toml")
        store.rememberCheck(["make", "test"], forProjectPath: repo.path)
        for settings in ["# [[checks]]\nconcurrency = 2", "worktree_setup = '''\n[[checks]]\n'''",
                         "[worktree_setup.cache_env]\nchecks = 'subdirectory'"] {
            try settings.write(to: file, atomically: true, encoding: .utf8)
            #expect(store.checkSuggestion(forProjectPath: repo.path).command == "make test")
        }
        try #""checks" = [{ name = "one", command = "true" }]"#.write(to: file, atomically: true, encoding: .utf8)
        #expect(store.checkSuggestion(forProjectPath: repo.path).configurationFile == ".qiao.toml")
        try """
        [[checks]]
        name = "lint"
        command = ["git", "diff", "--check"]
        [[checks]]
        name = "test"
        command = "true"
        """.write(to: file, atomically: true, encoding: .utf8)
        let suggested = store.checkSuggestion(forProjectPath: repo.path)
        #expect(suggested.configurationFile == ".qiao.toml" && suggested.command.isEmpty)
        try await store.createAutoOrchestratedRun(title: "Configured", request: "Check the repository", projectPath: repo.path,
            checkCommand: PipelinePresets.tokenizeCommand(suggested.command), requireModelChoice: true, autoStartDriver: true)
        let record = try #require(store.selectedRun)
        let client = QiaoIPCClient(executableURL: try #require(BackendLocator.resolve()), databaseURL: URL(fileURLWithPath: record.databasePath))
        #expect(store.bannerErrorMessage == nil)
        let config = try #require(try await client.runConfig())
        #expect(config.check.isEmpty && config.project == repo.path)
        #expect(try await client.modelPolicy().awaiting.isEmpty == false)
        _ = try await client.cancel()
        await store.detach()
        await client.close()
    }

    @Test func rolePreferencesFillOnlyUnspecifiedFieldsAndSurviveCatalogChanges() async throws {
        let f = try Fixture()
        defer { f.remove() }
        RoleModelPreference(model: "codex-local", effort: "ultra").save(for: "codex", to: f.defaults)
        RoleModelPreference(model: "claude-local", effort: "high").save(for: "claude", to: f.defaults)
        RoleModelPreference(effort: "ultra").save(for: "agy-cli", to: f.defaults)
        try ModelCatalogConfiguration(source: .native).save(to: f.defaults)
        #expect(RoleModelPreference.load(for: "agy-cli", from: f.defaults).effort == nil)
        let store = f.store()
        let pipeline = PipelineWire(nodes: [
            .init(id: "a", agent: "codex", instruction: "A", role: "plan"),
            .init(id: "b", agent: "claude", instruction: "B", role: "review", model: "explicit", reasoningEffort: "low"),
            .init(id: "c", agent: "agy", instruction: "C", needs: ["a", "b"])
        ])
        try await store.createPipelineRun(title: " Named run ", pipeline: pipeline, request: "Request", projectPath: nil,
                                           checkCommand: [], autoStartDriver: false)
        let record = try #require(store.selectedRun)
        let saved = try await store.extractPipelineDraft(for: record)
        #expect(record.title == "Named run" && record.originalRequest == "Request")
        #expect(saved.nodes[0].model == "codex-local" && saved.nodes[0].reasoningEffort == "ultra")
        #expect(saved.nodes[1].model == "explicit" && saved.nodes[1].reasoningEffort == "low")
        #expect(saved.nodes[2].model == nil && saved.nodes[2].reasoningEffort == nil)
        try await store.createPipelineRun(title: "", pipeline: pipeline, request: "Choose first", projectPath: nil,
                                            checkCommand: [], requireModelChoice: true, autoStartDriver: false)
        #expect(try await store.extractPipelineDraft(for: #require(store.selectedRun)).nodes[0].model == nil)
        RoleModelPreference().save(for: "codex", to: f.defaults)
        #expect(RoleModelPreference.load(for: "codex", from: f.defaults).model == nil)
        #expect(RoleModelPreference.load(for: "claude", from: f.defaults).model == "claude-local")
        RoleModelPreference(effort: "high").save(for: "agy-cli", to: f.defaults)
        try await store.createAutoOrchestratedRun(title: "", request: "Plan", projectPath: nil, checkCommand: [],
                                                 autoStartDriver: false)
        let auto = try #require(store.selectedRun)
        let client = QiaoIPCClient(executableURL: try #require(BackendLocator.resolve()), databaseURL: URL(fileURLWithPath: auto.databasePath))
        let planner = try #require(try await client.snapshot().tasks.first { $0.agent == "agy-cli" })
        #expect(try await client.attempts(task: planner.id).last?.requestedReasoningEffort == "high")
        #expect(auto.title == "Plan" && store.bannerErrorMessage == nil)
        await client.close()
        await store.detach()
    }

    @Test func batchDraftPreservesEditsOnlyForTheSameAgentTaskAndAttempt() throws {
        let f = try Fixture()
        defer { f.remove() }
        RoleModelPreference(model: "preferred", effort: "high").save(for: "codex", to: f.defaults)
        let a = AwaitingModelWire(taskID: 1, agent: "codex", attempt: 1)
        let b = AwaitingModelWire(taskID: 2, agent: "agy-cli", attempt: 3)
        var draft = BatchModelAssignmentState()
        draft.synchronize([a, b], defaults: f.defaults)
        #expect(draft.rows[0].model == .specific("preferred") && draft.rows[0].effort == .specific("high"))
        #expect(draft.rows[1].model == .nativeDefault && draft.rows[1].effort == .inherit)
        draft.rows[0].model = .nativeDefault
        draft.rows[0].effort = .specific("low")
        draft.synchronize([b, a], defaults: f.defaults)
        #expect(draft.rows[1].model == .nativeDefault && draft.rows[1].effort == .specific("low"))
        draft.synchronize([.init(taskID: 1, agent: "codex", attempt: 2)], defaults: f.defaults)
        #expect(draft.rows.count == 1 && draft.rows[0].effort == .specific("high"))
        draft.synchronize([], defaults: f.defaults)
        #expect(draft.rows.isEmpty)
    }

    @Test func batchSubmissionAppliesEachAttemptAndKeepsStaleFailuresRetryable() async throws {
        let f = try Fixture()
        defer { f.remove() }
        let store = f.store()
        try await store.createPipelineRun(title: "", pipeline: .init(nodes: [
            .init(id: "a", agent: "codex", instruction: "a", role: "plan"),
            .init(id: "b", agent: "agy-cli", instruction: "b", role: "plan")
        ]), request: "batch", projectPath: nil, checkCommand: [], requireModelChoice: true, autoStartDriver: false)
        await store.manualRefresh()
        let record = try #require(store.selectedRun)
        let client = QiaoIPCClient(executableURL: try #require(BackendLocator.resolve()), databaseURL: URL(fileURLWithPath: record.databasePath))
        let awaiting = try await client.modelPolicy().awaiting
        try #require(awaiting.count == 2)
        var draft = BatchModelAssignmentState()
        let stale = AwaitingModelWire(taskID: awaiting[0].id, agent: awaiting[0].agent, attempt: 99)
        draft.synchronize([stale, awaiting[1]], defaults: f.defaults)
        draft.rows[1].effort = .specific("high")
        #expect(await store.assignModels(draft.rows, to: UUID()).count == 2)
        let errors = await store.assignModels(draft.rows, to: record.id)
        #expect(Set(errors.keys) == [stale.id])
        let remaining = try await client.modelPolicy().awaiting
        #expect(remaining == [awaiting[0]])
        #expect(try await client.attempts(task: awaiting[1].id).last?.requestedReasoningEffort == "high")
        draft.synchronize(remaining, defaults: f.defaults)
        draft.rows[0].effort = .nativeDefault
        #expect(await store.assignModels(draft.rows, to: record.id).isEmpty)
        #expect(try await client.modelPolicy().awaiting.isEmpty)
        await client.close()
        await store.detach()
    }

    @Test func rerunUsesChosenDatabaseWithFullOriginalRequestAndASeparateRun() async throws {
        let f = try Fixture()
        defer { f.remove() }
        let repo = try f.project("source"), store = f.store()
        let request = String(repeating: "任务目标 ", count: 20) + "\n保留第二行"
        let args = ["make", "two words", ""]
        let pipeline = PipelineWire(nodes: [
            .init(id: "plan", agent: "codex", instruction: "Plan", dispatch: .init(agents: ["codex", "agy"], maxTasks: 2)),
            .init(id: "gate", agent: "integrator", instruction: "Verify", needs: ["plan"])
        ])
        _ = try PipelineDraftAnalyzer.validateStructure(pipeline).get()
        try await store.createPipelineRun(title: "Original", pipeline: pipeline, request: request,
                                           projectPath: repo.path, checkCommand: args, autoStartDriver: false)
        var source = try #require(store.selectedRun)
        try await store.createStandaloneTaskRun(agent: "agy", instruction: "Other prompt", title: "Another inbox")
        let other = try #require(store.selectedRun)
        #expect(other.id != source.id && other.title == "Another inbox")
        source.originalRequest = nil // The sidebar index from older versions had only the shortened title.
        let draft = try await store.draftForRerun(source)
        #expect(draft.projectPath == repo.path && draft.request == request && draft.checkCommand == args)
        // The backend serializes the effective dispatch takeover default in the stored template.
        var storedPipeline = pipeline
        storedPipeline.nodes[0].dispatch?.workerAllowTakeover = false
        #expect(draft.pipeline == storedPipeline)
        #expect(store.selectedRunID == other.id)
        try await store.createPipelineRun(title: "Copy", pipeline: draft.pipeline, request: draft.request,
            projectPath: draft.projectPath, checkCommand: draft.checkCommand, autoStartDriver: false)
        #expect(store.runs.count == 3 && store.selectedRun?.databasePath != source.databasePath)
        #expect(try await store.extractPipelineDraft(for: #require(store.selectedRun)) == storedPipeline)
        #expect(try await store.draftForRerun(other).request == "Other prompt")
        await store.detach()
    }

    @Test func cleanupWireDistinguishesPreviewRemovalSkipsAndPartialErrors() throws {
        let json = #"""
        {"dry_run":false,"planned_worktrees":["/old","/busy"],"planned_refs":["refs/qiao/runs/r"],
         "planned_logs":["/driver.log"],"planned_bytes":6500000000,"removed_worktrees":["/old"],
         "pruned_refs":[],"removed_logs":[],"reclaimed_bytes":4100000000,
         "skipped_active_runs":["/live"],"skipped_runs":{"/copy":"copied_database"},"errors":{"/busy":"changed"}}
        """#
        let receipt = try JSONDecoder().decode(CleanupReport.self, from: Data(json.utf8))
        #expect(!receipt.canClean && receipt.plannedBytes == 6_500_000_000 && receipt.reclaimedBytes == 4_100_000_000)
        #expect(receipt.removedWorktrees == ["/old"] && receipt.skippedActiveRuns == ["/live"])
        #expect(receipt.errors["/busy"] == "changed" && receipt.skippedRuns["/copy"] == "copied_database")
        #expect(receipt.plannedRefs.count == 1 && receipt.prunedRefs.isEmpty && receipt.removedLogs.isEmpty)
    }

    @Test func cleanupInventoryUsesCanonicalPathsAndRejectsSymbolicLinks() throws {
        let f = try Fixture()
        defer { f.remove() }
        let fm = FileManager.default
        let parent = f.root.appendingPathComponent("library")
        let runs = parent.appendingPathComponent("Runs")
        try fm.createDirectory(at: runs, withIntermediateDirectories: true)
        let db = runs.appendingPathComponent("loose.sqlite")
        try Data([1]).write(to: db)
        let linkedDB = runs.appendingPathComponent("linked.sqlite")
        try fm.createSymbolicLink(at: linkedDB, withDestinationURL: db)
        let alias = f.root.appendingPathComponent("alias")
        try fm.createSymbolicLink(at: alias, withDestinationURL: parent)

        let runsViaAlias = alias.appendingPathComponent("Runs")
        let inventory = try RunsDiskInventory.scan(runsViaAlias)
        #expect(inventory.databases.map(\.path) == [db.path])
        _ = try RunsDiskInventory.fileNumber(db)
        #expect(throws: QiaoAPIError.self) { try RunsDiskInventory.fileNumber(linkedDB) }
        #expect(throws: QiaoAPIError.self) { try RunsDiskInventory.fileNumber(runsViaAlias.appendingPathComponent("loose.sqlite")) }
        #expect(throws: QiaoAPIError.self) { try RunsDiskInventory.scan(alias) }
    }

    @Test func cleanupWizardRechecksLockedRunsAndOnlyDeletesConfirmedArtifacts() async throws {
        let f = try Fixture()
        defer { f.remove() }
        let bin = try #require(BackendLocator.resolve()), store = f.store()
        func makeRun(_ name: String, cancelled: Bool) async throws -> (URL, URL) {
            let dir = store.runsDirectory.appendingPathComponent(name)
            let db = dir.appendingPathComponent("run.sqlite")
            let control = dir.appendingPathComponent("run.sqlite.driver")
            try FileManager.default.createDirectory(at: control, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            let client = QiaoIPCClient(executableURL: bin, databaseURL: db)
            _ = try await client.enqueue(agent: "agy", instruction: name)
            if cancelled { _ = try await client.cancel() }
            await client.close()
            let log = control.appendingPathComponent("driver.log")
            try Data(repeating: 1, count: 8192).write(to: log)
            try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: log.path)
            return (db, log)
        }
        let (old, oldLog) = try await makeRun("old", cancelled: true)
        let (archived, archivedLog) = try await makeRun("archived", cancelled: true)
        let (locked, lockedLog) = try await makeRun("locked", cancelled: true)
        let (active, activeLog) = try await makeRun("active", cancelled: false)
        store.runs = [RunRecord(title: "Archived", databasePath: archived.path, workDirPath: "", projectPath: nil,
                                checkCommand: [], isArchived: true),
                      RunRecord(title: "Still active", databasePath: active.path, workDirPath: "", projectPath: nil,
                                checkCommand: [], lastKnownStatus: "completed", isArchived: true)]
        let probe = QiaoIPCClient(executableURL: bin, databaseURL: old)
        let receipt = try await probe.cleanup(dryRun: true, library: store.runsDirectory)
        #expect(receipt.dryRun && receipt.reclaimedBytes == 0 && receipt.removedLogs.isEmpty)
        #expect(Set(receipt.plannedLogs) == Set([oldLog.path, lockedLog.path, archivedLog.path]))
        #expect(try await probe.cleanup(dryRun: true, keepLatestAttempt: true).plannedLogs.isEmpty)
        await probe.close()
        let preview = try await store.previewStorageCleanup()
        #expect(preview.totalBytes >= 32768 && preview.plannedBytes == 24576)
        #expect(preview.candidates.filter { $0.group == .archived }.map(\.database.path) == [archived.path])
        #expect(preview.candidates.filter { $0.group == .cancelled }.count == 2)
        #expect(preview.skipped[active.path] != nil && preview.errors.isEmpty)

        let lock = lockedLog.deletingLastPathComponent().appendingPathComponent("lock")
        let fd = open(lock.path, O_RDWR | O_CREAT, 0o600)
        try #require(fd >= 0)
        defer { close(fd) }
        try #require(flock(fd, LOCK_EX | LOCK_NB) == 0)
        let lockedClient = QiaoIPCClient(executableURL: bin, databaseURL: locked)
        #expect(try await lockedClient.cleanup(dryRun: true).skippedActiveRuns == [locked.path])
        await lockedClient.close()
        let (_, newLog) = try await makeRun("after-preview", cancelled: true)
        let result = try await store.applyStorageCleanup(preview)
        #expect(result.reclaimedBytes == 16384 && result.skipped[locked.path] != nil && result.errors.isEmpty)
        #expect(!FileManager.default.fileExists(atPath: oldLog.path) && !FileManager.default.fileExists(atPath: archivedLog.path))
        for url in [old, archived, activeLog, lockedLog, newLog] { #expect(FileManager.default.fileExists(atPath: url.path)) }
        #expect(try await store.applyStorageCleanup(preview).reclaimedBytes == 0)
    }

    @Test func duplicateRenameEditExportAndDeleteKeepIndependentTemplateFiles() throws {
        let f = try Fixture()
        defer { f.remove() }
        let store = f.store().templateStore
        let original = try store.save(name: "Build", summary: "Check API", symbol: "hammer", pipeline: PipelinePresets.teamPipeline)
        let copy = try store.duplicate(id: original.id)
        let another = try store.duplicate(id: original.id)
        #expect(copy.id != original.id && copy.meta.fileName != original.meta.fileName)
        #expect(copy.meta.symbol == "hammer" && copy.meta.name != another.meta.name)
        let contents = try Data(contentsOf: store.fileURL(for: copy))
        try store.rename(id: copy.id, name: " Review ")
        #expect(try Data(contentsOf: store.fileURL(for: copy)) == contents)
        var pipeline = copy.pipeline
        pipeline.nodes[0].reasoningEffort = "high"
        let edited = try store.save(id: copy.id, name: "Review", summary: "Updated", pipeline: pipeline)
        #expect(edited.meta.symbol == "hammer" && edited.meta.fileName == copy.meta.fileName)
        let export = f.root.appendingPathComponent("export.json")
        try PipelineTemplateStore.export(edited.pipeline, to: export)
        #expect(try PipelineTemplateStore.importPipeline(from: export) == pipeline)
        try store.delete(id: copy.id)
        let reopened = PipelineTemplateStore(customDirectory: store.directoryURL)
        #expect(Set(reopened.templates.map(\.id)) == [original.id, another.id])
        #expect(reopened.templates.first { $0.id == original.id } == original)
        #expect(!FileManager.default.fileExists(atPath: store.fileURL(for: copy).path))
        #expect(FileManager.default.fileExists(atPath: export.path))
    }
}
