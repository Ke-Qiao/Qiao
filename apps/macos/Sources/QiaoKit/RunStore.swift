import Foundation
import Observation

// MARK: - Persisted Run Metadata

public struct RunRecord: Codable, Sendable, Equatable, Hashable, Identifiable {
    public var id: UUID
    public var title: String
    public var databasePath: String
    public var workDirPath: String
    public var projectPath: String?
    public var checkCommand: [String]
    public var createdAt: Date
    public var lastKnownStatus: String
    public var isApproved: Bool
    public var isPinned: Bool
    public var isUnread: Bool
    public var isArchived: Bool

    public init(
        id: UUID = UUID(),
        title: String,
        databasePath: String,
        workDirPath: String,
        projectPath: String?,
        checkCommand: [String],
        createdAt: Date = Date(),
        lastKnownStatus: String = "pending",
        isApproved: Bool = false,
        isPinned: Bool = false,
        isUnread: Bool = false,
        isArchived: Bool = false
    ) {
        self.id = id
        self.title = title
        self.databasePath = databasePath
        self.workDirPath = workDirPath
        self.projectPath = projectPath
        self.checkCommand = checkCommand
        self.createdAt = createdAt
        self.lastKnownStatus = lastKnownStatus
        self.isApproved = isApproved
        self.isPinned = isPinned
        self.isUnread = isUnread
        self.isArchived = isArchived
    }

    enum CodingKeys: String, CodingKey {
        case id, title, databasePath, workDirPath, projectPath, checkCommand, createdAt, lastKnownStatus, isApproved, isPinned, isUnread, isArchived
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(UUID.self, forKey: .id)
        title = try c.decode(String.self, forKey: .title)
        databasePath = try c.decode(String.self, forKey: .databasePath)
        workDirPath = try c.decode(String.self, forKey: .workDirPath)
        projectPath = try c.decodeIfPresent(String.self, forKey: .projectPath)
        checkCommand = try c.decodeIfPresent([String].self, forKey: .checkCommand) ?? []
        createdAt = try c.decode(Date.self, forKey: .createdAt)
        lastKnownStatus = try c.decodeIfPresent(String.self, forKey: .lastKnownStatus) ?? "pending"
        isApproved = try c.decodeIfPresent(Bool.self, forKey: .isApproved) ?? false
        isPinned = try c.decodeIfPresent(Bool.self, forKey: .isPinned) ?? false
        isUnread = try c.decodeIfPresent(Bool.self, forKey: .isUnread) ?? false
        isArchived = try c.decodeIfPresent(Bool.self, forKey: .isArchived) ?? false
    }

    public var projectDisplayName: String {
        guard let projectPath, !projectPath.isEmpty else { return "独立收件箱" }
        return URL(fileURLWithPath: projectPath).lastPathComponent
    }

    public var projectGroupKey: String {
        guard let projectPath, !projectPath.isEmpty else { return "__standalone__" }
        return (projectPath as NSString).standardizingPath
    }
}

// MARK: - Built-in Pipeline Templates & Shell Argument Tokenizer

public enum PipelinePresets {
    public static let teamPipeline = PipelineWire(nodes: [
        PipelineNodeWire(
            id: "plan",
            agent: "agy",
            instruction: "请针对用户需求制定简明实现方案，包含共享接口约定、前端任务、后端任务与验收条件。"
        ),
        PipelineNodeWire(
            id: "frontend",
            agent: "claude",
            instruction: "在当前独立工作目录中按共享接口实现前端任务，并说明修改的文件。",
            needs: ["plan"]
        ),
        PipelineNodeWire(
            id: "backend",
            agent: "codex",
            instruction: "在当前独立工作目录中按共享接口实现后端任务，并说明修改的文件。",
            needs: ["plan"]
        ),
        PipelineNodeWire(
            id: "test",
            agent: "integrator",
            instruction: "合并两个编码分支的候选提交，并运行操作者指定的集成校验命令。",
            needs: ["frontend", "backend"]
        ),
        PipelineNodeWire(
            id: "report",
            agent: "agy",
            instruction: "总结本次集成的代码改动、执行的测试命令、测试结果，以及批准合入前需要人工核对的要点。",
            needs: ["test"]
        )
    ])

