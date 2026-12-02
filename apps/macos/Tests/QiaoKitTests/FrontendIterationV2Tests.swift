import Foundation
import Testing
@testable import QiaoKit

// MARK: - 1. UTF8ChunkDecoderTests (N1.4 / G1)

@Suite("UTF8ChunkDecoder Streaming Page Boundary Tests")
struct UTF8ChunkDecoderTests {

    @Test("Reassembles multi-byte Chinese and 4-byte emoji split across 16 KiB page boundaries without mojibake")
    func splitAcross16KiBBoundaries() {
        let pageSize = 16 * 1024
        let unit = "阶段校验通过 🧪 正在运行测试套件 🚀 核对候选提交哈希 — "
        let repeated = String(repeating: unit, count: (pageSize * 3) / unit.utf8.count + 17)
        let allBytes = Array(repeated.utf8)
        #expect(allBytes.count > pageSize * 2)

        for shift in 0...3 {
            var decoder = UTF8ChunkDecoder()
            var output = ""
            var index = 0
            let firstChunkSize = pageSize - shift

            let firstEnd = min(allBytes.count, firstChunkSize)
            output += decoder.append(Array(allBytes[0..<firstEnd]))
            index = firstEnd

            while index < allBytes.count {
                let end = min(allBytes.count, index + pageSize)
                output += decoder.append(Array(allBytes[index..<end]))
                index = end
            }
            output += decoder.flush()

            #expect(!output.contains("\u{FFFD}"), "Shift \(shift) must not produce replacement characters")
            #expect(output == repeated)
        }
    }
}

// MARK: - 2. UsageFormattingTests (N1.3 / G2)

@Suite("Token Usage Formatting Contract Tests")
struct UsageFormattingTests {

    @Test("inputTokens is never summed with cacheRead/cacheWrite; nil -> '—', 0 -> '0', partial coverage annotated")
    func usageFormattingRules() {
        let sample = TokenUsageWire(
            inputTokens: 12_500,
            outputTokens: 0,
            cacheReadTokens: 10_000,
            cacheWriteTokens: 1_500
        )

        // Rule 1: input_tokens already includes cached tokens — never sum 12_500 + 10_000 + 1_500!
        let summary = UsageFormatter.attemptSummary(sample)
        #expect(summary.contains(UsageFormatter.formatCount(12_500)))
        #expect(!summary.contains(UsageFormatter.formatCount(24_000)))

        // Rule 2: nil renders as "—", 0 renders as "0"
        #expect(UsageFormatter.formatCount(nil) == "—")
        #expect(UsageFormatter.formatCount(0) == "0")

        // Rule 3: When fieldAttempts < attempts, append "（仅 N 次上报）"
        let partial = UsageFormatter.formatFieldWithCoverage(
            value: 8_400,
            coveredAttempts: 1,
            totalAttempts: 3
        )
        #expect(partial.hasSuffix("（仅 1 次上报）"))

        let full = UsageFormatter.formatFieldWithCoverage(
            value: 8_400,
            coveredAttempts: 3,
            totalAttempts: 3
        )
        #expect(!full.contains("仅"))

        let unreported = UsageFormatter.formatFieldWithCoverage(
            value: nil,
            coveredAttempts: 0,
            totalAttempts: 2
        )
        #expect(unreported == "—")
    }
}

// MARK: - 3. CheckLogStreamTests (N1.4)

@Suite("CheckLogStreamState Incremental Polling & Error Recovery Tests")
struct CheckLogStreamTests {

