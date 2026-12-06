import Foundation
import os

// MARK: - Discovered Unregistered Run & Monitor Protocols

public struct DiscoveredProjectRun: Sendable, Equatable, Hashable, Identifiable {
    public var id: String { canonicalDatabasePath }
    public let canonicalDatabasePath: String
    public let projectPath: String?
    public let base: String?
    public let branch: String?
    public let status: String
    public let taskCounts: [String: UInt64]
    public var requestSummary: String?
    public var latestActivity: String?
    public var createdAt: String?
    public var approved: Bool?
    public var driverState: String?

    public init(
        canonicalDatabasePath: String,
        projectPath: String?,
        base: String?,
        branch: String?,
        status: String,
        taskCounts: [String: UInt64]
    ) {
        self.canonicalDatabasePath = canonicalDatabasePath
        self.projectPath = projectPath
        self.base = base
        self.branch = branch
        self.status = status
        self.taskCounts = taskCounts
    }

    public var displayBranch: String {
        guard let branch else { return "detached" }
        if branch.hasPrefix("refs/heads/") {
            return String(branch.dropFirst("refs/heads/".count))
        }
        return branch
    }

    public var totalTasks: UInt64 {
        taskCounts.values.reduce(0, +)
    }

    public var completedTasks: UInt64 {
        taskCounts["completed"] ?? 0
    }
}

public struct FineInspectedRun: Sendable, Equatable {
    public let snapshot: SnapshotWire
    public let driverStatus: DriverStatusWire?
    public let modelPolicy: ModelPolicyWire?
    public let sessions: [MCPSessionWire]?
    public let failedAttemptNumbers: [Int64: UInt32]

    public init(
        snapshot: SnapshotWire,
        driverStatus: DriverStatusWire?,
        modelPolicy: ModelPolicyWire?,
        sessions: [MCPSessionWire]?,
        failedAttemptNumbers: [Int64: UInt32]
    ) {
        self.snapshot = snapshot
        self.driverStatus = driverStatus
        self.modelPolicy = modelPolicy
        self.sessions = sessions
        self.failedAttemptNumbers = failedAttemptNumbers
    }
}

public protocol RunStatusMonitorDataSource: Sendable {
    func scanProjectRuns(projectPath: String?, libraryPath: String) async throws -> ProjectRunsOverviewWire
    func inspectRunDetails(databasePath: String) async throws -> FineInspectedRun
}

public struct LiveRunStatusDataSource: RunStatusMonitorDataSource {
    public let executableURL: URL
    public let catalogConfiguration: ModelCatalogConfiguration

    public init(executableURL: URL, catalogConfiguration: ModelCatalogConfiguration = .load()) {
        self.executableURL = executableURL
        self.catalogConfiguration = catalogConfiguration
    }

    public func scanProjectRuns(projectPath: String?, libraryPath: String) async throws -> ProjectRunsOverviewWire {
        try await ProjectRunsScanner.scan(
            executableURL: executableURL,
            projectPath: projectPath,
            libraryPath: libraryPath,
            catalogConfiguration: catalogConfiguration
        )
    }

    public func inspectRunDetails(databasePath: String) async throws -> FineInspectedRun {
        let client = QiaoIPCClient(
            executableURL: executableURL,
            databaseURL: URL(fileURLWithPath: databasePath),
            catalogConfiguration: catalogConfiguration
        )
        defer { Task { await client.close() } }

        async let snapTask = client.snapshot()
        async let drvTask = client.driver()
        async let polTask = client.modelPolicy()
        async let sessTask = client.sessions()

        let snap = try await snapTask
        let drv = try? await drvTask
        let pol = try? await polTask
        let sess = try? await sessTask

        var failedAttempts: [Int64: UInt32] = [:]
        for task in snap.tasks where task.status == "failed" {
            if let list = try? await client.attempts(task: task.id),
               let last = list.last {
                failedAttempts[task.id] = last.number
            }
        }
        return FineInspectedRun(
            snapshot: snap,
            driverStatus: drv,
            modelPolicy: pol,
            sessions: sess,
            failedAttemptNumbers: failedAttempts
        )
    }
}

// MARK: - Two-Tier RunStatusMonitor (N2.1 + N2.4, fixing D3 & D4)

public struct RunCoarseSignature: Sendable, Equatable {
    public var status: String
    public var taskCounts: [String: UInt64]
    public var driverState: String?
    public var liveSessions: Int?
    public var latestActivity: String?
    public var approved: Bool?