    public static func dynamicDispatchPipeline(
        allowedAgents: [String] = ["codex", "claude"],
        maxTasks: Int = 2
    ) -> PipelineWire {
        PipelineWire(nodes: [
            PipelineNodeWire(
                id: "plan",
                agent: "agy",
                instruction: "将需求拆解为彼此独立的修改任务。后端修改交由 codex，界面修改交由 claude，仅派发本次需求实际需要的角色，并在 summary 中写明共享契约与验收条件。",
                dispatch: DispatchWire(agents: allowedAgents, maxTasks: maxTasks)
            ),
            PipelineNodeWire(
                id: "test",
                agent: "integrator",
                instruction: "合并派出的全部候选提交并运行项目校验命令。",
                needs: ["plan"]
            ),
            PipelineNodeWire(
                id: "report",
                agent: "agy",
                instruction: "根据真实集成结果，简明汇报代码差异、测试结论与候选提交号。",
                needs: ["test"]
            )
        ])
    }

    /// Suggests a default integration check command by inspecting repository root files.
    public static func suggestedCheckCommand(forProjectPath path: String) -> String {
        let root = URL(fileURLWithPath: path)
        let fm = FileManager.default
        if fm.fileExists(atPath: root.appendingPathComponent("Cargo.toml").path) {
            return "cargo test --offline"
        }
        if fm.fileExists(atPath: root.appendingPathComponent("Package.swift").path) {
            return "swift test"
        }
        if fm.fileExists(atPath: root.appendingPathComponent("package.json").path) {
            return "npm test"
        }
        if fm.fileExists(atPath: root.appendingPathComponent("pyproject.toml").path)
            || fm.fileExists(atPath: root.appendingPathComponent("pytest.ini").path) {
            return "pytest"
        }
        if fm.fileExists(atPath: root.appendingPathComponent("go.mod").path) {
            return "go test ./..."
        }
        return ""
    }

    /// Parses a command line string into an argument vector (`Vec<String>`) supporting single and double quotes.
    public static func tokenizeCommand(_ raw: String) -> [String] {
        var tokens: [String] = []
        var current = ""
        var inSingleQuote = false
        var inDoubleQuote = false
        var escaping = false

        for ch in raw {
            if escaping {
                current.append(ch)
                escaping = false
                continue
            }
            if ch == "\\" && !inSingleQuote {
                escaping = true
                continue
            }
            if ch == "'" && !inDoubleQuote {
                inSingleQuote.toggle()
                continue
            }
            if ch == "\"" && !inSingleQuote {
                inDoubleQuote.toggle()
                continue
            }
            if ch.isWhitespace && !inSingleQuote && !inDoubleQuote {
                if !current.isEmpty {
                    tokens.append(current)
                    current = ""
                }
            } else {
                current.append(ch)
            }
        }
        if !current.isEmpty {
            tokens.append(current)
        }
        return tokens
    }
}

// MARK: - Observable MainActor Workbench Coordinator

@Observable
@MainActor
public final class WorkbenchStore {
    public var runs: [RunRecord] = []
    public var selectedRunID: UUID? {
        didSet {
            if oldValue != selectedRunID && !isPreview {
                Task { await attachToSelectedRun() }
            }
        }
    }

    // Active Run Live State
    public var snapshot: SnapshotWire?
    public var driverStatus: DriverStatusWire?
    public var savedRunConfig: RunConfigWire?
    public var modelPolicy: ModelPolicyWire?
    public var modelCatalogs: [String: ModelCatalogWire] = [:]
    public var inventory: InventoryWire?
    public var sessions: [MCPSessionWire] = []
    public var events: [RunEventWire] = []
    public var discoveredTools: [DiscoveredAgentWire] = []

    // Selection & Inspector Cache
    public var selectedTaskID: Int64? {
        didSet {
            if oldValue != selectedTaskID && !isPreview {
                Task { await refreshSelectedTaskDetails() }
            }
        }
    }
    public var taskAttempts: [Int64: [AttemptWire]] = [:]
    public var taskReviews: [Int64: ReviewWire] = [:]
    public var liveTaskWork: [Int64: LiveTaskWorkSnapshot] = [:]
    public var isLoadingReview = false
    public var isPerformingAction = false