    @Test("Continues polling from nextOffset while non-terminal, stops on terminal, handles unavailable & operation_failed, and resets on new attempt")
    func checkLogStateMachine() async {
        var stream = CheckLogStreamState(taskID: 4, attempt: 1)

        let chunk1 = Array("line 1\n".utf8)
        let chunk2 = Array("line 2 ✅\n".utf8)

        // 1. Non-terminal ("claimed") with hasMore == false -> advances nextOffset AND keeps polling on next tick
        let supported1 = await stream.poll(isTaskTerminal: false) { _, _, offset, _ in
            if offset == 0 {
                return CheckLogPageWire(
                    task: 4, attempt: 1, status: "claimed", available: true,
                    offset: 0, nextOffset: UInt64(chunk1.count), size: UInt64(chunk1.count),
                    hasMore: false, data: chunk1
                )
            }
            return CheckLogPageWire(
                task: 4, attempt: 1, status: "claimed", available: true,
                offset: offset, nextOffset: offset, size: offset,
                hasMore: false, data: []
            )
        }
        #expect(supported1 == true)
        #expect(stream.availability == .available)
        #expect(stream.text == "line 1\n")
        #expect(stream.nextOffset == UInt64(chunk1.count))
        #expect(stream.reachedTerminalEOF == false)

        // Second tick while still claimed picks up newly appended bytes starting at chunk1.count!
        let expectedEnd = UInt64(chunk1.count + chunk2.count)
        _ = await stream.poll(isTaskTerminal: false) { _, _, offset, _ in
            if offset == UInt64(chunk1.count) {
                return CheckLogPageWire(
                    task: 4, attempt: 1, status: "claimed", available: true,
                    offset: offset, nextOffset: expectedEnd, size: expectedEnd,
                    hasMore: false, data: chunk2
                )
            }
            return CheckLogPageWire(
                task: 4, attempt: 1, status: "claimed", available: true,
                offset: offset, nextOffset: offset, size: offset,
                hasMore: false, data: []
            )
        }
        #expect(stream.text == "line 1\nline 2 ✅\n")
        #expect(stream.nextOffset == expectedEnd)

        // 2. Once task becomes terminal ("completed") and hasMore == false -> marks reachedTerminalEOF and stops calling fetcher
        final class Counter: @unchecked Sendable { var count = 0 }
        let terminalCounter = Counter()
        _ = await stream.poll(isTaskTerminal: true) { _, _, offset, _ in
            terminalCounter.count += 1
            return CheckLogPageWire(
                task: 4, attempt: 1, status: "completed", available: true,
                offset: offset, nextOffset: offset, size: offset,
                hasMore: false, data: []
            )
        }
        #expect(terminalCounter.count == 1)
        #expect(stream.reachedTerminalEOF == true)

        _ = await stream.poll(isTaskTerminal: true) { _, _, offset, _ in
            terminalCounter.count += 1
            return CheckLogPageWire(
                task: 4, attempt: 1, status: "completed", available: true,
                offset: offset, nextOffset: offset, size: offset,
                hasMore: false, data: []
            )
        }
        #expect(terminalCounter.count == 1, "Terminal drained stream must not poll again")

        // 3. New attempt (attempt 2) resets offset to 0 and clears old text!
        stream.reset(forAttempt: 2)
        _ = await stream.poll(isTaskTerminal: false) { _, _, offset, _ in
            #expect(offset == 0)
            return CheckLogPageWire(
                task: 4, attempt: 2, status: "claimed", available: false,
                offset: 0, nextOffset: 0, size: 0,
                hasMore: false, data: []
            )
        }
        #expect(stream.attempt == 2)
        #expect(stream.availability == .unavailable)
        #expect(stream.text.isEmpty)

        // 4. operation_failed halts automatic polling until manual reset
        _ = await stream.poll(isTaskTerminal: false) { _, _, _, _ in
            throw QiaoAPIError(code: "operation_failed", message: "permission denied reading check.log")
        }
        #expect(stream.canContinueAutoPolling == false)
        if case .failed(let msg) = stream.availability {
            #expect(msg.contains("permission denied"))
        } else {
            Issue.record("Expected .failed state on operation_failed")
        }

        let postErrorCounter = Counter()
        _ = await stream.poll(isTaskTerminal: false) { _, _, offset, _ in
            postErrorCounter.count += 1
            return CheckLogPageWire(
                task: 4, attempt: 2, status: "claimed", available: true,
                offset: offset, nextOffset: offset + 9, size: offset + 9,
                hasMore: false, data: Array("recovered".utf8)
            )
        }
        #expect(postErrorCounter.count == 0, "Polling must stay halted after operation_failed")

        stream.reset(forAttempt: 2)
        _ = await stream.poll(isTaskTerminal: false) { _, _, _, _ in
            postErrorCounter.count += 1
            return CheckLogPageWire(
                task: 4, attempt: 2, status: "claimed", available: true,
                offset: 0, nextOffset: 9, size: 9,
                hasMore: false, data: Array("recovered".utf8)
            )
        }
        #expect(postErrorCounter.count == 1)
        #expect(stream.text == "recovered")
    }
}

// MARK: - 4. RunAttentionTracker 60s Grace Period Tests (D6)

@Suite("RunAttentionTracker 60s MCP Grace Period Tests")
struct RunAttentionGracePeriodTests {

