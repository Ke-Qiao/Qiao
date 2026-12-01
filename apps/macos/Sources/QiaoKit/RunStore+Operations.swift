import Foundation

extension WorkbenchStore {
    // MARK: - Environment Diagnostics & Catalog Probing

    public func refreshEnvironmentDiagnostics() async {
        guard let bin = resolvedExecutableURL else { return }
        let probeDB = storageRootURL.appendingPathComponent("probe-nonexistent.sqlite")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: probeDB)
        defer { Task { await client.close() } }
        async let version = BackendLocator.diagnosticOutput(from: bin, arguments: ["--version"])
        async let library = BackendLocator.diagnosticOutput(from: bin, arguments: ["inventory", "--library", managedRunsRootURL.path])
        async let doctor = client.doctor()
        let (versionData, libraryData, agents) = await (version, library, try? doctor)
        let libraryInventory = libraryData.flatMap { try? JSONDecoder().decode(InventoryWire.self, from: $0) }
        let probedInventory: InventoryWire?
        if let libraryInventory { probedInventory = libraryInventory }
        else { probedInventory = try? await client.inventory() }
        guard bin == resolvedExecutableURL else { return }
        backendVersion = versionData.flatMap { data in
            let version = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
            return version.isEmpty ? nil : version
        }
        environmentInventory = probedInventory
        discoveredTools = agents ?? []
        if selectedRun == nil { inventory = probedInventory }
    }

    public func refreshExternalAgentProjects(customRoots: ExternalAgentDiscovery.SearchRoots? = nil, force: Bool = true) async {
        guard !isPreview else { return }
        let enabled = UserDefaults.standard.object(forKey: Self.externalDiscoveryEnabledKey) as? Bool ?? true
        guard enabled else {
            externalScanID = nil
            lastExternalScan = nil
            isScanningExternalAgents = false
            externalAgentProjects = []
            return
        }
        guard externalScanID == nil else { return }
        let roots = customRoots ?? ExternalAgentDiscovery.SearchRoots()
        let stamp = ExternalAgentDiscovery.ScanStamp(roots: roots, modificationDates: roots.modificationDates(), time: .now)
        if !force, lastExternalScan?.isFresh(comparedTo: stamp) == true { return }
        let scanID = UUID()
        externalScanID = scanID
        isScanningExternalAgents = true
        let projects = await ExternalAgentDiscovery.scan(roots: roots)
        guard externalScanID == scanID else { return }
        externalScanID = nil
        isScanningExternalAgents = false
        let stillEnabled = UserDefaults.standard.object(forKey: Self.externalDiscoveryEnabledKey) as? Bool ?? true
        lastExternalScan = stillEnabled ? stamp : nil
        externalAgentProjects = stillEnabled ? projects : []
    }

    public func probeModelCatalogs(
        configuration: ModelCatalogConfiguration = .load(),
        agents: [String] = TaskWire.nativeAgents
    ) async -> [String: Result<ModelCatalogWire, Error>] {
        guard !isPreview, let bin = resolvedExecutableURL else {
            var previewOut: [String: Result<ModelCatalogWire, Error>] = [:]
            for role in agents {
                if let cached = modelCatalogs[role] {
                    previewOut[role] = .success(cached)
                }
            }
            return previewOut
        }
        let probeDB = storageRootURL.appendingPathComponent("probe-nonexistent.sqlite")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: probeDB, catalogConfiguration: configuration)
        defer { Task { await client.close() } }
        var out: [String: Result<ModelCatalogWire, Error>] = [:]
        for role in agents {
            do {
                out[role] = .success(try await client.models(agent: role))
            } catch {
                out[role] = .failure(error)
            }
        }
        return out
    }

    // MARK: - Creating, Importing & Extracting Runs

    public func allocateManagedRunPaths(slug: String = "run") throws -> (dbPath: String, workDirPath: String) {
        let runsRoot = managedRunsRootURL
        try ensurePrivateDirectory(at: runsRoot)

        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withFullDate, .withTime, .withTimeZone]
        let stamp = formatter.string(from: Date())
            .replacingOccurrences(of: ":", with: "-")
            .replacingOccurrences(of: "+", with: "_")
        let shortID = UUID().uuidString.prefix(6).lowercased()
        let folderName = "\(stamp)-\(shortID)"
        let runFolder = runsRoot.appendingPathComponent(folderName, isDirectory: true)
        try ensurePrivateDirectory(at: runFolder)

        let dbPath = runFolder.appendingPathComponent("\(slug).sqlite").path
        let workDir = runFolder.appendingPathComponent("worktrees", isDirectory: true).path
        return (dbPath, workDir)
    }

    public func validatePipeline(_ pipeline: PipelineWire) async throws {
        let bin = try requireExecutable()
        let probeDB = storageRootURL.appendingPathComponent("validate-probe.sqlite")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: probeDB)
        defer { Task { await client.close() } }
        _ = try await client.validate(pipeline: pipeline)
    }

    /// Loads or extracts a `PipelineWire` draft from any `RunRecord` (N2.2: "存为管线模板…").
    public func extractPipelineDraft(for run: RunRecord) async throws -> PipelineWire {
        if isPreview, let snap = snapshot {
            return PipelineTemplateStore.extractDraft(from: snap)
        }
        let bin = try requireExecutable()
        let client = QiaoIPCClient(executableURL: bin, databaseURL: URL(fileURLWithPath: run.databasePath))
        defer { Task { await client.close() } }
        do {
            if let submitted = try await client.pipelineTemplate() { return submitted }
        } catch where Self.isUnsupportedOperationError(error) {
            // Older helpers can still provide the historical graph.
        }
        let snap = try await client.snapshot()
        guard !snap.tasks.isEmpty else {
            throw QiaoAPIError(code: "empty_pipeline", message: "这个运行还没有可以保存为模板的任务。")
        }
        if let planner = snap.tasks.first(where: {
            $0.status == "completed" && ParsedTaskInstruction.parse($0.instruction).dispatch != nil
        }) {
            do {
                if let plan = try await client.dispatchPlan(task: planner.id) {
                    let workers = Set(plan.tasks.compactMap(\.taskID))
                    if workers.count == plan.tasks.count {
                        return PipelineTemplateStore.extractDraft(from: snap, dispatchedWorkers: workers)
                    }
                }
            } catch where Self.isUnsupportedOperationError(error) {}
        }
        return PipelineTemplateStore.extractDraft(from: snap)
    }

    public func createPipelineRun(
        title: String,
        pipeline: PipelineWire,
        request: String,
        projectPath: String?,
        checkCommand: [String],
        requireModelChoice: Bool = false,
        autoStartDriver: Bool
    ) async throws {
        let bin = try requireExecutable()
        actionsInFlight += 1
        defer { finishAction() }

        let (dbPath, workDirPath) = try allocateManagedRunPaths(slug: "run")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: URL(fileURLWithPath: dbPath))
        defer { Task { await client.close() } }
        _ = try await client.submit(pipeline: pipeline, request: request, projectPath: projectPath)
        let cleanTitle = title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? String(request.trimmingCharacters(in: .whitespacesAndNewlines).prefix(48))
            : title
        let record = RunRecord(
            title: cleanTitle,
            databasePath: dbPath,
            workDirPath: workDirPath,
            projectPath: projectPath,
            checkCommand: checkCommand,
            lastKnownStatus: "pending"
        )
        runs.insert(record, at: 0)
        selectedRunID = record.id
        savePersistedRuns()

        // D5: Request notification permission in the foreground on run creation if still undetermined
        Task { await RunAttentionNotifier.shared.requestAuthorizationInForeground() }

        do {
            if requireModelChoice {
                _ = try await client.setModelPolicy(requireChoice: true)
            }
            if autoStartDriver && pipeline.needsDriver {
                _ = try await client.start(projectPath: projectPath, workDirPath: workDirPath, check: checkCommand)
            }
        } catch {
            if selectedRunID == record.id {
                bannerErrorMessage = "运行已创建，后续设置或启动失败。请在这个运行中继续。\n" + error.localizedDescription
            }
        }
    }

    /// Older CLI binaries accept the equivalent template through the regular submit operation.
    public func createAutoOrchestratedRun(
        title: String,
        request: String,
        projectPath: String?,
        checkCommand: [String],
        requireModelChoice: Bool = false,
        autoStartDriver: Bool
    ) async throws {
        let bin = try requireExecutable()
        actionsInFlight += 1
        defer { finishAction() }

        let normalizedProject = (projectPath?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false)
            ? projectPath?.trimmingCharacters(in: .whitespacesAndNewlines)
            : nil

        let (dbPath, workDirPath) = try allocateManagedRunPaths(slug: "run")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: URL(fileURLWithPath: dbPath))
        defer { Task { await client.close() } }

        do {
            _ = try await client.submitAuto(request: request, projectPath: normalizedProject)
        } catch {
            if Self.isUnsupportedOperationError(error) {
                let fallback = PipelinePresets.autoDesignFallbackPipeline(hasProject: normalizedProject != nil)
                _ = try await client.submit(pipeline: fallback, request: request, projectPath: normalizedProject)
            } else {
                throw error
            }
        }

        let cleanTitle = title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? String(request.trimmingCharacters(in: .whitespacesAndNewlines).prefix(48))
            : title
        let record = RunRecord(
            title: cleanTitle,
            databasePath: dbPath,
            workDirPath: workDirPath,
            projectPath: normalizedProject,
            checkCommand: checkCommand,
            lastKnownStatus: "pending"
        )
        runs.insert(record, at: 0)
        selectedRunID = record.id
        savePersistedRuns()

        Task { await RunAttentionNotifier.shared.requestAuthorizationInForeground() }

        do {
            if requireModelChoice {
                _ = try await client.setModelPolicy(requireChoice: true)
            }
            if autoStartDriver {
                // Older helpers assign unbound text tasks to their external MCP inbox.
                let needsDriver = if normalizedProject == nil {
                    try await client.snapshot().tasks.contains(where: \.isNative)
                } else { true }
                if needsDriver {
                    _ = try await client.start(projectPath: normalizedProject, workDirPath: workDirPath, check: checkCommand)
                }
            }
        } catch {
            if selectedRunID == record.id {
                bannerErrorMessage = "运行已创建，后续设置或启动失败。请在这个运行中继续。\n" + error.localizedDescription
            }
        }
    }

    public func createStandaloneTaskRun(
        agent: String,
        instruction: String
    ) async throws {
        if TaskWire.nativeAgents.contains(agent) {
            let pipeline = PipelineWire(nodes: [
                PipelineNodeWire(id: "task", agent: agent, instruction: "根据用户需求交付文本结果。", role: "plan")
            ])
            try await createPipelineRun(title: "", pipeline: pipeline, request: instruction,
                                        projectPath: nil, checkCommand: [], autoStartDriver: true)
            return
        }
        let bin = try requireExecutable()
        actionsInFlight += 1
        defer { finishAction() }

        let (dbPath, workDirPath) = try allocateManagedRunPaths(slug: "inbox")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: URL(fileURLWithPath: dbPath))
        do {
            _ = try await client.enqueue(agent: agent, instruction: instruction)
            await client.close()
        } catch {
            await client.close()
            throw error
        }

        let title = String(instruction.trimmingCharacters(in: .whitespacesAndNewlines).prefix(48))
        let record = RunRecord(
            title: title,
            databasePath: dbPath,
            workDirPath: workDirPath,
            projectPath: nil,
            checkCommand: [],
            lastKnownStatus: "pending"
        )
        runs.insert(record, at: 0)
        selectedRunID = record.id
        savePersistedRuns()

        Task { await RunAttentionNotifier.shared.requestAuthorizationInForeground() }
    }

    public func openExistingDatabase(at url: URL) async throws {
        let canonicalTarget = ProjectRunsScanner.canonicalPath(url.path(percentEncoded: false))
        if let existing = runs.first(where: { ProjectRunsScanner.canonicalPath($0.databasePath) == canonicalTarget }) {
            selectedRunID = existing.id
            return
        }

        let bin = try requireExecutable()
        let client = QiaoIPCClient(executableURL: bin, databaseURL: url)
        let snap: SnapshotWire
        let existingConfig: RunConfigWire?
        do {
            snap = try await client.snapshot()
            existingConfig = try await client.runConfig()
            await client.close()
        } catch {
            await client.close()
            throw error
        }

        let inferredTitle = snap.tasks.compactMap {
            ParsedTaskInstruction.parse($0.instruction).userRequest
        }.first.map { String($0.prefix(48)) } ?? url.deletingPathExtension().lastPathComponent

        let defaultWorkDir = existingConfig?.workDir ?? url.deletingLastPathComponent()
            .appendingPathComponent("\(url.deletingPathExtension().lastPathComponent)-worktrees")
            .path(percentEncoded: false)
        let suggestedCheck = existingConfig?.check ?? snap.project.map {
            PipelinePresets.tokenizeCommand(PipelinePresets.suggestedCheckCommand(forProjectPath: $0.root))
        } ?? []

        let record = RunRecord(
            title: inferredTitle,
            databasePath: url.path(percentEncoded: false),
            workDirPath: defaultWorkDir,
            projectPath: existingConfig?.project ?? snap.project?.root,
            checkCommand: suggestedCheck,
            lastKnownStatus: snap.status,
            isApproved: snap.approval != nil,
            isImported: true
        )
        runs.insert(record, at: 0)
        // Remove from discovered list if imported
        for key in discoveredProjectRuns.keys {
            discoveredProjectRuns[key]?.removeAll { $0.canonicalDatabasePath == canonicalTarget }
            if discoveredProjectRuns[key]?.isEmpty == true {
                discoveredProjectRuns.removeValue(forKey: key)
            }
        }
        selectedRunID = record.id
        savePersistedRuns()
    }

    public func importDiscoveredRun(_ discovered: DiscoveredProjectRun) async {
        do {
            try await openExistingDatabase(at: URL(fileURLWithPath: discovered.canonicalDatabasePath))
        } catch {
            bannerErrorMessage = error.localizedDescription
        }
    }

    // MARK: - Run & Task Operations

    public func startDriver(overrideWorkDir: String? = nil, overrideCheck: [String]? = nil) async {
        guard let activeClient, let run = selectedRun else { return }
        let projectPath = snapshot?.project?.root ?? run.projectPath

        let workDir = overrideWorkDir ?? run.workDirPath
        let check = overrideCheck ?? run.checkCommand

        actionsInFlight += 1
        defer { finishAction() }
        bannerErrorMessage = nil

        do {
            _ = try await activeClient.start(
                projectPath: projectPath,
                workDirPath: workDir,
                check: check
            )
            await refreshRun(using: activeClient, full: true)
        } catch {
            guard self.activeClient === activeClient else { return }
            bannerErrorMessage = error.localizedDescription
        }
    }

    public func resumeDriver() async {
        guard let activeClient else { return }
        actionsInFlight += 1
        defer { finishAction() }
        bannerErrorMessage = nil

        do {
            _ = try await activeClient.resume()
            await refreshRun(using: activeClient, full: true)
        } catch {
            guard self.activeClient === activeClient else { return }
            bannerErrorMessage = error.localizedDescription
        }
    }

    public func setRunModelPolicy(requireChoice: Bool) async {
        guard let activeClient else { return }
        do {
            let updated = try await activeClient.setModelPolicy(requireChoice: requireChoice)
            guard self.activeClient === activeClient else { return }
            modelPolicy = updated
        } catch {
            guard self.activeClient === activeClient else { return }
            bannerErrorMessage = error.localizedDescription
        }
    }

    public func selectModelForTask(
        taskID: Int64,
        expectedAttempt: UInt32,
        choice: ModelSelectionChoice
    ) async {
        guard let activeClient else { return }
        actionsInFlight += 1
        defer { finishAction() }
        bannerErrorMessage = nil

        do {
            _ = try await activeClient.selectModel(
                task: taskID,
                expectedAttempt: expectedAttempt,
                choice: choice
            )
            guard self.activeClient === activeClient else { return }
            taskAttempts.removeValue(forKey: taskID)
            await refreshRun(using: activeClient, full: true)
        } catch {
            guard self.activeClient === activeClient else { return }
            bannerErrorMessage = error.localizedDescription
        }
    }

    public func cancelCurrentRun() async {
        guard let activeClient else { return }
        actionsInFlight += 1
        defer { finishAction() }
        bannerErrorMessage = nil

        do {
            _ = try await activeClient.cancel()
            await refreshRun(using: activeClient, full: true)
        } catch {
            guard self.activeClient === activeClient else { return }
            bannerErrorMessage = error.localizedDescription
        }
    }

    public func resolveConflict(taskID: Int64, expectedAttempt: UInt32, agent: String,
                                model: String?, reasoningEffort: String?) async {
        _ = await performTaskAction(resumeDriver: true) { client in
            try await client.resolveConflict(task: taskID, expectedAttempt: expectedAttempt,
                                             agent: agent, model: model, reasoningEffort: reasoningEffort)
        }
    }

    public func continueIntegration(taskID: Int64, expectedAttempt: UInt32) async {
        _ = await performTaskAction(resumeDriver: true) { client in
            try await client.continueIntegration(task: taskID, expectedAttempt: expectedAttempt)
        }
    }

    public func cancelTask(_ taskID: Int64) async {
        _ = await performTaskAction { try await $0.cancelTask(task: taskID) }
    }

    public func sendGuidance(taskID: Int64, text: String) async -> GuidanceReceiptWire? {
        await performTaskAction { try await $0.guidance(task: taskID, text: text) }
    }

    public func reclaimKeepingWorktree(taskID: Int64, expectedAttempt: UInt32) async {
        guard let original = activeClient, let claim = await performTaskAction({ client in
            try await client.reclaim(task: taskID, expectedAttempt: expectedAttempt)
        }), activeClient === original else { return }
        reclaimedWorktrees[taskID] = claim
    }

    @discardableResult
    public func retryTask(
        _ taskID: Int64,
        abandonClaim: Bool = false,
        expectedAttempt: UInt32? = nil,
        choice: ModelSelectionChoice = .inherit,
        feedback: String? = nil
    ) async -> Bool {
        await performTaskAction(resumeDriver: true) { client in
            try await client.retry(task: taskID, abandonClaim: abandonClaim, expectedAttempt: expectedAttempt,
                                   choice: choice, feedback: feedback)
        } != nil
    }

    private func performTaskAction<T: Sendable>(resumeDriver: Bool = false,
                                                _ operation: (QiaoIPCClient) async throws -> T) async -> T? {
        guard let activeClient else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        bannerErrorMessage = nil

        do {
            let result = try await operation(activeClient)
            if resumeDriver {
                await refreshAfterRequeue(client: activeClient)
            } else {
                await refreshRun(using: activeClient, full: true)
            }
            return self.activeClient === activeClient ? result : nil
        } catch {
            if self.activeClient === activeClient { bannerErrorMessage = error.localizedDescription }
            return nil
        }
    }

    public func reviseCodingTask(
        taskID: Int64,
        expectedAttempt: UInt32,
        feedback: String,
        choice: ModelSelectionChoice = .inherit
    ) async throws {
        guard let activeClient else { throw QiaoAPIError(code: "not_connected", message: "请先连接运行。") }
        actionsInFlight += 1
        defer { finishAction() }
        bannerErrorMessage = nil
        _ = try await activeClient.revise(
            task: taskID,
            expectedAttempt: expectedAttempt,
            feedback: feedback,
            choice: choice
        )
        await refreshAfterRequeue(client: activeClient)
    }

    private func refreshAfterRequeue(client: QiaoIPCClient) async {
        var wakeError: String?
        do {
            if try await client.runConfig() != nil {
                _ = try await client.resume()
            }
        } catch {
            wakeError = error.localizedDescription
        }
        await refreshRun(using: client, full: true)
        if activeClient === client, let wakeError {
            bannerErrorMessage = "任务已重新排队。恢复后台失败，可直接重试恢复。\n" + wakeError
        }
    }

    public func approveIntegrationCandidate(taskID: Int64, expectedCommit: String, reviewRevision: Int64,
                                            delivery: ApprovalDelivery = .init()) async throws {
        guard let activeClient,
               let projectPath = snapshot?.project?.root ?? selectedRun?.projectPath else {
            throw QiaoAPIError(code: "missing_project", message: "当前运行未绑定 Git 仓库路径")
        }
        actionsInFlight += 1
        defer { finishAction() }
        bannerErrorMessage = nil

        _ = try await activeClient.approve(
            projectPath: projectPath,
            task: taskID,
            expectCommit: expectedCommit,
            reviewRevision: reviewRevision,
            delivery: delivery
        )
        await refreshRun(using: activeClient, full: true)
    }

    public func enqueueAdditionalStandaloneTask(agent: String, instruction: String) async throws {
        guard let activeClient else { throw QiaoAPIError(code: "not_connected", message: "请先连接运行。") }
        actionsInFlight += 1
        defer { finishAction() }
        bannerErrorMessage = nil

        let created = try await activeClient.enqueue(agent: agent, instruction: instruction)
        await refreshRun(using: activeClient, full: true)
        if self.activeClient === activeClient { selectedTaskID = created.id }
    }
}