    // Diagnostics & User Feedback
    public var resolvedExecutableURL: URL?
    public var bannerErrorMessage: String?

    /// A preview store holds fixture data only: it never spawns `qiao` or touches disk.
    public let isPreview: Bool
    private let persistsIndex: Bool

    private var activeClient: QiaoIPCClient?
    private var pollTask: Task<Void, Never>?
    private let storageRootURL: URL
    private let indexFileURL: URL

    public init(customStorageRoot: URL? = nil, preview: Bool = false, persistsIndex: Bool = true) {
        let baseDir: URL
        if let customStorageRoot {
            baseDir = customStorageRoot
        } else {
            let appSupport = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first!
            baseDir = appSupport.appendingPathComponent("Qiao", isDirectory: true)
        }
        self.storageRootURL = baseDir
        self.indexFileURL = baseDir.appendingPathComponent("runs-index.json")
        self.isPreview = preview
        self.persistsIndex = persistsIndex

        guard !preview else { return }
        ensurePrivateDirectory(at: baseDir)
        if persistsIndex {
            loadPersistedRuns()
        }
        refreshExecutableLocation()
    }

    public func detach() async {
        pollTask?.cancel()
        pollTask = nil
        if let client = activeClient {
            await client.close()
            activeClient = nil
        }
    }

    /// Loads review evidence for one task without changing the selection.
    public func loadReview(taskID: Int64) async {
        guard !isPreview, let activeClient, taskReviews[taskID] == nil else { return }
        if let review = try? await activeClient.review(task: taskID) {
            taskReviews[taskID] = review
        }
    }

    public var selectedRun: RunRecord? {
        guard let selectedRunID else { return nil }
        return runs.first { $0.id == selectedRunID }
    }

    public var selectedTask: TaskWire? {
        guard let selectedTaskID, let snapshot else { return nil }
        return snapshot.tasks.first { $0.id == selectedTaskID }
    }

    // MARK: - Setup & Discovery

    public func refreshExecutableLocation() {
        resolvedExecutableURL = BackendLocator.resolve()
    }

    public func bootstrap() async {
        guard !isPreview else { return }
        refreshExecutableLocation()
        await refreshEnvironmentDiagnostics()
        if selectedRunID == nil, let first = runs.first(where: { !$0.isArchived }) ?? runs.first {
            selectedRunID = first.id
        } else if selectedRunID != nil {
            await attachToSelectedRun()
        }
    }