    @Test("awaiting_mcp waits 60s before firing once, and suppresses duplicate alerts afterwards")
    func awaitingMCPGracePeriod() {
        final class MockClock: @unchecked Sendable {
            var current = Date(timeIntervalSince1970: 1_700_000_000)
        }
        let clock = MockClock()
        var tracker = RunAttentionTracker(now: { clock.current })

        let run = RunRecord(
            title: "MCP Grace Test",
            databasePath: "/tmp/mcp/tasks.db",
            workDirPath: "/tmp/mcp/work",
            projectPath: "/tmp/repo",
            checkCommand: [],
            lastKnownStatus: "running"
        )
        let snap = SnapshotWire(
            project: nil,
            tasks: [TaskWire(id: 1, agent: "agy", instruction: "Task [plan]\nPlan", status: "queued", token: nil, result: nil)],
            edges: [],
            status: "running",
            cursor: 1,
            approval: nil
        )

        // t = 0s: first observed -> no notification yet
        let at0 = tracker.evaluate(
            run: run, snapshot: snap, driverStatus: nil, modelPolicy: nil, sessions: [], isFocusedByOperator: false
        )
        #expect(at0.isEmpty)

        // t = 59s: still inside 60s grace window -> no notification
        clock.current = clock.current.addingTimeInterval(59)
        let at59 = tracker.evaluate(
            run: run, snapshot: snap, driverStatus: nil, modelPolicy: nil, sessions: [], isFocusedByOperator: false
        )
        #expect(at59.isEmpty)

        // t = 60s: grace period elapsed -> fires exactly once!
        clock.current = clock.current.addingTimeInterval(1)
        let at60 = tracker.evaluate(
            run: run, snapshot: snap, driverStatus: nil, modelPolicy: nil, sessions: [], isFocusedByOperator: false
        )
        #expect(at60.count == 1)
        #expect(at60[0].dedupKey == "awaiting_mcp:\(run.id.uuidString):1")

        // t = 90s: already delivered -> suppressed
        clock.current = clock.current.addingTimeInterval(30)
        let at90 = tracker.evaluate(
            run: run, snapshot: snap, driverStatus: nil, modelPolicy: nil, sessions: [], isFocusedByOperator: false
        )
        #expect(at90.isEmpty)
    }
}

// MARK: - 5. CapabilityDetectionTests (G6)

@Suite("Backend Capability Detection & Silent Downgrade Tests")
struct CapabilityDetectionTests {

    @Test("Unknown IPC op removes capability silently without setting bannerErrorMessage")
    @MainActor
    func silentCapabilityDowngrade() async throws {
        let store = WorkbenchStore(preview: true)
        #expect(store.backendCapabilities.contains(.activity))
        #expect(store.backendCapabilities.contains(.usage))

        let result: Int? = await store.performCapabilityCall(.activity) {
            throw QiaoAPIError(
                code: "invalid_request",
                message: "unknown variant `activity`, expected one of `snapshot`, `events`, `attempts`"
            )
        }
        #expect(result == nil)
        #expect(!store.backendCapabilities.contains(.activity))
        #expect(store.backendCapabilities.contains(.usage))
        #expect(store.bannerErrorMessage == nil)

        // Genuine operational errors must NOT disable the capability
        let opResult: Int? = await store.performCapabilityCall(.usage) {
            throw QiaoAPIError(code: "operation_failed", message: "database locked")
        }
        #expect(opResult == nil)
        #expect(store.backendCapabilities.contains(.usage))
    }
}

// MARK: - 6. RunStatusMonitorTests (N2.1 / N2.4 / D3 / D4)

private actor MockMonitorDataSource: RunStatusMonitorDataSource {
    var overviewsByProject: [String: ProjectRunsOverviewWire] = [:]
    var detailsByDB: [String: FineInspectedRun] = [:]
    var fineInspectionDelayMs: UInt64 = 0

    private(set) var scanCalls: Int = 0
    private(set) var inspectCallsByDB: [String: Int] = [:]
    private var activeInspections: Int = 0
    private(set) var peakConcurrentInspections: Int = 0

    func setOverview(_ overview: ProjectRunsOverviewWire, for project: String) {
        overviewsByProject[ProjectRunsScanner.canonicalPath(project)] = overview
    }

    func setDetails(_ details: FineInspectedRun, for db: String) {
        detailsByDB[db] = details
    }

    func setDelayMs(_ ms: UInt64) {
        fineInspectionDelayMs = ms
    }

    func scanProjectRuns(projectPath: String?, libraryPath: String) async throws -> ProjectRunsOverviewWire {
        scanCalls += 1
        guard let projectPath else { throw ProjectRunsScanError.requiresProject }
        let canonical = ProjectRunsScanner.canonicalPath(projectPath)
        if let found = overviewsByProject[canonical] ?? overviewsByProject[projectPath] {
            return found
        }
        return ProjectRunsOverviewWire(project: canonical, library: libraryPath, runs: [])
    }

    func inspectRunDetails(databasePath: String) async throws -> FineInspectedRun {
        activeInspections += 1
        peakConcurrentInspections = max(peakConcurrentInspections, activeInspections)
        inspectCallsByDB[databasePath, default: 0] += 1
        if fineInspectionDelayMs > 0 {
            try? await Task.sleep(for: .milliseconds(fineInspectionDelayMs))
        }
        activeInspections -= 1
        let canonical = ProjectRunsScanner.canonicalPath(databasePath)
        if let found = detailsByDB[canonical] ?? detailsByDB[databasePath] {
            return found
        }
        return FineInspectedRun(
            snapshot: SnapshotWire(project: nil, tasks: [], edges: [], status: "running", cursor: 0, approval: nil),
            driverStatus: nil,
            modelPolicy: nil,
            sessions: [],
            failedAttemptNumbers: [:]
        )
    }
}

