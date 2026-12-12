import Foundation

extension WorkbenchStore {
    // MARK: - Capability Detection Helper (N1.1)

    nonisolated public static func isUnsupportedOperationError(_ error: any Error) -> Bool {
        (error as? QiaoAPIError)?.isUnsupportedOperation == true
    }

    /// Invokes a capability-gated operation; if the backend binary is older and reports an unknown variant,
    /// removes `capability` from `backendCapabilities` silently without setting `bannerErrorMessage`.
    @discardableResult
    public func performCapabilityCall<T>(
        _ capability: BackendCapability,
        _ work: () async throws -> T
    ) async -> T? {
        guard backendCapabilities.contains(capability) else { return nil }
        let client = activeClient
        do {
            return try await work()
        } catch {
            if activeClient === client, Self.isUnsupportedOperationError(error) {
                backendCapabilities.remove(capability)
            }
            return nil
        }
    }

    // MARK: - Live Run Attachment & Cursor Sync

    func resetAttachment() {
        pollTask?.cancel()
        pollTask = nil
        if let oldClient = activeClient {
            activeClient = nil
            if isPerformingAction { retiredClients.append(oldClient) }
            else { Task { await oldClient.close() } }
        }
        snapshot = nil
        driverStatus = nil
        driverLogTail = nil
        savedRunConfig = nil
        modelPolicy = nil
        modelCatalogs = [:]
        modelCatalogErrors = [:]
        inventory = nil
        sessions = []
        hasSessionSample = false
        events = []
        runQuestions = []
        needsQuestionHistory = true
        loadingTaskQuestions = []
        runUsage = nil
        collisionReport = nil
        nextCollisionCheck = nil
        nextCoordCheck = nil
        taskGuidance = [:]
        reviewVerdicts = []
        reviewVerdictsCursor = nil
        healStatus = nil
        taskActivityStreams = [:]
        taskCheckLogStreams = [:]
        selectedTaskID = nil
        taskAttempts = [:]
        taskReviews = [:]
        conflictInfoByTask = [:]
        failedConflictResolutions = [:]
        contractLocks = nil
        reclaimedWorktrees = [:]
        queuedTaskReadiness = nil
        dispatchPlans = [:]
        liveTaskWork = [:]
        isLoadingReview = false
        bannerErrorMessage = nil
    }