    public init(
        status: String,
        taskCounts: [String: UInt64],
        driverState: String?,
        liveSessions: Int?
    ) {
        self.status = status
        self.taskCounts = taskCounts
        self.driverState = driverState
        self.liveSessions = liveSessions
    }
}

public struct RunMonitorTickOutput: Sendable, Equatable {
    public var updatedRuns: [RunRecord]
    public var didMutateRuns: Bool
    public var cachedUsagesByRunID: [UUID: RunUsageWire]
    public var discoveredByProjectKey: [String: [DiscoveredProjectRun]]
    public var attentionEvents: [RunAttentionEvent]
}

@MainActor
public final class RunStatusMonitor {
    public static let foregroundIntervalSeconds: UInt64 = 15
    public static let backgroundIntervalSeconds: UInt64 = 30
    public static let maxConcurrentFineInspections = 3

    private static let logger = Logger(subsystem: "dev.qiao.workbench", category: "RunStatusMonitor")

    public private(set) var isProjectRunsSupported = true
    public private(set) var signaturesByCanonicalDB: [String: RunCoarseSignature] = [:]
    public private(set) var cachedUsagesByRunID: [UUID: RunUsageWire] = [:]

    private var wasNeedingIntervention: Set<UUID> = []
    private var seededInterventionIDs: Set<UUID> = []
    private var requiresProjectFilter = false
    private var cycleCounter: Int = 0
    private var tracker: RunAttentionTracker

    public init(now: @escaping @Sendable () -> Date = { Date() }) {
        self.tracker = RunAttentionTracker(now: now)
    }

    public func reset() {
        isProjectRunsSupported = true
        requiresProjectFilter = false
        signaturesByCanonicalDB.removeAll()
        cachedUsagesByRunID.removeAll()
        wasNeedingIntervention.removeAll()
        seededInterventionIDs.removeAll()
        cycleCounter = 0
    }