@Suite("RunStatusMonitor Two-Tier Concurrency & State Sync Tests")
struct RunStatusMonitorTests {

    @Test @MainActor func backgroundAttentionClearsWhenModelDriverAndSessionRecover() async throws {
        let source = MockMonitorDataSource()
        let monitor = RunStatusMonitor()
        let library = "/tmp/qiao-status-library", project = "/tmp/qiao-status-project"
        let database = library + "/first/run.sqlite"
        let run = RunRecord(title: "Background", databasePath: database, workDirPath: library + "/work", projectPath: project, checkCommand: [])
        let tasks = [TaskWire(id: 1, agent: "agy", instruction: "Plan", status: "queued", token: nil, result: nil),
                     TaskWire(id: 2, agent: "codex", instruction: "Code", status: "queued", token: nil, result: nil)]
        let snapshot = SnapshotWire(project: nil, tasks: tasks, edges: [], status: "pending", cursor: 2, approval: nil)
        func observe(_ runs: [RunRecord], driver: String, awaiting: [AwaitingModelWire], sessions: [MCPSessionWire]) async -> RunRecord? {
            let item = ProjectRunWire(database: database, base: "abc", branch: nil, status: "pending",
                                      taskCounts: ["queued": 2], driverState: driver, liveSessions: sessions.count)
            await source.setOverview(.init(project: project, library: library, runs: [item]), for: project)
            await source.setDetails(.init(snapshot: snapshot, driverStatus: nil, modelPolicy: .init(requireChoice: true, awaiting: awaiting),
                                          sessions: sessions, failedAttemptNumbers: [:]), for: database)
            let result = await monitor.performTick(runs: runs, managedLibraryPath: library, ignoredDiscoveredDatabases: [],
                                                   activeViewedRunIDs: [], isAppActive: true, dataSource: source)
            return result.updatedRuns.first
        }
        let waiting = try #require(await observe([run], driver: "interrupted", awaiting: [.init(taskID: 2, agent: "codex", attempt: 1)], sessions: []))
        #expect(waiting.attentionReasons == [.interrupted, .awaitingModel, .waitingMCP])
        #expect(waiting.isUnread && waiting.sidebarStatus.total == 2)
        let online = MCPSessionWire(sessionID: "sid", agent: "agy", clientName: "test", source: "mcp-stdio", connectedAtMs: 1, lastSeenMs: 1)
        let recovered = try #require(await observe([waiting], driver: "running", awaiting: [], sessions: [online]))
        #expect(!recovered.needsAttention && recovered.isUnread)
    }