    public func attachToSelectedRun() async {
        if let activeClient {
            await refreshRun(using: activeClient, full: true)
            return
        }
        guard let run = selectedRun else {
            await refreshEnvironmentDiagnostics()
            return
        }
        guard let bin = resolvedExecutableURL else {
            bannerErrorMessage = "未找到 qiao 可执行文件，请在「设置 (⌘,)」中指定路径或先运行 cargo build。"
            return
        }

        let client = QiaoIPCClient(
            executableURL: bin,
            databaseURL: URL(fileURLWithPath: run.databasePath)
        )
        activeClient = client

        await refreshRun(using: client, full: true)
        guard activeClient === client else { return }

        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                let isBusy = self?.snapshot?.status == "running"
                    || self?.snapshot?.status == "pending"
                    || self?.driverStatus?.state == "running"
                    || self?.driverStatus?.state == "starting"
                let sleepNs: UInt64 = isBusy ? 650_000_000 : 2_000_000_000
                try? await Task.sleep(nanoseconds: sleepNs)
                if Task.isCancelled { break }
                await self?.refreshRun(using: client, full: false)
            }
        }
    }

    public func manualRefresh() async {
        guard let activeClient else {
            await attachToSelectedRun()
            return
        }
        await refreshRun(using: activeClient, full: true)
    }

    public func reloadBackendConfiguration() async {
        backendCapabilities = Set(BackendCapability.allCases)
        coordination.reset()
        resetHubClient()
        statusMonitor.reset()
        resetAttachment()
        refreshExecutableLocation()
        await attachToSelectedRun()
        await refreshEnvironmentDiagnostics()
    }

    /// Historical activity rows need archived results even when the inspector is closed.
    public func loadActivityAttempts(taskID: Int64) async {
        guard taskAttempts[taskID] == nil, let client = activeClient,
              let cursor = snapshot?.cursor, !Task.isCancelled else { return }
        guard let attempts = try? await client.attempts(task: taskID),
              activeClient === client, snapshot?.cursor == cursor, !Task.isCancelled,
              taskAttempts[taskID] == nil else { return }
        taskAttempts[taskID] = attempts
    }

    /// Loads review evidence for one task without changing the selection.
    public func loadReview(taskID: Int64) async {
        guard let activeClient,
              let task = snapshot?.tasks.first(where: { $0.id == taskID }), task.isReviewableGitTask else { return }
        let revision = task.isIntegrator ? snapshot?.activeReviewRevision : nil
        if let cached = taskReviews[taskID], cached.reviewRevision == revision { return }
        do {
            let review = try await activeClient.review(task: taskID)
            guard self.activeClient === activeClient, snapshot?.tasks.first(where: { $0.id == taskID }) == task,
                  !task.isIntegrator || snapshot?.activeReviewRevision == revision else { return }
            taskReviews[taskID] = review
        } catch {
            if self.activeClient === activeClient, snapshot?.tasks.first(where: { $0.id == taskID }) == task {
                bannerErrorMessage = error.localizedDescription
            }
        }
    }

    func refreshRun(using client: QiaoIPCClient, full: Bool) async {
        guard activeClient === client else { return }
        nextRefreshID += 1
        let refreshID = nextRefreshID
        do {
            let previousDriverState = driverStatus?.state
            async let drv = client.driver()
            async let policy = client.modelPolicy()
            async let inv = client.inventory()
            async let hosts = client.sessions()
            async let cfg = client.runConfig()

            var after = events.last?.seq ?? 0
            var received: [RunEventWire] = []
            let snap: SnapshotWire
            if !full, let current = snapshot {
                let next = try await client.events(after: after, limit: 200)
                received = next.events
                after = next.nextCursor
                // Owner liveness and lease expiry can hide a pending card without a new event.
                snap = received.isEmpty && current.activePendingQuestions.isEmpty ? current : try await client.snapshot()
            } else {
                snap = try await client.snapshot()
            }
            while after < snap.cursor {
                let page = try await client.events(after: after, limit: 200)
                guard page.nextCursor > after else {
                    throw QiaoAPIError(code: "event_gap", message: "事件记录未到达运行快照的游标，请刷新。")
                }
                received += page.events.prefix { $0.seq <= snap.cursor }
                after = page.nextCursor
            }
            let config = try await cfg
            let (driver, models, tools, sessions) = await (try? drv, try? policy, try? inv, try? hosts)
            guard activeClient === client, refreshID >= appliedRefreshID, snap.cursor >= (snapshot?.cursor ?? 0) else { return }

            let readVerdicts = backendCapabilities.contains(.reviewVerdicts) && (full || reviewVerdictsCursor != snap.cursor)
            // Token reports can arrive between run events while a worker is active.
            let meterIsLive = healStatus?.isVisible == true && snap.status == "running"
            let readHeal = backendCapabilities.contains(.healStatus) && (full || !received.isEmpty || healStatus == nil || meterIsLive)
            if readVerdicts || readHeal {
                async let verdicts = readVerdicts ? try? client.reviewVerdicts() : nil
                async let healing = readHeal ? try? client.healStatus() : nil
                let (records, status) = await (verdicts, healing)
                let unsupported = await client.unsupportedCapabilities
                guard activeClient === client, refreshID >= appliedRefreshID, snap.cursor >= (snapshot?.cursor ?? 0) else { return }
                backendCapabilities.subtract(unsupported)
                if readVerdicts {
                    reviewVerdicts = records ?? []
                    reviewVerdictsCursor = records == nil ? nil : snap.cursor
                }
                if readHeal { healStatus = status }
            }

            let lastSeen = events.last?.seq ?? 0
            let fresh = received.filter { $0.seq > lastSeen }
            events.append(contentsOf: fresh)
            for event in fresh {
                if let id = event.taskID {
                    taskReviews.removeValue(forKey: id)
                    conflictInfoByTask.removeValue(forKey: id)
                    failedConflictResolutions.removeValue(forKey: id)
                    taskAttempts.removeValue(forKey: id)
                    dispatchPlans.removeValue(forKey: id)
                }
            }
            appliedRefreshID = refreshID
            let questionsChanged = snap.activePendingQuestions != (snapshot?.activePendingQuestions ?? [])
                || fresh.contains { $0.kind.hasPrefix("question_") }
            if questionsChanged || full { needsQuestionHistory = true }
            snapshot = snap
            if questionsChanged {
                updateQuestionHistory()
            }
            driverStatus = driver
            modelPolicy = models
            inventory = tools
            self.sessions = sessions ?? []
            hasSessionSample = sessions != nil
            // Publish sidebar and snapshot together. A concurrent attachment refresh can
            // supersede this read while the optional history and evidence calls suspend.
            syncRunRecordMetadata(from: snap, sessions: sessions)

            if needsQuestionHistory, snap.pendingQuestions != nil {
                await refreshQuestionHistory(taskID: nil, client: client)
                guard activeClient === client, appliedRefreshID == refreshID else { return }
            }

            // Refresh run-wide evidence on attachment and when the event journal advances.
            if full || !fresh.isEmpty {
                await refreshConflictAndContractEvidence(using: client, snapshot: snap,
                    changedTasks: full ? nil : Set(fresh.compactMap(\.taskID)))
                guard activeClient === client else { return }
                if let usage = await performCapabilityCall(.usage, { try await client.usage() }) {
                    guard activeClient === client else { return }
                    runUsage = usage
                    if let currentID = selectedRunID {
                        cachedRunUsages[currentID] = usage
                    }
                }
            }

            // D8: Only read driver.log when visible in RunInspector or when state just changed,
            // and throttle via file size + mtime inside refreshDriverLogTail().
            if let driver, !driver.log.isEmpty {
                let driverStateJustChanged = (previousDriverState != driver.state)
                if isShowingRunOverviewLog || (driverStateJustChanged && ["failed", "interrupted"].contains(driver.state)) {
                    await refreshDriverLogTail()
                }
            }

            guard activeClient === client, appliedRefreshID == refreshID else { return }
            if config != savedRunConfig {
                savedRunConfig = config
                if let config {
                    updateSelectedRunExecutionSettings(workDirPath: config.workDir, checkCommand: config.check, checkMode: config.effectiveCheckMode,
                                                       previewOptions: config.previewOptions)
                }
            }
            await refreshCollisions(using: client, snapshot: snap, full: full, hasEvents: !fresh.isEmpty)
            await refreshProjectCoordinationIfDue(using: client, snapshot: snap, full: full, hasEvents: !fresh.isEmpty)
            guard activeClient === client, appliedRefreshID == refreshID else { return }

            if !isPreview, let currentRun = selectedRun {
                let attemptsMap = taskAttempts.compactMapValues { $0.last?.number }
                RunAttentionNotifier.shared.observeRunState(
                    run: currentRun,
                    snapshot: snap,
                    driverStatus: driver,
                    modelPolicy: models,
                    sessions: sessions,
                    events: events,
                    attemptNumbers: attemptsMap,
                    isRunFocusedInActiveApp: RunAttentionNotifier.isApplicationActive
                )
            }

            if let id = selectedTaskID, let task = snap.tasks.first(where: { $0.id == id }) {
                let awaitingLaunch = task.isNative && task.status == "claimed"
                    && taskAttempts[id]?.last?.nativeProcess == nil
                if full || !fresh.isEmpty || awaitingLaunch {
                    await refreshTaskDetails(taskID: id, using: client, reloadCatalog: full)
                } else if task.status == "claimed" {
                    await refreshClaimedTaskStreams(for: task, using: client)
                } else if task.isIntegrator, let stream = taskCheckLogStreams[id],
                          stream.canContinueAutoPolling, stream.nextOffset < stream.totalSize {
                    await refreshTaskCheckLog(for: task, attempt: stream.attempt, using: client, forceReset: false)
                }
            }
        } catch {
            if full, activeClient === client { bannerErrorMessage = error.localizedDescription }
        }
    }

    public func refreshSelectedTaskDetails() async {
        guard let selectedTaskID, let activeClient else { return }
        await refreshTaskDetails(taskID: selectedTaskID, using: activeClient, reloadCatalog: false)
    }

    private func refreshCollisions(using client: QiaoIPCClient, snapshot snap: SnapshotWire, full: Bool, hasEvents: Bool) async {
        guard backendCapabilities.contains(.collisions), derived?.hasParallelCodingTasks == true else {
            collisionReport = nil
            nextCollisionCheck = nil
            return
        }
        let active = snap.status == "running" || snap.status == "pending"
            || (snap.status == "failed" && snap.tasks.contains { $0.status == "claimed" })
        let now = ContinuousClock.now
        // Git edits have their own cadence. A burst of journal events can share one scan.
        guard full || (active ? now >= (nextCollisionCheck ?? now) : hasEvents) else { return }
        let next = now.advanced(by: .seconds(3))
        nextCollisionCheck = next
        do {
            let report = try await client.collisions()
            guard activeClient === client, snapshot?.cursor == snap.cursor, nextCollisionCheck == next else { return }
            collisionReport = report
            if report == nil { backendCapabilities.remove(.collisions) }
        } catch {
            if activeClient === client, nextCollisionCheck == next { collisionReport = nil }
        }
    }

    private func refreshGuidance(taskID: Int64, using client: QiaoIPCClient) async {
        guard backendCapabilities.contains(.guidance), activeClient === client, selectedTaskID == taskID else { return }
        let cursor = snapshot?.cursor
        do {
            let entries = try await client.guidance(task: taskID)
            let unsupported = entries == nil ? await client.unsupportedCapabilities : []
            guard activeClient === client, selectedTaskID == taskID, snapshot?.cursor == cursor else { return }
            taskGuidance[taskID] = entries
            if !unsupported.isEmpty { backendCapabilities.subtract(unsupported) }
        } catch {
            if activeClient === client, selectedTaskID == taskID, snapshot?.cursor == cursor {
                taskGuidance.removeValue(forKey: taskID)
            }
        }
    }

    public func refreshModelCatalog(for agent: String) async {
        guard let client = activeClient else { return }
        do {
            let catalog = try await client.models(agent: agent)
            guard activeClient === client else { return }
            modelCatalogs[agent] = catalog
            modelCatalogErrors.removeValue(forKey: agent)
        } catch {
            guard activeClient === client else { return }
            modelCatalogs.removeValue(forKey: agent)
            modelCatalogErrors[agent] = error.localizedDescription
        }
    }

    func refreshTaskDetails(taskID: Int64, using client: QiaoIPCClient, reloadCatalog: Bool) async {
        guard activeClient === client, let task = snapshot?.tasks.first(where: { $0.id == taskID }) else { return }
        let cursor = snapshot?.cursor
        func stillSelected() -> Bool {
            activeClient === client && selectedTaskID == taskID && snapshot?.cursor == cursor
        }
        await refreshGuidance(taskID: taskID, using: client)
        guard stillSelected() else { return }
        do {
            let attempts = try await client.attempts(task: taskID)
            guard stillSelected() else { return }
            taskAttempts[taskID] = attempts
        } catch {
            if stillSelected() { bannerErrorMessage = error.localizedDescription }
            return
        }

        let currentAttempt = taskAttempts[taskID]?.last?.number ?? 1

        if task.status == "queued" {
            let readiness = await performCapabilityCall(.readiness) { try await client.readiness() }
            guard stillSelected() else { return }
            queuedTaskReadiness = readiness?.tasks.first { $0.id == taskID && $0.status == "queued" }
        }
        if task.status == "completed", derived?.parsedInstructions[taskID]?.isDispatchPlanner == true,
           dispatchPlans[taskID] == nil {
            let plan = await performCapabilityCall(.dispatchPlan) { try await client.dispatchPlan(task: taskID) }
            guard stillSelected() else { return }
            if let plan { dispatchPlans[taskID] = plan }
        }

        if task.isNative && (reloadCatalog || (modelCatalogs[task.agent] == nil && modelCatalogErrors[task.agent] == nil)) {
            await refreshModelCatalog(for: task.agent)
            guard stillSelected() else { return }
        }

        if task.isLocalAgent {
            await refreshTaskActivity(for: task, attempt: currentAttempt, using: client)
            guard stillSelected() else { return }
        }

        if task.isIntegrator {
            await refreshTaskCheckLog(for: task, attempt: currentAttempt, using: client, forceReset: false)
            guard stillSelected() else { return }
        }

        if task.isReviewableGitTask {
            isLoadingReview = true
            defer { if activeClient === client { isLoadingReview = false } }
            do {
                let review = try await client.review(task: taskID)
                guard stillSelected() else { return }
                taskReviews[taskID] = review
            } catch {
                guard stillSelected() else { return }
                bannerErrorMessage = error.localizedDescription
            }
        }
        await refreshLiveWorkSnapshot(for: task)
    }

    private func refreshClaimedTaskStreams(for task: TaskWire, using client: QiaoIPCClient) async {
        let attempt = taskAttempts[task.id]?.last?.number ?? 1
        // Recording a delivery or ACK does not necessarily advance the run event cursor.
        if taskGuidance[task.id]?.allSatisfy({ $0.status == .acked }) != true {
            await refreshGuidance(taskID: task.id, using: client)
            guard activeClient === client, selectedTask == task else { return }
        }
        if task.isLocalAgent {
            await refreshTaskActivity(for: task, attempt: attempt, using: client)
        }
        if task.isIntegrator {
            await refreshTaskCheckLog(for: task, attempt: attempt, using: client, forceReset: false)
        }
        await refreshLiveWorkSnapshot(for: task)
    }

    // MARK: - Native Agent Activity Stream (N1.2)

    func refreshTaskActivity(for task: TaskWire, attempt: UInt32, using client: QiaoIPCClient) async {
        guard task.isLocalAgent, backendCapabilities.contains(.activity) else { return }

        let previous = taskActivityStreams[task.id]
        var stream = previous.flatMap { $0.attempt == attempt ? $0 : nil }
            ?? TaskActivityStreamState(taskID: task.id, attempt: attempt)
        guard !stream.loadedTerminalActivity else { return }
        if task.status == "queued" {
            taskActivityStreams[task.id] = stream
            return
        }
        // A single read covers all 512 events the backend retains per attempt.
        let afterCursor = stream.nextCursor
        guard let page = await performCapabilityCall(.activity, {
            try await client.activity(task: task.id, attempt: attempt, after: afterCursor, limit: 1000)
        }) else {
            return
        }
        guard activeClient === client, selectedTask == task, taskAttempts[task.id]?.last?.number == attempt,
              taskActivityStreams[task.id] == previous else { return }
        stream.events.append(contentsOf: page.events)
        stream.nextCursor = page.nextCursor
        stream.truncated = page.truncated
        stream.usage = page.usage ?? stream.usage
        stream.loadedTerminalActivity = task.status != "claimed"
        taskActivityStreams[task.id] = stream
    }

    // MARK: - Paginated Check Log Stream (N1.4)

    func refreshTaskCheckLog(
        for task: TaskWire,
        attempt: UInt32,
        using client: QiaoIPCClient,
        forceReset: Bool
    ) async {
        guard task.isIntegrator, backendCapabilities.contains(.checkLog) else { return }

        let previous = taskCheckLogStreams[task.id]
        var stream = previous ?? CheckLogStreamState(taskID: task.id, attempt: attempt)
        if stream.attempt != attempt || forceReset {
            stream.reset(forAttempt: attempt)
        }

        let isTerminal = ["completed", "failed", "blocked", "abandoned"].contains(task.status)
        let supported = await stream.poll(isTaskTerminal: isTerminal) { tid, att, offset, limit in
            try await client.checkLog(task: tid, attempt: att, offset: offset, limit: limit)
        }
        guard activeClient === client, selectedTask == task, taskAttempts[task.id]?.last?.number == attempt,
              taskCheckLogStreams[task.id] == previous else { return }
        if !supported {
            backendCapabilities.remove(.checkLog)
            taskCheckLogStreams.removeValue(forKey: task.id)
            return
        }
        taskCheckLogStreams[task.id] = stream
    }

    public func reloadSelectedTaskCheckLog() async {
        guard let task = selectedTask, task.isIntegrator, let activeClient else { return }
        let attempt = taskAttempts[task.id]?.last?.number ?? 1
        await refreshTaskCheckLog(for: task, attempt: attempt, using: activeClient, forceReset: true)
    }

    // MARK: - Live Worktree & Throttled Driver Log (D8)

    public func refreshLiveWorkSnapshot(for task: TaskWire) async {
        guard !isPreview, let client = activeClient, task.isCodingRole || task.isIntegrator else { return }
        let attempt = taskAttempts[task.id]?.last
        let workDir = savedRunConfig?.workDir ?? selectedRun?.workDirPath ?? ""
        // Only fall back to reading qiao-check.log from disk when `check_log` IPC is unsupported
        let readDiskCheckLog = !backendCapabilities.contains(.checkLog)
        let live = await LiveWorkProbe.inspect(
            task: task,
            attempt: attempt?.number ?? 1,
            workDir: workDir,
            baseCommit: snapshot?.project?.base,
            recordedCWD: task.conflict?.worktree ?? attempt?.interventionWorktreePath,
            includeCheckLogFromDisk: readDiskCheckLog
        )
        guard activeClient === client, selectedTaskID == task.id,
              snapshot?.tasks.first(where: { $0.id == task.id }) == task,
              taskAttempts[task.id]?.last == attempt else { return }
        liveTaskWork[task.id] = live
    }

    public func refreshDriverLogTail(force: Bool = false) async {
        guard !isPreview, let logPath = driverStatus?.log, !logPath.isEmpty else { return }
        if !force,
           let existing = driverLogTail,
           existing.path == logPath,
           let sig = DriverLogProbe.fileSignature(at: logPath),
           sig.size == existing.fileSize,
           sig.updatedAt == existing.updatedAt {
            return
        }
        let tail = await DriverLogProbe.readTail(at: logPath)
        guard driverStatus?.log == logPath else { return }
        driverLogTail = tail
    }

    // MARK: - Background RunStatusMonitor Loop (N2.1)

    public func startBackgroundMonitorIfNeeded() {
        guard !isPreview, persistsIndex, monitorTask == nil else { return }
        libraryWatcher = ManagedRunsWatcher(directory: managedRunsRootURL) { [weak self] in
            Task { @MainActor in
                guard let self, self.monitorTask != nil else { return }
                await self.runBackgroundMonitorTick()
            }
        }
        monitorTask = Task { [weak self] in
            // Perform one initial sweep shortly after startup so sidebar & unregistered runs populate promptly
            try? await Task.sleep(for: .seconds(2))
            while !Task.isCancelled {
                await self?.runBackgroundMonitorTick()
                let isActive = RunAttentionNotifier.isApplicationActive
                let secs = isActive
                    ? RunStatusMonitor.foregroundIntervalSeconds
                    : RunStatusMonitor.backgroundIntervalSeconds
                try? await Task.sleep(for: .seconds(secs))
            }
        }
    }

    public func runBackgroundMonitorTick(overrideDataSource: (any RunStatusMonitorDataSource)? = nil) async {
        guard persistsIndex else { return }
        // A watch event during a scan schedules one follow-up; never merge two stale snapshots.
        guard !monitorTickInProgress else {
            monitorTickRequested = true
            return
        }
        monitorTickInProgress = true
        defer { monitorTickInProgress = false }
        repeat {
            monitorTickRequested = false
            await performBackgroundMonitorTick(overrideDataSource: overrideDataSource)
        } while monitorTickRequested && !Task.isCancelled
    }

    private func performBackgroundMonitorTick(overrideDataSource: (any RunStatusMonitorDataSource)?) async {
        if overrideDataSource == nil { await refreshExternalAgentProjects(force: false) }
        let source: any RunStatusMonitorDataSource
        if let overrideDataSource {
            source = overrideDataSource
        } else {
            guard let bin = resolvedExecutableURL else { return }
            source = LiveRunStatusDataSource(executableURL: bin)
        }

        let runsFolder = storageRootURL.appendingPathComponent("Runs", isDirectory: true)
        try? ensurePrivateDirectory(at: runsFolder)

        var viewed: Set<UUID> = []
        if let selectedRunID { viewed.insert(selectedRunID) }
        if let activeSecondaryRunID { viewed.insert(activeSecondaryRunID) }

        let baseline = runs
        let output = await statusMonitor.performTick(
            runs: baseline,
            managedLibraryPath: runsFolder.path(percentEncoded: false),
            externalProjectPaths: externalAgentProjects.map(\.projectPath),
            ignoredDiscoveredDatabases: ignoredDiscoveredDatabases,
            activeViewedRunIDs: viewed,
            isAppActive: RunAttentionNotifier.isApplicationActive,
            dataSource: source
        )

        if !statusMonitor.isProjectRunsSupported {
            backendCapabilities.remove(.projectRuns)
        }
        for (id, usage) in output.cachedUsagesByRunID {
            cachedRunUsages[id] = usage
        }
        let indexBeforeMerge = runs
        applyDiscoveredRuns(output.discoveredByProjectKey)

        if output.didMutateRuns {
            // Operator edits and live pane updates can arrive while a background scan is suspended.
            let previous = Dictionary(uniqueKeysWithValues: baseline.map { ($0.id, $0) })
            let updates = Dictionary(uniqueKeysWithValues: output.updatedRuns.map { ($0.id, $0) })
            var merged = runs
            for index in merged.indices {
                let current = merged[index]
                guard !current.isArchived, current.id != selectedRunID, current.id != activeSecondaryRunID,
                      let old = previous[current.id], let update = updates[current.id], old != update else { continue }
                merged[index].lastKnownStatus = update.lastKnownStatus
                merged[index].isApproved = update.isApproved
                merged[index].sidebarStatus = update.sidebarStatus
                merged[index].projectPath = current.projectPath ?? update.projectPath
                if old.isUnread != update.isUnread { merged[index].isUnread = update.isUnread }
            }
            if merged != runs {
                runs = merged
            }
        }
        if runs != indexBeforeMerge { savePersistedRuns() }
        if !output.attentionEvents.isEmpty {
            RunAttentionNotifier.shared.deliverPreEvaluatedEvents(output.attentionEvents)
        }
    }
}