    /// Executes one monitoring pass over non-selected, non-archived, non-settled runs.
    /// Fallback runs (standalone inboxes, external DBs, or when `project-runs` is unsupported)
    /// execute every `fallbackEveryNCycles` (default `2`, yielding 30s foreground / 60s background).
    public func performTick(
        runs: [RunRecord],
        managedLibraryPath: String,
        externalProjectPaths: [String] = [],
        ignoredDiscoveredDatabases: Set<String>,
        activeViewedRunIDs: Set<UUID>,
        isAppActive: Bool,
        fallbackEveryNCycles: Int = 2,
        dataSource: any RunStatusMonitorDataSource
    ) async -> RunMonitorTickOutput {
        cycleCounter += 1
        let runFallbackThisTick = (fallbackEveryNCycles <= 1) || (cycleCounter % fallbackEveryNCycles == 1)
        let canonicalLibrary = ProjectRunsScanner.canonicalPath(managedLibraryPath)

        // Seed baseline intervention set for runs seen for the first time so pre-existing failed runs
        // at app launch don't spuriously mark unread until an actual transition occurs.
        for run in runs where seededInterventionIDs.insert(run.id).inserted {
            if run.needsAttention {
                wasNeedingIntervention.insert(run.id)
            }
        }

        // Eligible background runs: non-archived, not currently attached in an active pane, and not terminal-settled
        let candidates = runs.filter { run in
            guard !run.isArchived else { return false }
            guard !activeViewedRunIDs.contains(run.id) else { return false }
            if run.lastKnownStatus == "cancelled" { return false }
            if run.lastKnownStatus == "completed" && run.isApproved { return false }
            return true
        }

        let allRegisteredCanonicalDBs = Set(runs.map { ProjectRunsScanner.canonicalPath($0.databasePath) })
        let canonicalIgnored = Set(ignoredDiscoveredDatabases.map { ProjectRunsScanner.canonicalPath($0) })

        var mutableRuns = runs
        var didMutateRuns = false
        var fineInspectionTargets: [RunRecord] = []
        var pendingSignatures: [UUID: (path: String, signature: RunCoarseSignature)] = [:]
        var discoveredByProjectKey: [String: [DiscoveredProjectRun]] = [:]

        // New helpers return all projects (including standalone inboxes) in one bounded scan.
        let overviews = await scanOverviews(library: canonicalLibrary, runs: runs,
                                           externalProjectPaths: externalProjectPaths, dataSource: dataSource)
        // Match older sidebar records that name the same repository through a symlink.
        let knownProjects = Set(runs.compactMap(\.projectPath))
        let displayedPaths = Dictionary(knownProjects.sorted().map { (ProjectRunsScanner.canonicalPath($0), $0) },
                                        uniquingKeysWith: { first, _ in first })
        var samples: [String: ProjectRunWire] = [:]
        for overview in overviews {
            if overview.truncated { Self.logger.debug("project-runs overview truncated") }
            for item in overview.runs {
                let cdb = ProjectRunsScanner.canonicalPath(item.database)
                guard Self.isDatabaseInsideManagedLibrary(canonicalDB: cdb, canonicalLibrary: canonicalLibrary),
                      samples[cdb] == nil else { continue }
                samples[cdb] = item
                guard !allRegisteredCanonicalDBs.contains(cdb), !canonicalIgnored.contains(cdb) else { continue }
                // Older filtered responses carry the project only at the top level.
                let root = item.project ?? overview.project
                let project = root.map { displayedPaths[$0] ?? $0 }
                var discovered = DiscoveredProjectRun(
                    canonicalDatabasePath: cdb, projectPath: project, base: item.base,
                    branch: item.branch, status: item.status, taskCounts: item.taskCounts
                )
                discovered.requestSummary = item.requestSummary
                discovered.latestActivity = item.latestActivity
                discovered.createdAt = item.createdAt
                discovered.approved = item.approved
                discovered.driverState = item.driverState
                discoveredByProjectKey[RunRecord.projectGroupKey(for: project), default: []].append(discovered)
            }
        }

        let truncated = overviews.contains(where: \.truncated)
        for run in candidates {
            let cdb = ProjectRunsScanner.canonicalPath(run.databasePath)
            guard let sampled = samples[cdb] else {
                let useFallback = !isProjectRunsSupported || truncated || run.isImported
                    || (requiresProjectFilter && run.projectPath == nil)
                    || !Self.isDatabaseInsideManagedLibrary(canonicalDB: cdb, canonicalLibrary: canonicalLibrary)
                if useFallback && runFallbackThisTick { fineInspectionTargets.append(run) }
                continue
            }
            // Preserve previous sampled values when `driverState` / `liveSessions` / `usage` are nil
            let prevSig = signaturesByCanonicalDB[cdb]
            var mergedSig = RunCoarseSignature(
                status: sampled.status,
                taskCounts: sampled.taskCounts,
                driverState: sampled.driverState ?? prevSig?.driverState,
                liveSessions: sampled.liveSessions ?? prevSig?.liveSessions
            )
            let hasQueuedTasks = (sampled.taskCounts["queued"] ?? 0) > 0
            let hasClaimedTasks = (sampled.taskCounts["claimed"] ?? 0) > 0
            if hasQueuedTasks || hasClaimedTasks { mergedSig.latestActivity = sampled.latestActivity ?? prevSig?.latestActivity }
            mergedSig.approved = sampled.approved ?? prevSig?.approved
            if let usage = sampled.usage {
                cachedUsagesByRunID[run.id] = usage
            }

            if let idx = mutableRuns.firstIndex(where: { $0.id == run.id }) {
                var updated = mutableRuns[idx]
                updated.lastKnownStatus = sampled.status
                updated.isApproved = sampled.approved ?? updated.isApproved
                updated.sidebarStatus.completed = sampled.taskCounts["completed"] ?? 0
                updated.sidebarStatus.claimed = sampled.taskCounts["claimed"] ?? 0
                updated.sidebarStatus.total = sampled.taskCounts.values.reduce(0, +)
                if let driver = sampled.driverState { updated.sidebarStatus.driverState = driver }
                if updated != mutableRuns[idx] {
                    mutableRuns[idx] = updated
                    didMutateRuns = true
                }
            }

            // A model choice or a question can change without a change in task counts.
            // A question owner can also disappear without a journal event.
            let recheckActive = (hasQueuedTasks || hasClaimedTasks || run.sidebarStatus.awaitingQuestion == true) && runFallbackThisTick
            if prevSig != mergedSig || recheckActive {
                pendingSignatures[run.id] = (cdb, mergedSig)
                fineInspectionTargets.append(run)
            }
        }

        // --- Tier 2: Bounded fine inspection (max concurrency = 3) ---
        let inspectedResults = await Self.inspectBounded(
            targets: fineInspectionTargets,
            maxConcurrency: Self.maxConcurrentFineInspections,
            dataSource: dataSource
        )

        var emittedAttention: [RunAttentionEvent] = []

        for (run, fine) in inspectedResults {
            guard let idx = mutableRuns.firstIndex(where: { $0.id == run.id }) else { continue }
            // Keep retrying a changed run until its per-task attention targets are available.
            if let pending = pendingSignatures[run.id] {
                signaturesByCanonicalDB[pending.path] = pending.signature
            }
            let snap = fine.snapshot
            let previous = mutableRuns[idx]
            mutableRuns[idx].updateStatus(snapshot: snap, driver: fine.driverStatus, models: fine.modelPolicy, sessions: fine.sessions)
            if mutableRuns[idx] != previous { didMutateRuns = true }

            let isFocused = isAppActive && activeViewedRunIDs.contains(run.id)
            let nowNeedsIntervention = mutableRuns[idx].needsAttention

            if nowNeedsIntervention {
                let wasAlreadyNeeding = !wasNeedingIntervention.insert(run.id).inserted
                if !wasAlreadyNeeding && !activeViewedRunIDs.contains(run.id) && !mutableRuns[idx].isUnread {
                    mutableRuns[idx].isUnread = true
                    didMutateRuns = true
                }
            } else {
                wasNeedingIntervention.remove(run.id)
            }

            let freshEvents = tracker.evaluate(
                run: mutableRuns[idx],
                snapshot: snap,
                driverStatus: fine.driverStatus,
                modelPolicy: fine.modelPolicy,
                sessions: fine.sessions,
                attemptNumbers: fine.failedAttemptNumbers,
                isFocusedByOperator: isFocused
            )
            emittedAttention.append(contentsOf: freshEvents)
        }

        return RunMonitorTickOutput(
            updatedRuns: mutableRuns,
            didMutateRuns: didMutateRuns,
            cachedUsagesByRunID: cachedUsagesByRunID,
            discoveredByProjectKey: discoveredByProjectKey,
            attentionEvents: emittedAttention
        )
    }