    @Test("Skips unchanged signatures, caps fine inspections at <= 3, preserves nil optional fields, updates unread/status, and discovers unregistered runs")
    @MainActor
    func twoTierMonitorBehavior() async throws {
        let mock = MockMonitorDataSource()
        await mock.setDelayMs(25)

        let libraryPath = "/tmp/qiao-mock-lib"
        let projectPath = "/tmp/qiao-mock-repo"

        var runs: [RunRecord] = (1...6).map { i in
            RunRecord(
                title: "Run \(i)",
                databasePath: "\(libraryPath)/run-\(i)/tasks.db",
                workDirPath: "\(libraryPath)/run-\(i)/work",
                projectPath: projectPath,
                checkCommand: [],
                lastKnownStatus: "running",
                isApproved: false,
                isUnread: false
            )
        }
        let standaloneRun = RunRecord(
            title: "Standalone",
            databasePath: "\(libraryPath)/standalone/tasks.db",
            workDirPath: "\(libraryPath)/standalone/work",
            projectPath: nil,
            checkCommand: [],
            lastKnownStatus: "running"
        )
        runs.append(standaloneRun)

        var projectRunWires: [ProjectRunWire] = (1...6).map { i in
            ProjectRunWire(
                database: "\(libraryPath)/run-\(i)/tasks.db",
                base: "aaaaaaa",
                branch: "refs/heads/main",
                status: i == 1 ? "failed" : "running",
                taskCounts: ["claimed": 1],
                driverState: "running",
                liveSessions: 1,
                usage: nil
            )
        }
        projectRunWires.append(
            ProjectRunWire(
                database: "\(libraryPath)/cli-unregistered/tasks.db",
                base: "aaaaaaa",
                branch: "refs/heads/feat/cli",
                status: "completed",
                taskCounts: ["completed": 3],
                driverState: "completed",
                liveSessions: 0,
                usage: nil
            )
        )

        await mock.setOverview(
            ProjectRunsOverviewWire(
                project: projectPath,
                library: libraryPath,
                runs: projectRunWires,
                unbound: 1,
                truncated: false
            ),
            for: projectPath
        )

        let failedSnap = SnapshotWire(
            project: ProjectWire(root: projectPath, base: "aaaaaaa", branch: "refs/heads/main"),
            tasks: [TaskWire(id: 2, agent: "codex", instruction: "Task [code]\nFix", status: "failed", token: nil, result: "compile error")],
            edges: [],
            status: "failed",
            cursor: 3,
            approval: nil
        )
        await mock.setDetails(
            FineInspectedRun(
                snapshot: failedSnap,
                driverStatus: DriverStatusWire(state: "completed", mode: nil, pid: nil, startedAt: nil, endedAt: nil, error: nil, log: ""),
                modelPolicy: nil,
                sessions: [],
                failedAttemptNumbers: [2: 1]
            ),
            for: "\(libraryPath)/run-1/tasks.db"
        )

        let monitor = RunStatusMonitor()

        // Tick 1: All 6 project runs have unseen signatures -> inspected with concurrency capped <= 3!
        let tick1 = await monitor.performTick(
            runs: runs,
            managedLibraryPath: libraryPath,
            ignoredDiscoveredDatabases: [],
            activeViewedRunIDs: [],
            isAppActive: true,
            dataSource: mock
        )

        let peak = await mock.peakConcurrentInspections
        #expect(peak <= 3, "Fine inspection concurrency must never exceed 3 (actual: \(peak))")

        let updatedRuns1 = tick1.updatedRuns
        #expect(tick1.didMutateRuns == true)
        let updatedRun1 = try #require(updatedRuns1.first { $0.title == "Run 1" })
        #expect(updatedRun1.lastKnownStatus == "failed")
        #expect(updatedRun1.isUnread == true)
        #expect(tick1.attentionEvents.count == 1)

        let groupKey = runs[0].projectGroupKey
        #expect(tick1.discoveredByProjectKey[groupKey]?.count == 1)
        #expect(tick1.discoveredByProjectKey[groupKey]?.first?.displayBranch == "feat/cli")

        let standaloneCalls1 = await mock.inspectCallsByDB[standaloneRun.databasePath] ?? 0
        #expect(standaloneCalls1 == 1)

        // Tick 2: Coarse overview returns nil for driverState & liveSessions -> previous values preserved, ZERO re-inspections!
        let nilOptionalWires: [ProjectRunWire] = (1...6).map { i in
            ProjectRunWire(
                database: "\(libraryPath)/run-\(i)/tasks.db",
                base: "aaaaaaa",
                branch: "refs/heads/main",
                status: i == 1 ? "failed" : "running",
                taskCounts: ["claimed": 1],
                driverState: nil,
                liveSessions: nil,
                usage: nil
            )
        }
        await mock.setOverview(
            ProjectRunsOverviewWire(
                project: projectPath,
                library: libraryPath,
                runs: nilOptionalWires,
                unbound: 1,
                truncated: false
            ),
            for: projectPath
        )

        let beforeTick2Run2Calls = await mock.inspectCallsByDB["\(libraryPath)/run-2/tasks.db"] ?? 0
        _ = await monitor.performTick(
            runs: updatedRuns1,
            managedLibraryPath: libraryPath,
            ignoredDiscoveredDatabases: [],
            activeViewedRunIDs: [],
            isAppActive: true,
            dataSource: mock
        )
        let afterTick2Run2Calls = await mock.inspectCallsByDB["\(libraryPath)/run-2/tasks.db"] ?? 0
        #expect(afterTick2Run2Calls == beforeTick2Run2Calls, "Nil driverState/liveSessions must preserve previous values and skip fine inspection")
    }
}

