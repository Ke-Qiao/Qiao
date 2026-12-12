import Foundation

public struct RerunDraft: Equatable, Sendable {
    public let projectPath: String?
    public let checkCommand: [String]
    public let checkMode: CheckMode
    public var previewOptions = PreviewGateOptions()
    public let pipeline: PipelineWire
    public let request: String
}

extension WorkbenchStore {
    // MARK: - Environment Diagnostics & Catalog Probing

    public func refreshEnvironmentDiagnostics(checkAuth: Bool = false) async {
        guard let bin = resolvedExecutableURL else { return }
        isProbingAgentEnvironment = true
        defer { isProbingAgentEnvironment = false }
        let probeDB = storageRootURL.appendingPathComponent("probe-nonexistent.sqlite")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: probeDB)
        defer { Task { await client.close() } }
        async let version = BackendLocator.diagnosticOutput(from: bin, arguments: ["--version"])
        async let library = BackendLocator.diagnosticOutput(from: bin, arguments: ["inventory", "--library", managedRunsRootURL.path])
        async let doctor = client.doctor()
        async let missingReviewReads = client.unavailableReviewReads()
        async let probedAgents = client.agentEnvironment(library: managedRunsRootURL, checkAuth: checkAuth)
        let (versionData, libraryData, agents, agentEnv) = await (version, library, try? doctor, try? probedAgents)
        let libraryInventory = libraryData.flatMap { try? JSONDecoder().decode(InventoryWire.self, from: $0) }
        let probedInventory: InventoryWire?
        if let libraryInventory { probedInventory = libraryInventory }
        else { probedInventory = try? await client.inventory() }
        let unavailable = await missingReviewReads
        let clientUnsupported = await client.unsupportedCapabilities
        guard bin == resolvedExecutableURL else { return }
        backendCapabilities.subtract(unavailable)
        backendCapabilities.subtract(clientUnsupported)
        backendVersion = versionData.flatMap { data in
            let version = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
            return version.isEmpty ? nil : version
        }
        environmentInventory = probedInventory
        if let agentEnv { agentEnvironment = agentEnv }
        discoveredTools = agents ?? []
        if selectedRun == nil { inventory = probedInventory }
    }

    public func refreshAgentEnvironment(checkAuth: Bool = false) async {
        guard !isPreview, let bin = resolvedExecutableURL else { return }
        isProbingAgentEnvironment = true
        defer { isProbingAgentEnvironment = false }
        let probeDB = selectedRun.map { URL(fileURLWithPath: $0.databasePath) }
            ?? storageRootURL.appendingPathComponent("probe-nonexistent.sqlite")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: probeDB)
        defer { Task { await client.close() } }
        do {
            if let env = try await client.agentEnvironment(library: managedRunsRootURL, checkAuth: checkAuth) {
                guard bin == resolvedExecutableURL else { return }
                agentEnvironment = env
            }
        } catch {
            if bin == resolvedExecutableURL {
                let unsupported = await client.unsupportedCapabilities
                backendCapabilities.subtract(unsupported)
            }
        }
    }

    public func setupMCPHost(
        _ host: String,
        agent: String? = nil,
        write: Bool,
        dryRun: Bool = false
    ) async throws -> SetupHostResultWire {
        let bin = try requireExecutable()
        let probeDB = storageRootURL.appendingPathComponent("probe-nonexistent.sqlite")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: probeDB)
        defer { Task { await client.close() } }
        guard let result = try await client.setupHost(
            host,
            library: managedRunsRootURL,
            agent: agent,
            write: write,
            dryRun: dryRun
        ) else {
            throw QiaoAPIError(code: "unsupported_operation", message: "请更新 Qiao 后端以支持一键配置 MCP 宿主。")
        }
        if write {
            await refreshEnvironmentDiagnostics()
        }
        return result
    }

    public func removeMCPHostSetup(_ host: String) async throws -> RemoveHostSetupResultWire {
        let bin = try requireExecutable()
        let probeDB = storageRootURL.appendingPathComponent("probe-nonexistent.sqlite")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: probeDB)
        defer { Task { await client.close() } }
        guard let result = try await client.removeHostSetup(host, library: managedRunsRootURL) else {
            throw QiaoAPIError(code: "unsupported_operation", message: "请更新 Qiao 后端以支持移除 MCP 宿主配置。")
        }
        await refreshEnvironmentDiagnostics()
        return result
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

    // MARK: - Storage cleanup

    public var runsDirectory: URL { managedRunsRootURL }

    private func cleanupGroup(status: String, archived: Bool) -> CleanupRunGroup? {
        if archived && ["completed", "cancelled", "failed"].contains(status) { return .archived }
        if status == "completed" { return .completed }
        if status == "cancelled" { return .cancelled }
        return nil
    }

    public func previewStorageCleanup() async throws -> StorageCleanupPreview {
        if isPreview { return StorageCleanupPreview(totalBytes: 0) }
        let root = managedRunsRootURL
        let scan = Task.detached(priority: .utility) { try RunsDiskInventory.scan(root) }
        let inventory = try await withTaskCancellationHandler { try await scan.value } onCancel: { scan.cancel() }
        var preview = StorageCleanupPreview(totalBytes: inventory.bytes)
        guard !inventory.databases.isEmpty else { return preview }
        let rootPath = ProjectRunsScanner.canonicalPath(root.path)
        let bin = try requireExecutable()
        let records = Dictionary(runs.map { (ProjectRunsScanner.canonicalPath($0.databasePath), $0) },
                                 uniquingKeysWith: { first, _ in first })
        for db in inventory.databases {
            try Task.checkCancellation()
            let path = db.path
            let client = QiaoIPCClient(executableURL: bin, databaseURL: db)
            defer { Task { await client.close() } }
            do {
                let fileNumber = try RunsDiskInventory.fileNumber(db)
                let snap = try await client.snapshot()
                let record = records[path]
                guard let group = cleanupGroup(status: snap.status, archived: record?.isArchived == true) else {
                    preview.skipped[path] = snap.status
                    continue
                }
                let keep = snap.status == "completed" && snap.approval == nil && snap.tasks.contains(where: \.isIntegrator)
                let report = try await client.cleanup(dryRun: true, keepLatestAttempt: keep)
                preview.errors.merge(report.errors) { _, new in new }
                preview.skipped.merge(report.skippedRuns) { _, new in new }
                for active in report.skippedActiveRuns { preview.skipped[active] = "运行中或已锁定" }
                if report.canClean {
                    let parent = db.deletingLastPathComponent()
                    let name = parent.path == rootPath ? db.lastPathComponent : parent.lastPathComponent
                    preview.candidates.append(CleanupCandidate(database: db, title: record?.title ?? name, group: group,
                        report: report, cursor: snap.cursor, keepLatestAttempt: keep, fileNumber: fileNumber))
                }
            } catch { preview.errors[path] = error.localizedDescription }
        }
        return preview
    }

    public func applyStorageCleanup(_ preview: StorageCleanupPreview) async throws -> StorageCleanupResult {
        var result = StorageCleanupResult()
        guard !isPreview else { return result }
        let bin = try requireExecutable()
        for candidate in preview.candidates {
            let path = candidate.database.path
            let client = QiaoIPCClient(executableURL: bin, databaseURL: candidate.database)
            defer { Task { await client.close() } }
            do {
                let root = ProjectRunsScanner.canonicalPath(managedRunsRootURL.path)
                guard path.hasPrefix(root + "/"), try RunsDiskInventory.fileNumber(candidate.database) == candidate.fileNumber else {
                    result.skipped[path] = "数据库已更换"
                    continue
                }
                let snapshot = try await client.snapshot()
                let archived = runs.first { ProjectRunsScanner.canonicalPath($0.databasePath) == path }?.isArchived == true
                guard snapshot.cursor == candidate.cursor,
                      cleanupGroup(status: snapshot.status, archived: archived) == candidate.group,
                      try await client.cleanup(dryRun: true, keepLatestAttempt: candidate.keepLatestAttempt) == candidate.report else {
                    result.skipped[path] = "预览后状态或清理范围已改变"
                    continue
                }
                let receipt = try await client.cleanup(dryRun: false, keepLatestAttempt: candidate.keepLatestAttempt)
                result.reclaimedBytes += receipt.reclaimedBytes
                result.worktrees += receipt.removedWorktrees.count
                result.errors.merge(receipt.errors) { _, new in new }
                result.skipped.merge(receipt.skippedRuns) { _, new in new }
                for active in receipt.skippedActiveRuns { result.skipped[active] = "运行中或已锁定" }
            } catch { result.errors[path] = error.localizedDescription }
        }
        return result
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
        return try await pipelineDraft(using: client)
    }

    private func pipelineDraft(using client: QiaoIPCClient, snapshot: SnapshotWire? = nil) async throws -> PipelineWire {
        do {
            if let submitted = try await client.pipelineTemplate() { return submitted }
        } catch where Self.isUnsupportedOperationError(error) {
            // Older helpers can still provide the historical graph.
        }
        let snap: SnapshotWire
        if let snapshot { snap = snapshot } else { snap = try await client.snapshot() }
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

    public func draftForRerun(_ run: RunRecord) async throws -> RerunDraft {
        let snap: SnapshotWire
        let config: RunConfigWire?
        let pipeline: PipelineWire
        if isPreview, run.id == selectedRunID, let snapshot {
            snap = snapshot
            config = savedRunConfig
            pipeline = PipelineTemplateStore.extractDraft(from: snapshot)
        } else {
            let client = QiaoIPCClient(executableURL: try requireExecutable(), databaseURL: URL(fileURLWithPath: run.databasePath))
            defer { Task { await client.close() } }
            snap = try await client.snapshot()
            pipeline = try await pipelineDraft(using: client, snapshot: snap)
            do { config = try await client.runConfig() }
            catch where Self.isUnsupportedOperationError(error) { config = nil }
        }
        let instructions = snap.tasks.sorted { $0.id < $1.id }.map { ParsedTaskInstruction.parse($0.instruction) }
        let request = run.originalRequest ?? instructions.lazy.compactMap(\.userRequest).first
            ?? instructions.first?.coreInstruction ?? ""
        let check = config?.check ?? run.checkCommand
        let mode = config?.effectiveCheckMode ?? run.checkMode
        return RerunDraft(projectPath: snap.project?.root ?? config?.project ?? run.projectPath,
                          checkCommand: check, checkMode: mode.editorSelection(check: check),
                          previewOptions: config?.previewOptions ?? run.previewOptions,
                          pipeline: pipeline, request: request)
    }

    private func pipelineWithModelPreferences(_ pipeline: PipelineWire) -> PipelineWire {
        var result = pipeline
        for index in result.nodes.indices where TaskWire.nativeAgents.contains(result.nodes[index].agent) {
            let preference = RoleModelPreference.load(for: result.nodes[index].agent, from: preferences)
            if pipeline.defaultModel == nil && result.nodes[index].model == nil { result.nodes[index].model = preference.model }
            if pipeline.defaultEffort == nil && result.nodes[index].reasoningEffort == nil { result.nodes[index].reasoningEffort = preference.effort }
        }
        return result
    }

    private func runTitle(_ title: String, request: String) -> String {
        let trimmed = title.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? String(request.trimmingCharacters(in: .whitespacesAndNewlines).prefix(48)) : trimmed
    }

    public func createPipelineRun(
        title: String,
        pipeline: PipelineWire,
        request: String,
        projectPath: String?,
        checkCommand: [String],
        checkMode: CheckMode? = nil,
        workDirOverride: String? = nil,
        previewOptions: PreviewGateOptions = .init(),
        requireModelChoice: Bool = false,
        contextCapsule: ContextCapsuleWire? = nil, disablePlaybook: Bool = false,
        autoStartDriver: Bool
    ) async throws {
        let bin = try requireExecutable()
        actionsInFlight += 1
        defer { finishAction() }

        let (dbPath, managedWorkDir) = try allocateManagedRunPaths(slug: "run")
        let workDirPath = workDirOverride ?? managedWorkDir
        let canonicalDB = ProjectRunsScanner.canonicalPath(dbPath)
        creatingDatabasePaths.insert(canonicalDB)
        defer { creatingDatabasePaths.remove(canonicalDB) }
        let client = QiaoIPCClient(executableURL: bin, databaseURL: URL(fileURLWithPath: dbPath))
        defer { Task { await client.close() } }
        let submitted = requireModelChoice ? pipeline : pipelineWithModelPreferences(pipeline)
        _ = try await client.submit(pipeline: submitted, request: request, projectPath: projectPath,
                                    contextCapsule: contextCapsule, disablePlaybook: disablePlaybook)
        let record = RunRecord(
            title: runTitle(title, request: request),
            databasePath: dbPath,
            workDirPath: workDirPath,
            projectPath: projectPath,
            checkCommand: checkCommand,
            checkMode: checkMode,
            previewOptions: previewOptions,
            originalRequest: request,
            lastKnownStatus: "pending"
        )
        if pipeline.hasIntegrator { rememberCheck(record.checkCommand, forProjectPath: projectPath) }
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
                _ = try await client.start(projectPath: projectPath, workDirPath: workDirPath, check: record.checkCommand, checkMode: record.checkMode,
                                           previewOptions: previewOptions)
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
        dispatch: DispatchWire? = nil,
        planner: String? = nil,
        checkCommand: [String],
        checkMode: CheckMode? = nil,
        workDirOverride: String? = nil,
        previewOptions: PreviewGateOptions = .init(),
        requireModelChoice: Bool = false,
        contextCapsule: ContextCapsuleWire? = nil, disablePlaybook: Bool = false,
        autoStartDriver: Bool
    ) async throws {
        let bin = try requireExecutable()
        actionsInFlight += 1
        defer { finishAction() }

        let normalizedProject = (projectPath?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false)
            ? projectPath?.trimmingCharacters(in: .whitespacesAndNewlines)
            : nil

        let (dbPath, managedWorkDir) = try allocateManagedRunPaths(slug: "run")
        let workDirPath = workDirOverride ?? managedWorkDir
        let canonicalDB = ProjectRunsScanner.canonicalPath(dbPath)
        creatingDatabasePaths.insert(canonicalDB)
        defer { creatingDatabasePaths.remove(canonicalDB) }
        let client = QiaoIPCClient(executableURL: bin, databaseURL: URL(fileURLWithPath: dbPath))
        defer { Task { await client.close() } }

        do {
            _ = try await client.submitAuto(request: request, projectPath: normalizedProject, dispatch: dispatch,
                                            planner: planner,
                                            contextCapsule: contextCapsule, disablePlaybook: disablePlaybook)
        } catch {
            if planner == nil && dispatch?.agents.contains(where: TaskWire.desktopAgents.contains) != true && Self.isUnsupportedOperationError(error) {
                let fallback = PipelinePresets.autoDesignFallbackPipeline(hasProject: normalizedProject != nil)
                _ = try await client.submit(pipeline: fallback, request: request, projectPath: normalizedProject,
                                            contextCapsule: contextCapsule, disablePlaybook: disablePlaybook)
            } else {
                throw error
            }
        }

        let record = RunRecord(
            title: runTitle(title, request: request),
            databasePath: dbPath,
            workDirPath: workDirPath,
            projectPath: normalizedProject,
            checkCommand: checkCommand,
            checkMode: checkMode,
            previewOptions: previewOptions,
            originalRequest: request,
            lastKnownStatus: "pending"
        )
        rememberCheck(record.checkCommand, forProjectPath: normalizedProject)
        runs.insert(record, at: 0)
        selectedRunID = record.id
        savePersistedRuns()

        Task { await RunAttentionNotifier.shared.requestAuthorizationInForeground() }

        do {
            if requireModelChoice {
                _ = try await client.setModelPolicy(requireChoice: true)
            } else {
                try await applyAutoModelPreferences(using: client)
            }
            if autoStartDriver {
                // Older helpers assign unbound text tasks to their external MCP inbox.
                let needsDriver = if normalizedProject == nil {
                    try await client.snapshot().tasks.contains(where: \.isLocalAgent)
                } else { true }
                if needsDriver {
                    _ = try await client.start(projectPath: normalizedProject, workDirPath: workDirPath, check: record.checkCommand, checkMode: record.checkMode,
                                               previewOptions: previewOptions)
                }
            }
        } catch {
            if selectedRunID == record.id {
                bannerErrorMessage = "运行已创建，后续设置或启动失败。请在这个运行中继续。\n" + error.localizedDescription
            }
        }
    }

    // submit_auto owns its topology. Apply desktop preferences to its queued native nodes before start.
    private func applyAutoModelPreferences(using client: QiaoIPCClient) async throws {
        let byAgent = Dictionary(uniqueKeysWithValues: TaskWire.nativeAgents.map {
            ($0, RoleModelPreference.load(for: $0, from: preferences))
        }).filter { $0.value != RoleModelPreference() }
        guard !byAgent.isEmpty else { return }
        for task in try await client.snapshot().tasks where task.status == "queued" {
            guard let preference = byAgent[task.agent], let attempt = try await client.attempts(task: task.id).last else { continue }
            let model = attempt.modelSelected == true ? nil : preference.model
            let effort = attempt.requestedReasoningEffort == nil ? preference.effort : nil
            if model != nil || effort != nil {
                try await client.selectModel(task: task.id, expectedAttempt: attempt.number,
                    choice: model.map(ModelSelectionChoice.specific) ?? .inherit,
                    effort: effort.map(ModelSelectionChoice.specific) ?? .inherit)
            }
        }
    }

    public func createStandaloneTaskRun(
        agent: String,
        instruction: String,
        title: String = "",
        contextCapsule: ContextCapsuleWire? = nil
    ) async throws {
        if TaskWire.localAgents.contains(agent) {
            let pipeline = PipelineWire(nodes: [
                PipelineNodeWire(id: "task", agent: agent, instruction: "根据用户需求交付文本结果。", role: "plan")
            ])
            try await createPipelineRun(title: title, pipeline: pipeline, request: instruction,
                                        projectPath: nil, checkCommand: [], contextCapsule: contextCapsule, autoStartDriver: true)
            return
        }
        let bin = try requireExecutable()
        actionsInFlight += 1
        defer { finishAction() }

        let (dbPath, workDirPath) = try allocateManagedRunPaths(slug: "inbox")
        let canonicalDB = ProjectRunsScanner.canonicalPath(dbPath)
        creatingDatabasePaths.insert(canonicalDB)
        defer { creatingDatabasePaths.remove(canonicalDB) }
        let client = QiaoIPCClient(executableURL: bin, databaseURL: URL(fileURLWithPath: dbPath))
        do {
            // Standalone MCP inboxes accept one text instruction.
            let handoff = contextCapsule.map { "\n\n" + $0.legacyPrompt } ?? ""
            _ = try await client.enqueue(agent: agent, instruction: instruction + handoff)
            await client.close()
        } catch {
            await client.close()
            throw error
        }

        let record = RunRecord(
            title: runTitle(title, request: instruction),
            databasePath: dbPath,
            workDirPath: workDirPath,
            projectPath: nil,
            checkCommand: [],
            originalRequest: instruction,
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

        // Discovery or another Open command may have registered the same file while IPC was in flight.
        if let existing = runs.first(where: { ProjectRunsScanner.canonicalPath($0.databasePath) == canonicalTarget }) {
            selectedRunID = existing.id
            return
        }
        let inferredTitle = snap.tasks.compactMap {
            ParsedTaskInstruction.parse($0.instruction).userRequest
        }.first.map { String($0.prefix(48)) } ?? url.deletingPathExtension().lastPathComponent

        let defaultWorkDir = existingConfig?.workDir ?? url.deletingLastPathComponent()
            .appendingPathComponent("\(url.deletingPathExtension().lastPathComponent)-worktrees")
            .path(percentEncoded: false)
        let record = RunRecord(
            title: inferredTitle,
            databasePath: url.path(percentEncoded: false),
            workDirPath: defaultWorkDir,
            projectPath: existingConfig?.project ?? snap.project?.root,
            checkCommand: existingConfig?.check ?? [],
            checkMode: existingConfig?.effectiveCheckMode,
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

    public func startDriver(overrideWorkDir: String? = nil, overrideCheck: [String]? = nil,
                            checkMode: CheckMode? = nil, overridePreviewOptions: PreviewGateOptions? = nil) async {
        guard let activeClient, let run = selectedRun else { return }
        let projectPath = snapshot?.project?.root ?? run.projectPath

        let workDir = overrideWorkDir ?? run.workDirPath
        let mode = checkMode ?? overrideCheck.map { .legacy(check: $0) } ?? savedRunConfig?.effectiveCheckMode ?? run.checkMode
        let check = mode == .aiReviewOnly ? [] : (overrideCheck ?? savedRunConfig?.check ?? run.checkCommand)
        let previewOptions = overridePreviewOptions ?? savedRunConfig?.previewOptions ?? run.previewOptions

        actionsInFlight += 1
        defer { finishAction() }
        bannerErrorMessage = nil

        do {
            _ = try await activeClient.start(
                projectPath: projectPath,
                workDirPath: workDir,
                check: check, checkMode: mode, previewOptions: previewOptions
            )
            rememberCheck(check, forProjectPath: projectPath)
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
        choice: ModelSelectionChoice,
        effort: ModelSelectionChoice = .inherit
    ) async {
        guard let activeClient else { return }
        actionsInFlight += 1
        defer { finishAction() }
        bannerErrorMessage = nil

        do {
            _ = try await activeClient.selectModel(
                task: taskID,
                expectedAttempt: expectedAttempt,
                choice: choice, effort: effort
            )
            guard self.activeClient === activeClient else { return }
            taskAttempts.removeValue(forKey: taskID)
            await refreshRun(using: activeClient, full: true)
        } catch {
            guard self.activeClient === activeClient else { return }
            bannerErrorMessage = error.localizedDescription
        }
    }

    public func assignModels(_ rows: [BatchModelAssignment], to runID: UUID) async -> [Int64: String] {
        func failures(_ message: String) -> [Int64: String] { Dictionary(uniqueKeysWithValues: rows.map { ($0.id, message) }) }
        guard let client = activeClient, selectedRunID == runID else { return failures("运行已切换。") }
        actionsInFlight += 1
        defer { finishAction() }
        let waiting: [AwaitingModelWire]
        do { waiting = try await client.modelPolicy().awaiting }
        catch { return failures(error.localizedDescription) }
        var errors: [Int64: String] = [:]
        for row in rows {
            guard activeClient === client, selectedRunID == runID else { errors[row.id] = "运行已切换。"; continue }
            guard waiting.contains(row.task) else { errors[row.id] = "这次尝试已变化或已选定模型。"; continue }
            do {
                try await client.selectModel(task: row.id, expectedAttempt: row.task.attempt,
                                             choice: row.model, effort: row.effort)
                if activeClient === client { taskAttempts.removeValue(forKey: row.id) }
            } catch { errors[row.id] = error.localizedDescription }
        }
        if activeClient === client { await refreshRun(using: client, full: true) }
        return errors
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
        guard !isPerformingAction else { return }
        _ = await performTaskAction(resume: .ifConfigured, capability: .resolveConflict) { client in
            try await client.resolveConflict(task: taskID, expectedAttempt: expectedAttempt,
                                             agent: agent, model: model, reasoningEffort: reasoningEffort)
        }
    }

    public func continueIntegration(taskID: Int64, expectedAttempt: UInt32) async {
        _ = await performTaskAction(resume: .ifConfigured) { client in
            try await client.continueIntegration(task: taskID, expectedAttempt: expectedAttempt)
        }
    }

    public func cancelTask(_ taskID: Int64) async {
        _ = await performTaskAction { try await $0.cancelTask(task: taskID) }
    }

    public func sendGuidance(taskID: Int64, text: String) async -> GuidanceReceiptWire? {
        await performTaskAction(capability: .persistentGuidance) { try await $0.guidance(task: taskID, text: text) }
    }

    public func sendGuidance(taskID: Int64, expectedAttempt: UInt32, message: String,
                             mode: SteeringMode, invalidateInFlight: Bool = false) async -> GuidanceReceiptWire? {
        await performTaskAction(capability: .steer) {
            try await $0.steer(task: taskID, message: message, expectedAttempt: expectedAttempt,
                               mode: mode, invalidateInFlight: invalidateInFlight)
        }
    }

    public func takeoverTask(taskID: Int64, expectedAttempt: UInt32, to: String, model: String? = nil,
                             effort: String? = nil, reason: String? = nil, preserveWorktree: Bool = false,
                             forceStop: Bool = false) async -> TakeoverReceiptWire? {
        await performTaskAction(resume: .after("任务已转交"), capability: .takeover) {
            try await $0.takeover(task: taskID, to: to, expectedAttempt: expectedAttempt, model: model,
                                  effort: effort, reason: reason, preserveWorktree: preserveWorktree, forceStop: forceStop)
        }
    }

    public func submitHumanPatch(taskID: Int64, expectedAttempt: UInt32, summary: String? = nil) async -> HumanPatchReceiptWire? {
        await performTaskAction(resume: .after("人工修改已提交"), capability: .humanPatch) {
            try await $0.humanPatch(task: taskID, expectedAttempt: expectedAttempt, summary: summary)
        }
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
        await performTaskAction(resume: .ifConfigured) { client in
            try await client.retry(task: taskID, abandonClaim: abandonClaim, expectedAttempt: expectedAttempt,
                                   choice: choice, feedback: feedback)
        } != nil
    }

    private enum DriverResume {
        case ifConfigured
        case after(String)
    }

    public func loadTaskQuestions(taskID: Int64) async {
        guard let client = activeClient, snapshot?.pendingQuestions != nil,
              loadingTaskQuestions.insert(taskID).inserted else { return }
        defer { if activeClient === client { loadingTaskQuestions.remove(taskID) } }
        await refreshQuestionHistory(taskID: taskID, client: client)
    }

    func refreshQuestionHistory(taskID: Int64?, client: QiaoIPCClient) async {
        guard activeClient === client else { return }
        let refreshID = appliedRefreshID
        guard let cards = try? await client.questions(taskID: taskID),
              activeClient === client, refreshID == appliedRefreshID else { return }
        updateQuestionHistory(with: cards)
        if taskID == nil { needsQuestionHistory = false }
    }

    func updateQuestionHistory(with cards: [TaskQuestionCardWire] = []) {
        // Closed cards are immutable. A late per-task read must preserve replies
        // already loaded for other tasks. Only the snapshot advertises live prompts.
        var byID = Dictionary(uniqueKeysWithValues: (snapshot?.activePendingQuestions ?? []).map { ($0.id, $0) })
        for card in runQuestions where card.status != "pending" { byID[card.id] = card }
        for card in cards where card.status != "pending" { byID[card.id] = card }
        runQuestions = byID.values.sorted { $0.id < $1.id }
    }

    public func answerQuestion(questionID: Int64, answers: [QuestionAnswerWire], skipped: Bool = false) async throws {
        guard let client = activeClient else { throw QiaoAPIError(code: "not_connected", message: "请先连接运行。") }
        actionsInFlight += 1
        defer { finishAction() }
        let card: TaskQuestionCardWire
        do {
            card = try await client.answerQuestion(questionID: questionID, answers: answers, skipped: skipped)
        } catch {
            // Another window may already have answered or cancelled this card.
            await refreshRun(using: client, full: true)
            throw error
        }
        guard activeClient === client else { return }
        // Invalidate polls that read the card before the backend accepted the answer.
        nextRefreshID += 1
        appliedRefreshID = nextRefreshID
        if var snap = snapshot {
            snap.pendingQuestions?.removeAll { $0.id == card.id }
            snapshot = snap
            syncRunRecordMetadata(from: snap, sessions: hasSessionSample ? sessions : nil)
        }
        updateQuestionHistory(with: [card])
        await refreshRun(using: client, full: true)
    }

    private func performTaskAction<T: Sendable>(resume: DriverResume? = nil, capability: BackendCapability? = nil,
                                                _ operation: (QiaoIPCClient) async throws -> T?) async -> T? {
        guard let activeClient, capability.map(backendCapabilities.contains) != false else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        bannerErrorMessage = nil

        do {
            guard let result = try await operation(activeClient) else {
                if self.activeClient === activeClient, let capability { backendCapabilities.remove(capability) }
                return nil
            }
            if let resume {
                await refreshAfterRequeue(client: activeClient, resume: resume)
            } else {
                await refreshRun(using: activeClient, full: true)
            }
            return self.activeClient === activeClient ? result : nil
        } catch {
            guard self.activeClient === activeClient else { return nil }
            if let capability, Self.isUnsupportedOperationError(error) {
                backendCapabilities.remove(capability)
            } else {
                // A rejected resolution may already have recorded a new failed attempt.
                if capability == .resolveConflict { await refreshRun(using: activeClient, full: true) }
                if self.activeClient === activeClient { bannerErrorMessage = error.localizedDescription }
            }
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

    private func refreshAfterRequeue(client: QiaoIPCClient, resume: DriverResume = .ifConfigured) async {
        var wakeError: String?
        var applied = "任务已重新排队"
        do {
            switch resume {
            case .ifConfigured:
                if try await client.runConfig() != nil { _ = try await client.resume() }
            case .after(let message):
                applied = message
                _ = try await client.resume()
            }
        } catch {
            wakeError = error.localizedDescription
        }
        await refreshRun(using: client, full: true)
        if activeClient === client, let wakeError {
            if case .after = resume, snapshot?.status == "completed" { return }
            let recovery = savedRunConfig == nil ? "请在运行顶部点「启动」配置执行器。" : "可直接重试恢复。"
            bannerErrorMessage = applied + "。恢复后台失败，" + recovery + "\n" + wakeError
        }
    }

    public func approveIntegrationCandidate(taskID: Int64, expectedCommit: String, reviewRevision: Int64,
                                            delivery: ApprovalDelivery = .init()) async throws {
        guard let activeClient,
               let projectPath = snapshot?.project?.root ?? selectedRun?.projectPath else {
            throw QiaoAPIError(code: "missing_project", message: "当前运行未选择项目文件夹")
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

    public func continueConversation(fromTaskID: Int64, message: String) async throws {
        guard let client = activeClient else { throw QiaoAPIError(code: "not_connected", message: "请先连接运行。") }
        actionsInFlight += 1
        defer { finishAction() }
        bannerErrorMessage = nil

        let created: TaskWire
        do {
            created = try await client.continueTask(taskID: fromTaskID, message: message)
        } catch {
            // A driver launch can fail after the reply has already been queued.
            await refreshRun(using: client, full: true)
            throw error
        }
        guard activeClient === client else { return }
        selectedTaskID = created.id
        await refreshRun(using: client, full: true)
    }
}
