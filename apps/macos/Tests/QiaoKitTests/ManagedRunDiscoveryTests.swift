import Foundation
import Testing
import os
@testable import QiaoKit

private actor LibrarySource: RunStatusMonitorDataSource {
    let items: [ProjectRunWire]
    let requiresProject: Bool
    private(set) var calls: [String?] = []

    init(items: [ProjectRunWire], requiresProject: Bool = false) {
        self.items = items
        self.requiresProject = requiresProject
    }

    func scanProjectRuns(projectPath: String?, libraryPath: String) throws -> ProjectRunsOverviewWire {
        calls.append(projectPath)
        if requiresProject && projectPath == nil { throw ProjectRunsScanError.requiresProject }
        let matches = items.filter { projectPath == nil || $0.project == projectPath }
        return .init(project: projectPath, library: libraryPath, runs: matches)
    }

    func inspectRunDetails(databasePath: String) throws -> FineInspectedRun {
        throw QiaoAPIError(code: "unavailable", message: "No detail fixture")
    }
}

@Suite struct ManagedRunDiscoveryTests {
    @Test @MainActor func adoptionRespectsIgnoreRemovalAndExistingSelection() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let prefs = try #require(UserDefaults(suiteName: UUID().uuidString))
        let store = WorkbenchStore(customStorageRoot: root, preferences: prefs)
        let library = ProjectRunsScanner.canonicalPath(store.runsDirectory.path)
        let rows = [
            ProjectRunWire(database: library + "/new/run.sqlite", project: "/brand-new", base: "abc", branch: nil,
                           status: "running", taskCounts: ["claimed": 1], requestSummary: "CLI task"),
            ProjectRunWire(database: library + "/solo.db", base: nil, branch: nil, status: "failed", taskCounts: ["failed": 1]),
            ProjectRunWire(database: library + "/done.db", base: nil, branch: nil, status: "completed", taskCounts: ["completed": 1], approved: true),
            ProjectRunWire(database: library + "/ignored.db", base: nil, branch: nil, status: "pending", taskCounts: ["queued": 1]),
            ProjectRunWire(database: root.appendingPathComponent("outside.db").path, base: nil, branch: nil, status: "empty", taskCounts: [:])
        ]
        let source = LibrarySource(items: rows)
        store.ignoreDiscoveredDatabase(rows[3].database)
        #expect(store.autoImportManagedRuns)
        prefs.set(false, forKey: WorkbenchStore.autoImportManagedRunsKey)
        await store.runBackgroundMonitorTick(overrideDataSource: source)
        #expect(store.runs.isEmpty)
        #expect(store.discoveredProjectRuns["/brand-new"]?.count == 1)
        #expect(store.discoveredProjectRuns["__standalone__"]?.count == 2)
        #expect(await source.calls == [nil])

        prefs.set(true, forKey: WorkbenchStore.autoImportManagedRunsKey)
        await store.runBackgroundMonitorTick(overrideDataSource: source)
        let active = try #require(store.runs.first { $0.title == "CLI task" })
        #expect(active.projectPath == "/brand-new" && active.isUnread && active.sidebarStatus.claimed == 1)
        #expect(store.runs.first { $0.databasePath == rows[1].database }?.isUnread == true)
        #expect(store.runs.first { $0.databasePath == rows[2].database }?.isUnread == false)
        #expect(store.runs.count == 3 && store.discoveredProjectRuns.isEmpty && store.selectedRunID == nil)
        store.removeRunFromSidebar(active.id)
        let reopened = WorkbenchStore(customStorageRoot: root, preferences: prefs)
        await reopened.runBackgroundMonitorTick(overrideDataSource: source)
        #expect(Set(reopened.runs.map(\.databasePath)) == [rows[1].database, rows[2].database])
        #expect(reopened.ignoredDiscoveredDatabases == [rows[0].database, rows[3].database])
    }

    @Test @MainActor func olderHelperScansRegisteredAndExternalProjectsOnceEach() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let prefs = try #require(UserDefaults(suiteName: UUID().uuidString))
        prefs.set(false, forKey: WorkbenchStore.autoImportManagedRunsKey)
        let store = WorkbenchStore(customStorageRoot: root, preferences: prefs)
        let external = ProjectRunsScanner.canonicalPath(root.appendingPathComponent("external").path)
        let known = ProjectRunsScanner.canonicalPath(root.appendingPathComponent("known").path)
        store.runs = [.init(title: "Known", databasePath: "/archived.db", workDirPath: "/work", projectPath: known,
                            checkCommand: [], isArchived: true)]
        store.externalAgentProjects = [external, known].map {
            ExternalAgentProject(projectPath: $0, projectName: $0, agents: [], latestBranch: nil, lastActiveAt: .now, sessions: [])
        }
        let item = ProjectRunWire(database: store.runsDirectory.appendingPathComponent("external.db").path,
                                  project: external, base: "abc", branch: nil, status: "pending", taskCounts: [:])
        let source = LibrarySource(items: [item], requiresProject: true)
        await store.runBackgroundMonitorTick(overrideDataSource: source)
        #expect(store.discoveredProjectRuns[RunRecord.projectGroupKey(for: external)]?.count == 1)
        await store.runBackgroundMonitorTick(overrideDataSource: source)
        #expect(await source.calls == [nil, external, known, external, known])
    }

    @Test func directoryCreationTriggersWatcher() async throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try fm.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: root) }
        let notified = OSAllocatedUnfairLock(initialState: false)
        let watcher = try #require(ManagedRunsWatcher(directory: root) { notified.withLock { $0 = true } })
        defer { withExtendedLifetime(watcher) {} }
        try fm.createDirectory(at: root.appendingPathComponent("new-cli-run"), withIntermediateDirectories: false)
        let deadline = ContinuousClock.now + .seconds(5)
        while !notified.withLock({ $0 }) && ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(50)) }
        #expect(notified.withLock { $0 })
    }

    @Test func scannerDistinguishesAnOlderRequiredProjectFromAnUnsupportedSubcommand() async throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try fm.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: root) }
        let binary = root.appendingPathComponent("qiao")
        let script = """
        #!/bin/sh
        echo 'error: the following required arguments were not provided: --project <PROJECT>' >&2
        exit 2
        """
        try script.write(to: binary, atomically: true, encoding: .utf8)
        try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: binary.path)
        await #expect(throws: ProjectRunsScanError.requiresProject) {
            try await ProjectRunsScanner.scan(executableURL: binary, projectPath: nil, libraryPath: root.path)
        }
    }
}