// MARK: - 7. ProjectRunsScanner Live Integration Tests (N2.1 / G5)

@Suite("ProjectRunsScanner Live CLI Integration Tests")
struct ProjectRunsScannerTests {

    @Test("Scans real qiao project-runs with canonicalized /var -> /private/var paths and matches runs")
    @MainActor func liveProjectRunsScan() async throws {
        guard let qiaoURL = BackendLocator.resolve() else {
            return
        }

        let fm = FileManager.default
        let rawRoot = URL(fileURLWithPath: NSTemporaryDirectory(), isDirectory: true)
            .appendingPathComponent("qiao-scanner-test-\(UUID().uuidString)", isDirectory: true)
        let repoDir = rawRoot.appendingPathComponent("repo", isDirectory: true)
        let libraryDir = rawRoot.appendingPathComponent("Runs", isDirectory: true)
        try fm.createDirectory(at: repoDir, withIntermediateDirectories: true)
        try fm.createDirectory(at: libraryDir, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: rawRoot) }

        try runProcess("/usr/bin/git", ["-C", repoDir.path, "init", "-b", "main"])
        try runProcess("/usr/bin/git", ["-C", repoDir.path, "config", "user.email", "test@qiao.local"])
        try runProcess("/usr/bin/git", ["-C", repoDir.path, "config", "user.name", "Qiao Test"])
        try Data("hello\n".utf8).write(to: repoDir.appendingPathComponent("README.md"))
        try runProcess("/usr/bin/git", ["-C", repoDir.path, "add", "README.md"])
        try runProcess("/usr/bin/git", ["-C", repoDir.path, "commit", "-m", "init"])

        let run1DB = libraryDir.appendingPathComponent("r1/tasks.db")
        let run2DB = libraryDir.appendingPathComponent("r2/tasks.db")
        let unboundDB = libraryDir.appendingPathComponent("unbound/tasks.db")
        for db in [run1DB, run2DB, unboundDB] {
            try fm.createDirectory(at: db.deletingLastPathComponent(), withIntermediateDirectories: true)
        }

        let c1 = QiaoIPCClient(executableURL: qiaoURL, databaseURL: run1DB)
        _ = try await c1.submit(pipeline: PipelinePresets.teamPipeline, request: "First run", projectPath: repoDir.path)
        await c1.close()

        let c2 = QiaoIPCClient(executableURL: qiaoURL, databaseURL: run2DB)
        _ = try await c2.submit(pipeline: PipelinePresets.teamPipeline, request: "Second run", projectPath: repoDir.path)
        await c2.close()

        let cUnbound = QiaoIPCClient(executableURL: qiaoURL, databaseURL: unboundDB)
        _ = try await cUnbound.enqueue(agent: "agy", instruction: "Standalone inbox task")
        await cUnbound.close()

        let overview = try await ProjectRunsScanner.scan(
            executableURL: qiaoURL,
            projectPath: repoDir.path,
            libraryPath: libraryDir.path
        )

        #expect(overview.runs.count == 2)
        #expect(overview.unbound == 1)
        #expect(Set(overview.runs.compactMap(\.requestSummary)) == ["First run", "Second run"])
        #expect(overview.runs.allSatisfy { $0.createdAt != nil && $0.latestActivity != nil && $0.approved == false })

        let all = try await ProjectRunsScanner.scan(executableURL: qiaoURL, projectPath: nil, libraryPath: libraryDir.path)
        #expect(all.project == nil && all.runs.count == 3)
        #expect(all.runs.filter { $0.project == ProjectRunsScanner.canonicalPath(repoDir.path) }.count == 2)
        let standalone = try #require(all.runs.first { $0.project == nil })
        #expect(standalone.database == ProjectRunsScanner.canonicalPath(unboundDB.path))
        #expect(standalone.base == nil && standalone.branch == nil)

        let prefs = try #require(UserDefaults(suiteName: UUID().uuidString))
        let store = WorkbenchStore(customStorageRoot: rawRoot, preferences: prefs)
        await store.runBackgroundMonitorTick(overrideDataSource: LiveRunStatusDataSource(executableURL: qiaoURL))
        #expect(Set(store.runs.map(\.databasePath)) == Set(all.runs.map(\.database)))
        #expect(store.runs.allSatisfy(\.isUnread) && store.selectedRunID == nil)