    public func refreshEnvironmentDiagnostics() async {
        guard let bin = resolvedExecutableURL else { return }
        let probeDB = storageRootURL.appendingPathComponent("probe-nonexistent.sqlite")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: probeDB)
        defer { Task { await client.close() } }
        do {
            async let docs = client.doctor()
            async let inv = client.inventory()
            discoveredTools = try await docs
            if selectedRun == nil {
                inventory = try await inv
            }
        } catch {
            // Non-fatal during startup probe
        }
    }

    // MARK: - Creating & Opening Runs

    /// Allocates a private `0700` directory in Application Support for a new run without touching `run.sqlite`
    /// so `qiao` creates the `0600` database file itself with proper application_id and schema.
    public func allocateManagedRunPaths(slug: String = "run") throws -> (dbPath: String, workDirPath: String) {
        let runsRoot = storageRootURL.appendingPathComponent("Runs", isDirectory: true)
        ensurePrivateDirectory(at: runsRoot)

        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withFullDate, .withTime, .withTimeZone]
        let stamp = formatter.string(from: Date())
            .replacingOccurrences(of: ":", with: "-")
            .replacingOccurrences(of: "+", with: "_")
        let shortID = UUID().uuidString.prefix(6).lowercased()
        let folderName = "\(stamp)-\(shortID)"
        let runFolder = runsRoot.appendingPathComponent(folderName, isDirectory: true)
        ensurePrivateDirectory(at: runFolder)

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
        isPerformingAction = true
        defer { isPerformingAction = false }

        let (dbPath, workDirPath) = try allocateManagedRunPaths(slug: "run")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: URL(fileURLWithPath: dbPath))
        do {
            _ = try await client.submit(
                pipeline: pipeline,
                request: request,
                projectPath: projectPath
            )
            if requireModelChoice {
                _ = try await client.setModelPolicy(requireChoice: true)
            }
            if autoStartDriver, let projectPath, !projectPath.isEmpty {
                _ = try await client.start(
                    projectPath: projectPath,
                    workDirPath: workDirPath,
                    check: checkCommand
                )
            }
            await client.close()
        } catch {
            await client.close()
            throw error
        }

        let cleanTitle = title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? String(request.trimmingCharacters(in: .whitespacesAndNewlines).prefix(48))
            : title
        let record = RunRecord(
            title: cleanTitle,
            databasePath: dbPath,
            workDirPath: workDirPath,
            projectPath: projectPath,
            checkCommand: checkCommand,
            lastKnownStatus: autoStartDriver ? "running" : "pending"
        )
        runs.insert(record, at: 0)
        savePersistedRuns()
        selectedRunID = record.id
    }

    public func createStandaloneTaskRun(
        agent: String,
        instruction: String
    ) async throws {
        let bin = try requireExecutable()
        isPerformingAction = true
        defer { isPerformingAction = false }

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
        savePersistedRuns()
        selectedRunID = record.id
    }

    public func openExistingDatabase(at url: URL) async throws {
        let path = url.path(percentEncoded: false)
        if let existing = runs.first(where: { $0.databasePath == path }) {
            selectedRunID = existing.id
            return
        }

        let bin = try requireExecutable()
        let client = QiaoIPCClient(executableURL: bin, databaseURL: url)
        let snap: SnapshotWire
        let existingConfig: RunConfigWire?
        do {
            snap = try await client.snapshot()
            existingConfig = try? await client.runConfig()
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
            databasePath: path,
            workDirPath: defaultWorkDir,
            projectPath: existingConfig?.project ?? snap.project?.root,
            checkCommand: suggestedCheck,
            lastKnownStatus: snap.status,
            isApproved: snap.approval != nil
        )
        runs.insert(record, at: 0)
        savePersistedRuns()
        selectedRunID = record.id
    }

    public func removeRunFromSidebar(_ id: UUID) {
        runs.removeAll { $0.id == id }
        savePersistedRuns()
        if selectedRunID == id {
            selectedRunID = runs.first(where: { !$0.isArchived })?.id
        }
    }

    public func renameRun(_ id: UUID, title: String) {
        let trimmed = title.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, let idx = runs.firstIndex(where: { $0.id == id }) else { return }
        runs[idx].title = trimmed
        savePersistedRuns()
    }

    public func togglePinRun(_ id: UUID) {
        guard let idx = runs.firstIndex(where: { $0.id == id }) else { return }
        runs[idx].isPinned.toggle()
        if runs[idx].isPinned {
            runs[idx].isArchived = false
        }
        savePersistedRuns()
    }

    public func toggleUnreadRun(_ id: UUID) {
        guard let idx = runs.firstIndex(where: { $0.id == id }) else { return }
        runs[idx].isUnread.toggle()
        savePersistedRuns()
    }

    public func markRunRead(_ id: UUID) {
        guard let idx = runs.firstIndex(where: { $0.id == id }), runs[idx].isUnread else { return }
        runs[idx].isUnread = false
        savePersistedRuns()
    }

    public func toggleArchiveRun(_ id: UUID) {
        guard let idx = runs.firstIndex(where: { $0.id == id }) else { return }
        runs[idx].isArchived.toggle()
        if runs[idx].isArchived {
            runs[idx].isPinned = false
            if selectedRunID == id {
                selectedRunID = runs.first(where: { !$0.isArchived && $0.id != id })?.id
            }
        }
        savePersistedRuns()
    }

    public func deleteRunPermanently(_ id: UUID) async {
        guard let record = runs.first(where: { $0.id == id }) else { return }
        if selectedRunID == id {
            selectedRunID = runs.first(where: { !$0.isArchived && $0.id != id })?.id
        }
        runs.removeAll { $0.id == id }
        savePersistedRuns()

        guard !isPreview else { return }

        // Best-effort cancel if unfinished
        if let bin = resolvedExecutableURL,
           FileManager.default.fileExists(atPath: record.databasePath),
           ["pending", "running", "failed"].contains(record.lastKnownStatus) {
            let client = QiaoIPCClient(executableURL: bin, databaseURL: URL(fileURLWithPath: record.databasePath))
            _ = try? await client.cancel()
            await client.close()
        }

        // Remove managed run directory if inside Qiao's Application Support/Runs folder
        let managedRunsPrefix = storageRootURL.appendingPathComponent("Runs", isDirectory: true).standardizedFileURL.path
        let dbFolder = URL(fileURLWithPath: record.databasePath).deletingLastPathComponent().standardizedFileURL
        if dbFolder.path.hasPrefix(managedRunsPrefix + "/") {
            try? FileManager.default.removeItem(at: dbFolder)
            if let projectPath = record.projectPath, !projectPath.isEmpty {
                Task.detached(priority: .utility) {
                    let proc = Process()
                    proc.executableURL = URL(fileURLWithPath: "/usr/bin/git")
                    proc.currentDirectoryURL = URL(fileURLWithPath: projectPath)
                    proc.arguments = ["worktree", "prune"]
                    proc.standardOutput = FileHandle.nullDevice
                    proc.standardError = FileHandle.nullDevice
                    try? proc.run()
                    proc.waitUntilExit()
                }
            }
        }
    }

    public func updateSelectedRunExecutionSettings(workDirPath: String, checkCommand: [String]) {
        guard let idx = runs.firstIndex(where: { $0.id == selectedRunID }) else { return }
        runs[idx].workDirPath = workDirPath
        runs[idx].checkCommand = checkCommand
        savePersistedRuns()
    }

    // MARK: - Live Run Attachment & Cursor Sync

    public func attachToSelectedRun() async {
        pollTask?.cancel()
        pollTask = nil
        if let oldClient = activeClient {
            await oldClient.close()
            activeClient = nil
        }

        snapshot = nil
        driverStatus = nil
        savedRunConfig = nil
        modelPolicy = nil
        sessions = []
        events = []
        selectedTaskID = nil
        taskAttempts = [:]
        taskReviews = [:]
        liveTaskWork = [:]
        bannerErrorMessage = nil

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

        await fullRefresh(using: client, selectDefaultTask: false)

        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                let isBusy = self?.snapshot?.status == "running"
                    || self?.snapshot?.status == "pending"
                    || self?.driverStatus?.state == "running"
                    || self?.driverStatus?.state == "starting"
                let sleepNs: UInt64 = isBusy ? 650_000_000 : 2_000_000_000
                try? await Task.sleep(nanoseconds: sleepNs)
                if Task.isCancelled { break }
                await self?.incrementalTick(using: client)
            }
        }
    }

    public func manualRefresh() async {
        guard let activeClient else {
            await attachToSelectedRun()
            return
        }
        await fullRefresh(using: activeClient, selectDefaultTask: false)
    }

    private func fullRefresh(using client: QiaoIPCClient, selectDefaultTask: Bool) async {
        do {
            async let snapTask = client.snapshot()
            async let drvTask = client.driver()
            async let cfgTask = client.runConfig()
            async let polTask = client.modelPolicy()
            async let invTask = client.inventory()
            async let sessTask = client.sessions()

            let snap = try await snapTask
            snapshot = snap
            driverStatus = try? await drvTask
            savedRunConfig = try? await cfgTask
            modelPolicy = try? await polTask
            inventory = try? await invTask
            sessions = (try? await sessTask) ?? []

            if let cfg = savedRunConfig {
                updateSelectedRunExecutionSettings(workDirPath: cfg.workDir, checkCommand: cfg.check)
            }

            // Load initial event log up to current cursor
            let evPage = try await client.events(after: 0, limit: 500)
            events = evPage.events

            syncRunRecordMetadata(from: snap)

            if selectDefaultTask, selectedTaskID == nil {
                if let awaitingFirst = modelPolicy?.awaiting.first {
                    selectedTaskID = awaitingFirst.taskID
                } else if snap.status == "completed",
                   let integrator = snap.tasks.first(where: { $0.isIntegrator }) {
                    selectedTaskID = integrator.id
                } else if let failed = snap.tasks.first(where: { $0.status == "failed" }) {
                    selectedTaskID = failed.id
                } else {
                    selectedTaskID = snap.tasks.first?.id
                }
            } else if let selectedTaskID {
                await refreshTaskDetails(taskID: selectedTaskID, using: client)
            }
        } catch {
            bannerErrorMessage = error.localizedDescription
        }
    }

    private func incrementalTick(using client: QiaoIPCClient) async {
        guard let currentSnap = snapshot else { return }
        do {
            let page = try await client.events(after: currentSnap.cursor, limit: 200)
            async let drvTask = client.driver()
            async let sessTask = client.sessions()
            async let invTask = client.inventory()
            async let polTask = client.modelPolicy()

            driverStatus = try? await drvTask
            sessions = (try? await sessTask) ?? []
            inventory = try? await invTask
            modelPolicy = try? await polTask

            if !page.events.isEmpty {
                let existingSeqs = Set(events.map(\.seq))
                let fresh = page.events.filter { !existingSeqs.contains($0.seq) }
                events.append(contentsOf: fresh)

                // Re-read atomic snapshot whenever any task/run event arrived
                let updatedSnap = try await client.snapshot()
                snapshot = updatedSnap
                syncRunRecordMetadata(from: updatedSnap)

                // Invalidate cached review/attempts for changed tasks
                for ev in fresh {
                    if let tid = ev.taskID {
                        taskReviews.removeValue(forKey: tid)
                        taskAttempts.removeValue(forKey: tid)
                    }
                }
                if let selectedTaskID {
                    await refreshTaskDetails(taskID: selectedTaskID, using: client)
                }
            } else if let selectedTaskID,
                      let task = snapshot?.tasks.first(where: { $0.id == selectedTaskID }),
                      task.status == "claimed" {
                // Poll live worktree file edits / streaming check log while the selected agent is working
                await refreshLiveWorkSnapshot(for: task)
            }
        } catch {
            // Keep UI calm during transient SQLite busy/reconnect moments
        }
    }

    public func refreshSelectedTaskDetails() async {
        guard let selectedTaskID, let activeClient else { return }
        await refreshTaskDetails(taskID: selectedTaskID, using: activeClient)
    }

    private func refreshTaskDetails(taskID: Int64, using client: QiaoIPCClient) async {
        if let attempts = try? await client.attempts(task: taskID) {
            taskAttempts[taskID] = attempts
        }
        if let task = snapshot?.tasks.first(where: { $0.id == taskID }) {
            if task.isCodingRole, modelCatalogs[task.agent] == nil {
                if let catalog = try? await client.models(agent: task.agent) {
                    modelCatalogs[task.agent] = catalog
                }
            }
            if task.isReviewableGitTask {
                isLoadingReview = true
                defer { isLoadingReview = false }
                if let rev = try? await client.review(task: taskID) {
                    taskReviews[taskID] = rev
                }
            }
            await refreshLiveWorkSnapshot(for: task)
        }
    }

    public func refreshLiveWorkSnapshot(for task: TaskWire) async {
        guard !isPreview else { return }
        guard task.isCodingRole || task.isIntegrator else { return }
        let attempt = taskAttempts[task.id]?.last?.number ?? 1
        let workDir = savedRunConfig?.workDir ?? selectedRun?.workDirPath ?? ""
        let baseCommit = snapshot?.project?.base
        let live = await LiveWorkProbe.inspect(
            task: task,
            attempt: attempt,
            workDir: workDir,
            baseCommit: baseCommit
        )
        liveTaskWork[task.id] = live
    }

    // MARK: - Run & Task Operations

    public func startDriver(overrideWorkDir: String? = nil, overrideCheck: [String]? = nil) async {
        guard let activeClient, let run = selectedRun else { return }
        let projectPath = snapshot?.project?.root ?? run.projectPath
        guard let projectPath, !projectPath.isEmpty else {
            bannerErrorMessage = "启动后台执行器需要绑定有效的 Git 仓库路径。"
            return
        }

        let workDir = overrideWorkDir ?? run.workDirPath
        let check = overrideCheck ?? run.checkCommand
        updateSelectedRunExecutionSettings(workDirPath: workDir, checkCommand: check)

        isPerformingAction = true
        defer { isPerformingAction = false }
        bannerErrorMessage = nil

        do {
            driverStatus = try await activeClient.start(
                projectPath: projectPath,
                workDirPath: workDir,
                check: check
            )
            await fullRefresh(using: activeClient, selectDefaultTask: false)
        } catch {
            bannerErrorMessage = error.localizedDescription
        }
    }

    public func resumeDriver() async {
        guard let activeClient else { return }
        isPerformingAction = true
        defer { isPerformingAction = false }
        bannerErrorMessage = nil

        do {
            driverStatus = try await activeClient.resume()
            await fullRefresh(using: activeClient, selectDefaultTask: false)
        } catch {
            bannerErrorMessage = error.localizedDescription
        }
    }

    public func setRunModelPolicy(requireChoice: Bool) async {
        guard let activeClient else { return }
        do {
            modelPolicy = try await activeClient.setModelPolicy(requireChoice: requireChoice)
        } catch {
            bannerErrorMessage = error.localizedDescription
        }
    }

    public func selectModelForTask(
        taskID: Int64,
        expectedAttempt: UInt32,
        choice: ModelSelectionChoice
    ) async {
        guard let activeClient else { return }
        isPerformingAction = true
        defer { isPerformingAction = false }
        bannerErrorMessage = nil

        do {
            _ = try await activeClient.selectModel(
                task: taskID,
                expectedAttempt: expectedAttempt,
                choice: choice
            )
            taskAttempts.removeValue(forKey: taskID)
            await fullRefresh(using: activeClient, selectDefaultTask: false)
        } catch {
            bannerErrorMessage = error.localizedDescription
        }
    }

    public func cancelCurrentRun() async {
        guard let activeClient else { return }
        isPerformingAction = true
        defer { isPerformingAction = false }
        bannerErrorMessage = nil

        do {
            _ = try await activeClient.cancel()
            await fullRefresh(using: activeClient, selectDefaultTask: false)
        } catch {
            bannerErrorMessage = error.localizedDescription
        }
    }

    public func retryTask(
        _ taskID: Int64,
        abandonClaim: Bool = false,
        expectedAttempt: UInt32? = nil,
        choice: ModelSelectionChoice = .inherit
    ) async {
        guard let activeClient else { return }
        isPerformingAction = true
        defer { isPerformingAction = false }
        bannerErrorMessage = nil

        do {
            let attemptForChoice = (choice == .inherit) ? nil : expectedAttempt
            _ = try await activeClient.retry(
                task: taskID,
                abandonClaim: abandonClaim,
                expectedAttempt: attemptForChoice,
                choice: choice
            )
            if savedRunConfig != nil && driverStatus?.state != "running" {
                driverStatus = try? await activeClient.resume()
            }
            taskReviews.removeValue(forKey: taskID)
            taskAttempts.removeValue(forKey: taskID)
            await fullRefresh(using: activeClient, selectDefaultTask: false)
        } catch {
            bannerErrorMessage = error.localizedDescription
        }
    }

    public func reviseCodingTask(
        taskID: Int64,
        expectedAttempt: UInt32,
        feedback: String,
        choice: ModelSelectionChoice = .inherit
    ) async throws {
        guard let activeClient else { return }
        isPerformingAction = true
        defer { isPerformingAction = false }
        bannerErrorMessage = nil

        _ = try await activeClient.revise(
            task: taskID,
            expectedAttempt: expectedAttempt,
            feedback: feedback,
            choice: choice
        )
        if savedRunConfig != nil && driverStatus?.state != "running" {
            driverStatus = try? await activeClient.resume()
        }
        taskReviews.removeAll()
        taskAttempts.removeAll()
        await fullRefresh(using: activeClient, selectDefaultTask: false)
    }

    public func approveIntegrationCandidate(taskID: Int64, expectedCommit: String) async throws {
        guard let activeClient,
              let projectPath = snapshot?.project?.root ?? selectedRun?.projectPath else {
            throw QiaoAPIError(code: "missing_project", message: "当前运行未绑定 Git 仓库路径")
        }
        isPerformingAction = true
        defer { isPerformingAction = false }
        bannerErrorMessage = nil

        _ = try await activeClient.approve(
            projectPath: projectPath,
            task: taskID,
            expectCommit: expectedCommit
        )
        await fullRefresh(using: activeClient, selectDefaultTask: false)
    }

    public func enqueueAdditionalStandaloneTask(agent: String, instruction: String) async throws {
        guard let activeClient else { return }
        isPerformingAction = true
        defer { isPerformingAction = false }
        bannerErrorMessage = nil

        let created = try await activeClient.enqueue(agent: agent, instruction: instruction)
        await fullRefresh(using: activeClient, selectDefaultTask: false)
        selectedTaskID = created.id
    }

    // MARK: - MCP Configuration Helper

    public func mcpCommandString(for run: RunRecord, role: String = "agy") -> String {
        let binPath = resolvedExecutableURL?.path(percentEncoded: false) ?? "qiao"
        return "\(shellQuote(binPath)) --db \(shellQuote(run.databasePath)) mcp --agent \(role)"
    }

    public func mcpCommandString(forRole role: String = "agy") -> String? {
        guard let run = selectedRun else { return nil }
        return mcpCommandString(for: run, role: role)
    }

    public func mcpServerJSONSnippet(for run: RunRecord, role: String = "agy") -> String? {
        let binPath = resolvedExecutableURL?.path(percentEncoded: false) ?? "/path/to/qiao"
        let dict: [String: Any] = [
            "mcpServers": [
                "qiao-inbox": [
                    "command": binPath,
                    "args": ["--db", run.databasePath, "mcp", "--agent", role]
                ]
            ]
        ]
        guard let data = try? JSONSerialization.data(withJSONObject: dict, options: [.prettyPrinted, .sortedKeys]),
              let str = String(data: data, encoding: .utf8) else {
            return nil
        }
        return str
    }

    public func mcpServerJSONSnippet(forRole role: String = "agy") -> String? {
        guard let run = selectedRun else { return nil }
        return mcpServerJSONSnippet(for: run, role: role)
    }

    // MARK: - Private Helpers

    private func requireExecutable() throws -> URL {
        refreshExecutableLocation()
        guard let url = resolvedExecutableURL else {
            throw QiaoAPIError(
                code: "missing_binary",
                message: "未能定位 qiao 后端可执行文件。请先运行 cargo build 或在应用设置中指定路径。"
            )
        }
        return url
    }

    private func syncRunRecordMetadata(from snap: SnapshotWire) {
        guard let idx = runs.firstIndex(where: { $0.id == selectedRunID }) else { return }
        var changed = false
        if runs[idx].lastKnownStatus != snap.status {
            runs[idx].lastKnownStatus = snap.status
            changed = true
        }
        let approved = snap.approval != nil
        if runs[idx].isApproved != approved {
            runs[idx].isApproved = approved
            changed = true
        }
        if runs[idx].projectPath == nil, let root = snap.project?.root {
            runs[idx].projectPath = root
            changed = true
        }
        if changed {
            savePersistedRuns()
        }
    }

    private func ensurePrivateDirectory(at url: URL) {
        try? FileManager.default.createDirectory(
            at: url,
            withIntermediateDirectories: true,
            attributes: [.posixPermissions: 0o700]
        )
    }

    private func loadPersistedRuns() {
        guard let data = try? Data(contentsOf: indexFileURL),
              let decoded = try? JSONDecoder().decode([RunRecord].self, from: data) else {
            return
        }
        runs = decoded
    }

    private func savePersistedRuns() {
        guard !isPreview, persistsIndex, let data = try? JSONEncoder().encode(runs) else { return }
        try? data.write(to: indexFileURL, options: .atomic)
    }

    private func shellQuote(_ value: String) -> String {
        if value.allSatisfy({ $0.isLetter || $0.isNumber || "-_./".contains($0) }) {
            return value
        }
        return "'" + value.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }
}