    // MARK: - Private Helpers

    private func scanOverviews(library: String, runs: [RunRecord], externalProjectPaths: [String],
                               dataSource: any RunStatusMonitorDataSource) async -> [ProjectRunsOverviewWire] {
        guard isProjectRunsSupported else { return [] }
        if !requiresProjectFilter {
            do {
                return [try await dataSource.scanProjectRuns(projectPath: nil, libraryPath: library)]
            } catch ProjectRunsScanError.requiresProject {
                requiresProjectFilter = true
            } catch ProjectRunsScanError.unsupportedSubcommand {
                isProjectRunsSupported = false
                return []
            } catch {
                return []
            }
        }

        let paths = runs.compactMap(\.projectPath) + externalProjectPaths
        let projects = Set(paths.filter { !$0.isEmpty }.map(ProjectRunsScanner.canonicalPath))
        var overviews: [ProjectRunsOverviewWire] = []
        for project in projects.sorted() {
            do {
                overviews.append(try await dataSource.scanProjectRuns(projectPath: project, libraryPath: library))
            } catch ProjectRunsScanError.unsupportedSubcommand {
                isProjectRunsSupported = false
                break
            } catch {
                continue // A missing or inaccessible project should not hide other projects.
            }
        }
        return overviews
    }

    private static func inspectBounded(
        targets: [RunRecord],
        maxConcurrency: Int,
        dataSource: any RunStatusMonitorDataSource
    ) async -> [(RunRecord, FineInspectedRun)] {
        guard !targets.isEmpty else { return [] }
        let limit = max(1, maxConcurrency)

        return await withTaskGroup(of: (Int, RunRecord, FineInspectedRun?).self) { group in
            var nextIndex = 0
            let initialCount = min(limit, targets.count)
            while nextIndex < initialCount {
                let idx = nextIndex
                let target = targets[idx]
                nextIndex += 1
                group.addTask {
                    let res = try? await dataSource.inspectRunDetails(databasePath: target.databasePath)
                    return (idx, target, res)
                }
            }

            var collected: [(Int, RunRecord, FineInspectedRun)] = []
            while let (idx, target, maybeFine) = await group.next() {
                if let fine = maybeFine {
                    collected.append((idx, target, fine))
                }
                if nextIndex < targets.count {
                    let launchIdx = nextIndex
                    let launchTarget = targets[launchIdx]
                    nextIndex += 1
                    group.addTask {
                        let res = try? await dataSource.inspectRunDetails(databasePath: launchTarget.databasePath)
                        return (launchIdx, launchTarget, res)
                    }
                }
            }
            return collected.sorted { $0.0 < $1.0 }.map { ($0.1, $0.2) }
        }
    }

    private static func isDatabaseInsideManagedLibrary(canonicalDB: String, canonicalLibrary: String) -> Bool {
        guard !canonicalLibrary.isEmpty else { return false }
        let prefix = canonicalLibrary.hasSuffix("/") ? canonicalLibrary : (canonicalLibrary + "/")
        return canonicalDB.hasPrefix(prefix)
    }
}