        let scannedCanonicalDBs = Set(overview.runs.map { ProjectRunsScanner.canonicalPath($0.database) })
        #expect(scannedCanonicalDBs.contains(ProjectRunsScanner.canonicalPath(run1DB.path)))
        #expect(scannedCanonicalDBs.contains(ProjectRunsScanner.canonicalPath(run2DB.path)))
    }

    private func runProcess(_ launchPath: String, _ args: [String]) throws {
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: launchPath)
        proc.arguments = args
        let pipe = Pipe()
        proc.standardOutput = pipe
        proc.standardError = pipe
        try proc.run()
        proc.waitUntilExit()
        if proc.terminationStatus != 0 {
            let out = String(decoding: pipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
            Issue.record("Process \(launchPath) \(args) failed (\(proc.terminationStatus)): \(out)")
        }
    }
}

// MARK: - 9. External Agent Workspace & Session Discovery Tests

import SQLite3

@Suite("Run inspector backend contracts")
struct RunInspectorContractTests {
    @Test("Approval uses the published task and revision even when another integration has a higher ID")
    func approvalTarget() {
        let tasks = [2, 4].map {
            TaskWire(id: Int64($0), agent: "integrator", instruction: "Check", status: "completed", token: nil, result: nil)
        }
        var snapshot = SnapshotWire(project: nil, tasks: tasks, edges: [], status: "completed", cursor: 6, approval: nil)
        #expect(snapshot.approvalTask(events: []) == nil)
        snapshot.activeReviewRevision = 3
        snapshot.activeReviewTaskID = 2
        #expect(snapshot.approvalTask(events: [])?.id == 2)
        snapshot.activeReviewTaskID = nil
        #expect(snapshot.approvalTask(events: []) == nil)
        let event = RunEventWire(seq: 6, taskID: 2, kind: "review_ready", status: "r3", timestamp: "")
        #expect(snapshot.approvalTask(events: [event])?.id == 2)
    }
}

@Suite("ExternalAgentDiscovery Read-Only Local Agent Scanning Tests")
struct ExternalAgentDiscoveryTests {

    @Test("Reads older Codex databases without optional columns, and skips relative directories")
    func olderCodexDatabase() async throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("qiao-codex-old-\(UUID())")
        try fm.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: root) }
        let database = root.appendingPathComponent("state_5.sqlite")
        try executeSQL(at: database.path, statements: [
            "CREATE TABLE threads (id TEXT, cwd TEXT, title TEXT, updated_at INTEGER, archived INTEGER, source TEXT)",
            """
            INSERT INTO threads VALUES
                ('thread-1', '/Users/demo/Developer/Demo', 'First change', 100, 0, 'cli'),
                ('thread-2', '/Users/demo/Developer/Demo', 'Archived', 200, 1, 'cli'),
                ('thread-3', 'relative', 'Wrong directory', 300, 0, 'cli')
            """
        ])
        let projects = await ExternalAgentDiscovery.scan(roots: .init(
            codexDirectory: root, claudeDirectory: root, antigravityDirectory: root, requireDirectoryExists: false
        ))
        #expect(projects.map(\.projectPath) == ["/Users/demo/Developer/Demo"])
        #expect(projects.first?.sessions.map(\.id) == ["thread-1"])
    }

    @Test("Discovers and groups Codex, Antigravity, and Claude Code sessions by repository without mutating stores")
    func multiAgentReadOnlyDiscovery() async throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("qiao-ext-discovery-\(UUID().uuidString)", isDirectory: true)
        let codexDir = root.appendingPathComponent(".codex", isDirectory: true)
        let claudeDir = root.appendingPathComponent(".claude", isDirectory: true)
        let claudeProjectsDir = claudeDir.appendingPathComponent("projects", isDirectory: true)
        let agyDir = root.appendingPathComponent(".gemini/antigravity", isDirectory: true)
        try fm.createDirectory(at: codexDir, withIntermediateDirectories: true)
        try fm.createDirectory(at: claudeProjectsDir.appendingPathComponent("demo-slug"), withIntermediateDirectories: true)
        try fm.createDirectory(at: agyDir, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: root) }

        let repoA = "/Users/demo/Developer/Qiao"
        let repoB = "/Users/demo/Developer/FYP"

        // 1. Seed Codex SQLite + session_index.jsonl (including a subagent thread that must be ignored)
        let codexDBPath = codexDir.appendingPathComponent("state_5.sqlite").path(percentEncoded: false)
        try executeSQL(
            at: codexDBPath,
            statements: [
                """
                CREATE TABLE threads (
                    id TEXT PRIMARY KEY,
                    updated_at INTEGER NOT NULL,
                    source TEXT NOT NULL,
                    cwd TEXT NOT NULL,
                    title TEXT NOT NULL,
                    name TEXT,
                    first_user_message TEXT NOT NULL DEFAULT '',
                    archived INTEGER NOT NULL DEFAULT 0,
                    git_branch TEXT,
                    model TEXT,
                    attached_thread_parent_id TEXT
                );
                """,
                """
                INSERT INTO threads VALUES (
                    'codex-main-1', 1795400100, 'vscode', '\(repoA)',
                    '# Files mentioned:\n- foo.rs\n## My request:\nRefactor IPC review revision handling',
                    NULL, '', 0, 'main', 'gpt-5.3-codex', NULL
                );
                """,
                """
                INSERT INTO threads VALUES (
                    'codex-indexed-2', 1795400200, 'cli', '\(repoB)',
                    'Raw verbose prompt', NULL, '', 0, 'feat/closed-loop', 'gpt-5.3-codex', NULL
                );
                """,
                """
                INSERT INTO threads VALUES (
                    'codex-subagent-ignored', 1795400999, '{"subagent":{"other":"guardian"}}', '\(repoA)',
                    'Internal guardian check', NULL, '', 0, 'main', 'gpt-5.3-codex', NULL
                );
                """
            ]
        )
        let indexJSONL = """
        {"id":"codex-indexed-2","thread_name":"实施闭环架构四阶段"}
        """
        try Data(indexJSONL.utf8).write(to: codexDir.appendingPathComponent("session_index.jsonl"))

        // 2. Seed Antigravity conversation_summaries.db
        let agyDBPath = agyDir.appendingPathComponent("conversation_summaries.db").path(percentEncoded: false)
        try executeSQL(
            at: agyDBPath,
            statements: [
                """
                CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY,
                    title TEXT,
                    preview TEXT,
                    last_modified_time TEXT,
                    workspace_uris TEXT,
                    status TEXT,
                    killed INTEGER DEFAULT 0,
                    nesting_depth INTEGER DEFAULT 0
                );
                """,
                """
                INSERT INTO conversation_summaries VALUES (
                    'agy-conv-1', '横向管线与 Magpie 风格设置升级', '',
                    '2026-11-23 19:10:00.000000+00:00',
                    '["file://\(repoA)"]', 'CASCADE_RUN_STATUS_RUNNING',
                    0, 0
                );
                """
            ]
        )

        // 3. Seed Claude Code JSONL session
        let claudeLine = """
        {"type":"user","sessionId":"claude-sess-1","cwd":"\(repoB)","gitBranch":"feat/closed-loop","timestamp":"2026-11-23T18:30:00Z","message":{"role":"user","content":"Check state machine edge transitions"}}
        """
        try Data((claudeLine + "\n").utf8).write(
            to: claudeProjectsDir.appendingPathComponent("demo-slug/claude-sess-1.jsonl")
        )

        let discovered = await ExternalAgentDiscovery.scan(
            roots: ExternalAgentDiscovery.SearchRoots(
                codexDirectory: codexDir,
                claudeDirectory: claudeDir,
                antigravityDirectory: agyDir,
                requireDirectoryExists: false
            )
        )

        #expect(discovered.count == 2)

        let qiaoProject = try #require(discovered.first { $0.projectPath == repoA })
        #expect(qiaoProject.sessions.count == 2, "Subagent thread must be excluded")
        #expect(qiaoProject.sessions.contains { $0.agent == "agy" && $0.isRunning })
        #expect(qiaoProject.sessions.contains {
            $0.agent == "codex" && $0.title == "Refactor IPC review revision handling"
        })

        let fypProject = try #require(discovered.first { $0.projectPath == repoB })
        #expect(fypProject.sessions.count == 2)
        #expect(fypProject.sessions.contains { $0.agent == "codex" && $0.title == "实施闭环架构四阶段" })
        #expect(fypProject.sessions.contains { $0.agent == "claude" && $0.title == "Check state machine edge transitions" })
    }

    private func executeSQL(at path: String, statements: [String]) throws {
        var db: OpaquePointer?
        guard sqlite3_open(path, &db) == SQLITE_OK, let db else {
            Issue.record("Failed to create test sqlite DB at \(path)")
            return
        }
        defer { sqlite3_close(db) }
        for sql in statements {
            if sqlite3_exec(db, sql, nil, nil, nil) != SQLITE_OK {
                let msg = String(cString: sqlite3_errmsg(db))
                Issue.record("SQL failed: \(msg)")
            }
        }
    }
}
