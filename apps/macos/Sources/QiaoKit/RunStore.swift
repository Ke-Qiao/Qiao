import Foundation
import Observation

// MARK: - Persisted Run Metadata

public struct RunSidebarStatus: Codable, Sendable, Equatable, Hashable {
    public var completed: UInt64?
    public var claimed: UInt64?
    public var total: UInt64?
    public var driverState: String?
    public var awaitingModel: Bool?
    public var awaitingQuestion: Bool?
    public var waitingMCP: Bool?
    public var awaitingApproval: Bool?
    public var attentionTasks: [MenuBarAttentionItem]?

    public init() {}
}

public enum RunAttentionReason: String, Sendable {
    case failed = "执行失败"
    case interrupted = "已中断"
    case awaitingQuestion = "待回答"
    case awaitingModel = "待选模型"
    case waitingMCP = "待连接 MCP"
    case approval = "待合入"
}

public struct RunRecord: Codable, Sendable, Equatable, Hashable, Identifiable {
    public var id: UUID
    public var title: String
    public var databasePath: String
    public var workDirPath: String
    public var projectPath: String?
    public var checkCommand: [String]
    public var checkMode: CheckMode
    public var previewOptions: PreviewGateOptions
    public var pullRequestURL: URL?
    public var originalRequest: String?
    public var createdAt: Date
    public var lastViewedAt: Date?
    public var lastKnownStatus: String
    public var isApproved: Bool
    public var isPinned: Bool
    public var isUnread: Bool
    public var isArchived: Bool
    public var isImported: Bool
    public var sidebarStatus = RunSidebarStatus()

    public init(
        id: UUID = UUID(),
        title: String,
        databasePath: String,
        workDirPath: String,
        projectPath: String?,
        checkCommand: [String],
        checkMode: CheckMode? = nil,
        previewOptions: PreviewGateOptions = .init(),
        originalRequest: String? = nil,
        createdAt: Date = Date(),
        lastKnownStatus: String = "pending",
        isApproved: Bool = false,
        isPinned: Bool = false,
        isUnread: Bool = false,
        isArchived: Bool = false,
        isImported: Bool = false
    ) {
        self.id = id
        self.title = title
        self.databasePath = databasePath
        self.workDirPath = workDirPath
        self.projectPath = projectPath
        self.checkMode = checkMode ?? .legacy(check: checkCommand)
        self.checkCommand = self.checkMode == .aiReviewOnly ? [] : checkCommand
        self.previewOptions = previewOptions
        self.originalRequest = originalRequest
        self.createdAt = createdAt
        self.lastKnownStatus = lastKnownStatus
        self.isApproved = isApproved
        self.isPinned = isPinned
        self.isUnread = isUnread
        self.isArchived = isArchived
        self.isImported = isImported
    }

    enum CodingKeys: String, CodingKey {
        case id, title, databasePath, workDirPath, projectPath, checkCommand, originalRequest, createdAt
        case lastKnownStatus, isApproved, isPinned, isUnread, isArchived, isImported
        case sidebarStatus, lastViewedAt, previewOptions, pullRequestURL, checkMode
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(UUID.self, forKey: .id)
        title = try c.decode(String.self, forKey: .title)
        databasePath = try c.decode(String.self, forKey: .databasePath)
        workDirPath = try c.decode(String.self, forKey: .workDirPath)
        projectPath = try c.decodeIfPresent(String.self, forKey: .projectPath)
        checkCommand = try c.decodeIfPresent([String].self, forKey: .checkCommand) ?? []
        checkMode = try c.decodeIfPresent(CheckMode.self, forKey: .checkMode) ?? .legacy(check: checkCommand)
        previewOptions = try c.decodeIfPresent(PreviewGateOptions.self, forKey: .previewOptions) ?? .init()
        pullRequestURL = try c.decodeIfPresent(URL.self, forKey: .pullRequestURL)
        originalRequest = try c.decodeIfPresent(String.self, forKey: .originalRequest)
        createdAt = try c.decode(Date.self, forKey: .createdAt)
        lastViewedAt = try c.decodeIfPresent(Date.self, forKey: .lastViewedAt)
        lastKnownStatus = try c.decodeIfPresent(String.self, forKey: .lastKnownStatus) ?? "pending"
        isApproved = try c.decodeIfPresent(Bool.self, forKey: .isApproved) ?? false
        isPinned = try c.decodeIfPresent(Bool.self, forKey: .isPinned) ?? false
        isUnread = try c.decodeIfPresent(Bool.self, forKey: .isUnread) ?? false
        isArchived = try c.decodeIfPresent(Bool.self, forKey: .isArchived) ?? false
        isImported = try c.decodeIfPresent(Bool.self, forKey: .isImported) ?? false
        sidebarStatus = try c.decodeIfPresent(RunSidebarStatus.self, forKey: .sidebarStatus) ?? .init()
    }

    public var attentionReasons: [RunAttentionReason] {
        guard !isApproved, lastKnownStatus != "cancelled" else { return [] }
        var reasons: [RunAttentionReason] = []
        if sidebarStatus.awaitingQuestion == true { reasons.append(.awaitingQuestion) }
        if lastKnownStatus == "failed" || sidebarStatus.driverState == "failed" { reasons.append(.failed) }
        if sidebarStatus.driverState == "interrupted" || lastKnownStatus == "interrupted" { reasons.append(.interrupted) }
        if sidebarStatus.awaitingModel == true || lastKnownStatus == "awaiting_model" { reasons.append(.awaitingModel) }
        if sidebarStatus.waitingMCP == true || lastKnownStatus == "waiting_mcp" { reasons.append(.waitingMCP) }
        if lastKnownStatus == "completed", sidebarStatus.awaitingApproval != false { reasons.append(.approval) }
        return reasons
    }

    public var needsAttention: Bool { !isArchived && !attentionReasons.isEmpty }

    mutating func updateStatus(snapshot: SnapshotWire, driver: DriverStatusWire?, models: ModelPolicyWire?, sessions: [MCPSessionWire]?, events: [RunEventWire] = []) {
        lastKnownStatus = snapshot.status
        isApproved = snapshot.approval != nil
        projectPath = projectPath ?? snapshot.project?.root
        sidebarStatus.total = UInt64(snapshot.tasks.count)
        sidebarStatus.awaitingQuestion = !snapshot.activePendingQuestions.isEmpty
        sidebarStatus.attentionTasks = MenuBarAttentionItem.items(snapshot: snapshot, policy: models, events: events,
                                                                 previous: sidebarStatus.attentionTasks ?? [])
        sidebarStatus.completed = UInt64(snapshot.tasks.filter { $0.status == "completed" }.count)
        sidebarStatus.claimed = UInt64(snapshot.tasks.count { $0.status == "claimed" })
        sidebarStatus.awaitingApproval = snapshot.status == "completed"
            ? snapshot.reviewGatePassed != false && snapshot.activeReviewRevision != nil && snapshot.approval == nil : nil
        if let driver { sidebarStatus.driverState = driver.state }
        if let models { sidebarStatus.awaitingModel = !models.awaiting.isEmpty }
        else if !snapshot.tasks.contains(where: { $0.isNative && $0.status == "queued" }) {
            sidebarStatus.awaitingModel = false
        }
        let ready = snapshot.readyExternalTasks
        if ready.isEmpty {
            sidebarStatus.waitingMCP = false
        } else if let sessions {
            let online = Set(sessions.map(\.agent))
            sidebarStatus.waitingMCP = ready.contains { !online.contains($0.agent) }
        }
    }

    public var projectDisplayName: String {
        guard let projectPath, !projectPath.isEmpty else { return "独立收件箱" }
        return URL(fileURLWithPath: projectPath).lastPathComponent
    }

    public var projectGroupKey: String { Self.projectGroupKey(for: projectPath) }

    static func projectGroupKey(for projectPath: String?) -> String {
        guard let projectPath, !projectPath.isEmpty else { return "__standalone__" }
        return (projectPath as NSString).standardizingPath
    }
}

// MARK: - Derived Snapshot Render Cache (E2) & Per-Attempt Activity Stream State

public struct DerivedSnapshot: Sendable, Equatable {
    public let cursor: Int64
    public let status: String
    public let taskCount: Int
    public let edgeCount: Int
    public let layout: DAGLayoutResult
    let hasParallelCodingTasks: Bool
    public let parsedInstructions: [Int64: ParsedTaskInstruction]
    public let userRequest: String?

    public static func build(from snapshot: SnapshotWire) -> DerivedSnapshot {
        let layout = DAGLayoutEngine.compute(tasks: snapshot.tasks, edges: snapshot.edges)
        var parsedMap: [Int64: ParsedTaskInstruction] = [:]
        var firstRequest: String?
        for task in snapshot.tasks {
            let parsed = ParsedTaskInstruction.parse(task.instruction)
            parsedMap[task.id] = parsed
            if firstRequest == nil, let req = parsed.userRequest, !req.isEmpty {
                firstRequest = req
            }
        }
        return DerivedSnapshot(
            cursor: snapshot.cursor,
            status: snapshot.status,
            taskCount: snapshot.tasks.count,
            edgeCount: snapshot.edges.count,
            layout: layout,
            hasParallelCodingTasks: layout.hasParallelCodingTasks(edges: snapshot.edges),
            parsedInstructions: parsedMap,
            userRequest: firstRequest
        )
    }
}

public struct TaskActivityStreamState: Sendable, Equatable {
    public let taskID: Int64
    public let attempt: UInt32
    public var events: [AgentActivityEventWire]
    public var nextCursor: Int64
    public var truncated: Bool
    public var usage: TokenUsageWire?
    public var loadedTerminalActivity: Bool

    public init(
        taskID: Int64,
        attempt: UInt32,
        events: [AgentActivityEventWire] = [],
        nextCursor: Int64 = 0,
        truncated: Bool = false,
        usage: TokenUsageWire? = nil,
        loadedTerminalActivity: Bool = false
    ) {
        self.taskID = taskID
        self.attempt = attempt
        self.events = events
        self.nextCursor = nextCursor
        self.truncated = truncated
        self.usage = usage
        self.loadedTerminalActivity = loadedTerminalActivity
    }
}

// MARK: - Built-in Pipeline Templates & Shell Argument Tokenizer

public enum PipelinePresets {
    public static let teamPipeline = PipelineWire(nodes: [
        PipelineNodeWire(
            id: "plan",
            agent: "agy-cli",
            instruction: "请针对用户需求制定简明实现方案，包含共享接口约定、前端任务、后端任务与验收条件。",
            role: "plan"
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
            agent: "agy-cli",
            instruction: "总结本次集成的代码改动、执行的测试命令、测试结果，以及批准合入前需要人工核对的要点。",
            needs: ["test"],
            role: "report"
        )
    ])

    public static func dynamicDispatchPipeline(
        allowedAgents: [String] = ["codex", "claude"],
        maxTasks: Int = 2
    ) -> PipelineWire {
        PipelineWire(nodes: [
            PipelineNodeWire(
                id: "plan",
                agent: "agy-cli",
                instruction: "将需求拆解为彼此独立的修改任务。后端修改交由 codex，界面修改交由 claude，仅派发本次需求实际需要的角色，并在 summary 中写明共享契约与验收条件。",
                dispatch: DispatchWire(agents: allowedAgents, maxTasks: maxTasks),
                role: "plan"
            ),
            PipelineNodeWire(
                id: "test",
                agent: "integrator",
                instruction: "合并派出的全部候选提交并运行项目校验命令。",
                needs: ["plan"]
            ),
            PipelineNodeWire(
                id: "report",
                agent: "agy-cli",
                instruction: "根据真实集成结果，简明汇报代码差异、测试结论与候选提交号。",
                needs: ["test"],
                role: "report"
            )
        ])
    }

    public static func autoDesignFallbackPipeline(hasProject: Bool) -> PipelineWire {
        if hasProject {
            return PipelineWire(nodes: [
                PipelineNodeWire(
                    id: "architect",
                    agent: "agy",
                    instruction: "根据用户描述的目标自主分析仓库结构，自动设计最优执行拓扑与角色分工（codex / claude），在 summary 中给出共享接口契约与验收标准。",
                    dispatch: DispatchWire(agents: ["codex", "claude"], maxTasks: 4)
                ),
                PipelineNodeWire(
                    id: "verify",
                    agent: "integrator",
                    instruction: "合并自动编排派出的全部候选提交，运行集成测试与一致性校验。",
                    needs: ["architect"]
                ),
                PipelineNodeWire(
                    id: "summary",
                    agent: "agy",
                    instruction: "汇总自主编排执行的各阶段成果、代码变更与验证结论。",
                    needs: ["verify"]
                )
            ])
        }
        return PipelineWire(nodes: [
            PipelineNodeWire(
                id: "auto",
                agent: "agy",
                instruction: "根据用户描述的目标自主规划步骤并完成交付。"
            )
        ])
    }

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

    public static func tokenizeCommand(_ raw: String, preservingShellSyntax: Bool = false) -> [String] {
        var tokens: [String] = []
        var current = ""
        var hasToken = false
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
                hasToken = true
                escaping = true
                continue
            }
            if ch == "'" && !inDoubleQuote {
                hasToken = true
                inSingleQuote.toggle()
                continue
            }
            if ch == "\"" && !inSingleQuote {
                hasToken = true
                inDoubleQuote.toggle()
                continue
            }
            // A shell expression must keep its original quoting and operator boundaries.
            if preservingShellSyntax && !inSingleQuote
                && ((!inDoubleQuote && ("&|;<>*?()~".contains(ch) || ch.isNewline)) || "$`".contains(ch)) {
                return ["/bin/sh", "-c", raw]
            }
            if ch.isWhitespace && !inSingleQuote && !inDoubleQuote {
                if hasToken {
                    tokens.append(current)
                    current = ""
                    hasToken = false
                }
            } else {
                hasToken = true
                current.append(ch)
            }
        }
        if escaping {
            current.append("\\")
        }
        if hasToken {
            tokens.append(current)
        }
        return tokens
    }

    public static func displayCommand(_ arguments: [String]) -> String {
        arguments.map { argument in
            if !argument.isEmpty, argument.allSatisfy({ $0.isLetter || $0.isNumber || "-_./=:".contains($0) }) {
                return argument
            }
            return "'" + argument.replacingOccurrences(of: "'", with: "'\\''") + "'"
        }.joined(separator: " ")
    }
}

/// Live windows share this preference. Preview stores keep an in-memory copy.
@MainActor @Observable
private final class DeveloperModePreference {
    static let standard = DeveloperModePreference(defaults: .standard)
    let defaults: UserDefaults?
    var enabled: Bool {
        didSet { defaults?.set(enabled, forKey: WorkbenchStore.developerModeKey) }
    }

    init(defaults: UserDefaults?) {
        self.defaults = defaults
        self.enabled = defaults?.bool(forKey: WorkbenchStore.developerModeKey) ?? false
    }
}

// MARK: - Observable MainActor Workbench Coordinator

@Observable
@MainActor
public final class WorkbenchStore {
    public static let runsIndexChangedNotification = Notification.Name("io.qiao.runsIndexChanged")
    public static let externalDiscoveryEnabledKey = "io.qiao.externalDiscoveryEnabled"
    public static let developerModeKey = "io.qiao.developerMode"
    private let developerPreference: DeveloperModePreference
    public var developerMode: Bool {
        get { developerPreference.enabled }
        set { developerPreference.enabled = newValue }
    }
    public static let launchDestinationKey = "io.qiao.launchDestination"
    public static let lastRunDestination = "lastRun"

    public var runs: [RunRecord] = []
    public var selectedRunID: UUID? {
        didSet {
            if oldValue != selectedRunID && !isPreview {
                if persistsIndex, let index = runs.firstIndex(where: { $0.id == selectedRunID }) {
                    runs[index].lastViewedAt = Date()
                    savePersistedRuns()
                }
                resetAttachment()
                Task { await attachToSelectedRun() }
            }
        }
    }

    // Active Run Live State & Cached Derivations (E2)
    public var snapshot: SnapshotWire? {
        didSet {
            guard let snapshot else {
                derived = nil
                return
            }
            if let existing = derived,
               existing.cursor == snapshot.cursor,
               existing.status == snapshot.status,
               existing.taskCount == snapshot.tasks.count,
               existing.edgeCount == snapshot.edges.count {
                return
            }
            derived = DerivedSnapshot.build(from: snapshot)
        }
    }
    public private(set) var derived: DerivedSnapshot?
    public var driverStatus: DriverStatusWire?
    public internal(set) var driverLogTail: DriverLogTail?
    public var savedRunConfig: RunConfigWire?
    public var modelPolicy: ModelPolicyWire?
    public var modelCatalogs: [String: ModelCatalogWire] = [:]
    public var modelCatalogErrors: [String: String] = [:]
    public var inventory: InventoryWire?
    public var sessions: [MCPSessionWire] = []
    public internal(set) var hasSessionSample = false
    public var events: [RunEventWire] = []
    public internal(set) var runQuestions: [TaskQuestionCardWire] = []
    @ObservationIgnored var needsQuestionHistory = true
    @ObservationIgnored var loadingTaskQuestions: Set<Int64> = []
    @ObservationIgnored var nextRefreshID: UInt64 = 0
    @ObservationIgnored var appliedRefreshID: UInt64 = 0
    public var discoveredTools: [DiscoveredAgentWire] = []

    // v2 Capabilities, Usage, Activity & Streaming Check Logs
    public var backendCapabilities: Set<BackendCapability> = Set(BackendCapability.allCases)
    public internal(set) var collisionReport: CollisionReportWire?
    @ObservationIgnored var nextCollisionCheck: ContinuousClock.Instant?
    public let coordination = ProjectCoordinationStore()
    @ObservationIgnored var nextCoordCheck: ContinuousClock.Instant?
    public internal(set) var taskGuidance: [Int64: [GuidanceEntryWire]] = [:]
    public internal(set) var workerNodes: [HubNodeWire]?
    public internal(set) var hubStatus: HubStatusWire?
    public internal(set) var workerNodesError: String?
    public internal(set) var discoveredLanPeers: [DiscoveredLanPeerWire] = []
    public internal(set) var scanningLanPeers = false
    public internal(set) var hasScannedLanPeers = false
    public internal(set) var lanScanError: String?
    public internal(set) var lastConnectionBanner: String?
    public internal(set) var hubConfigurationID = UUID()
    @ObservationIgnored var hubClient: QiaoIPCClient?
    @ObservationIgnored var refreshingWorkerNodes: UUID?
    public var runUsage: RunUsageWire?
    public internal(set) var reviewVerdicts: [ReviewVerdictWire] = []
    public internal(set) var healStatus: HealStatusWire?
    @ObservationIgnored var reviewVerdictsCursor: Int64?
    public var cachedRunUsages: [UUID: RunUsageWire] = [:]
    public var taskActivityStreams: [Int64: TaskActivityStreamState] = [:]
    public var taskCheckLogStreams: [Int64: CheckLogStreamState] = [:]
    public var isShowingRunOverviewLog = false

    // Background Monitor & Unregistered Run Discovery (N2.1 + N2.4)
    public static let autoImportManagedRunsKey = "io.qiao.autoImportManagedRuns"
    public var autoImportManagedRuns: Bool { preferences.object(forKey: Self.autoImportManagedRunsKey) as? Bool ?? true }
    public var discoveredProjectRuns: [String: [DiscoveredProjectRun]] = [:]
    public var ignoredDiscoveredDatabases: Set<String> = []
    public var externalAgentProjects: [ExternalAgentProject] = []
    public var isScanningExternalAgents = false
    @ObservationIgnored var externalScanID: UUID?
    @ObservationIgnored var lastExternalScan: ExternalAgentDiscovery.ScanStamp?
    public var activeSecondaryRunID: UUID?
    public var onMetadataSync: ((_ runID: UUID, _ status: String, _ isApproved: Bool, _ projectPath: String?) -> Void)?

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
    public internal(set) var conflictInfoByTask: [Int64: ConflictInfoWire] = [:]
    public internal(set) var failedConflictResolutions: [Int64: ConflictInfoWire] = [:]
    public internal(set) var contractLocks: ContractLocksWire?
    public internal(set) var inlineComments: [ReviewCandidate: [InlineDiffCommentWire]] = [:]
    public internal(set) var reclaimedWorktrees: [Int64: ReclaimedWorktreeWire] = [:]
    public internal(set) var queuedTaskReadiness: TaskReadinessWire?
    public internal(set) var dispatchPlans: [Int64: DispatchPlanRecord] = [:]
    public var liveTaskWork: [Int64: LiveTaskWorkSnapshot] = [:]
    public var isLoadingReview = false
    public var isPerformingAction: Bool { actionsInFlight > 0 }
    var actionsInFlight = 0
    var retiredClients: [QiaoIPCClient] = []

    // Diagnostics & User Feedback
    public var resolvedExecutableURL: URL?
    public internal(set) var backendVersion: String?
    public internal(set) var environmentInventory: InventoryWire?
    public var agentEnvironment: AgentEnvironmentWire?
    public var isProbingAgentEnvironment = false
    public var bannerErrorMessage: String?

    public let isPreview: Bool
    public let templateStore: PipelineTemplateStore
    let persistsIndex: Bool

    var activeClient: QiaoIPCClient?
    var pollTask: Task<Void, Never>?
    var monitorTask: Task<Void, Never>?
    @ObservationIgnored var libraryWatcher: ManagedRunsWatcher?
    @ObservationIgnored var monitorTickInProgress = false
    @ObservationIgnored var monitorTickRequested = false
    @ObservationIgnored var creatingDatabasePaths: Set<String> = []
    let statusMonitor = RunStatusMonitor()
    let storageRootURL: URL
    let preferences: UserDefaults
    var managedRunsRootURL: URL { storageRootURL.appendingPathComponent("Runs", isDirectory: true) }
    let indexFileURL: URL
    let ignoredDatabasesURL: URL

    public init(customStorageRoot: URL? = nil, preview: Bool = false, persistsIndex: Bool = true,
                preferences: UserDefaults = .standard) {
        let baseDir: URL
        if let customStorageRoot {
            baseDir = customStorageRoot
        } else {
            let appSupport = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first!
            baseDir = appSupport.appendingPathComponent("Qiao", isDirectory: true)
        }
        self.storageRootURL = baseDir
        self.preferences = preferences
        if preview {
            self.developerPreference = DeveloperModePreference(defaults: nil)
        } else if preferences === UserDefaults.standard {
            self.developerPreference = .standard
        } else {
            self.developerPreference = DeveloperModePreference(defaults: preferences)
        }
        self.indexFileURL = baseDir.appendingPathComponent("runs-index.json")
        self.ignoredDatabasesURL = baseDir.appendingPathComponent("ignored-databases.json")
        self.isPreview = preview
        self.templateStore = PipelineTemplateStore(
            customDirectory: baseDir.appendingPathComponent("Templates", isDirectory: true),
            preview: preview
        )
        self.persistsIndex = persistsIndex

        guard !preview else { return }
        do {
            try ensurePrivateDirectory(at: baseDir)
            try ensurePrivateDirectory(at: managedRunsRootURL)
        }
        catch { bannerErrorMessage = error.localizedDescription }
        if persistsIndex {
            loadPersistedRuns()
            loadIgnoredDatabases()
        }
        refreshExecutableLocation()
    }

    public func setPreviewDriverLogTail(_ tail: DriverLogTail?) {
        guard isPreview else { return }
        driverLogTail = tail
    }

    public func detach() async {
        runQuestions = []
        snapshot?.pendingQuestions = nil
        needsQuestionHistory = true
        loadingTaskQuestions = []
        resetHubClient()
        pollTask?.cancel()
        pollTask = nil
        monitorTask?.cancel()
        monitorTask = nil
        libraryWatcher = nil
        if let client = activeClient {
            activeClient = nil
            if isPerformingAction { retiredClients.append(client) }
            else { await client.close() }
        }
    }

    func finishAction() {
        actionsInFlight -= 1
        if !isPerformingAction && !retiredClients.isEmpty {
            let clients = retiredClients
            retiredClients.removeAll()
            Task { for client in clients { await client.close() } }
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

    public func currentVerdict(for task: TaskWire) -> ReviewVerdictWire? {
        guard task.role == "review", task.status == "completed" else { return nil }
        let currentAttempt = taskAttempts[task.id]?.last?.number
        // Rust records a verdict and completes its attempt in the same transaction.
        // Unselected nodes may not have a local attempt history.
        guard let latest = reviewVerdicts.last(where: { $0.taskID == task.id }),
              currentAttempt == nil || latest.attempt == currentAttempt else { return nil }
        return latest
    }

    public var effectiveRunUsage: RunUsageWire? {
        if let runUsage { return runUsage }
        guard let id = selectedRunID else { return nil }
        return cachedRunUsages[id]
    }

    public func parsedInstruction(for task: TaskWire) -> ParsedTaskInstruction {
        if let cached = derived?.parsedInstructions[task.id] {
            return cached
        }
        return ParsedTaskInstruction.parse(task.instruction)
    }

    public func refreshExecutableLocation() {
        let located = BackendLocator.resolve(customPath: preferences.string(forKey: BackendLocator.userDefaultsKey))
        if located != resolvedExecutableURL {
            statusMonitor.reset()
            backendCapabilities = Set(BackendCapability.allCases)
            resetHubClient()
            backendVersion = nil
            environmentInventory = nil
            agentEnvironment = nil
            discoveredTools = []
        }
        resolvedExecutableURL = located
    }

    public func bootstrap() async {
        guard !isPreview else { return }
        refreshExecutableLocation()
        async let envTask: Void = refreshEnvironmentDiagnostics()
        async let extTask: Void = refreshExternalAgentProjects(force: false)
        _ = await (envTask, extTask)
        startBackgroundMonitorIfNeeded()
        if selectedRunID != nil {
            await attachToSelectedRun()
        } else {
            let defaults = UserDefaults.standard
            if defaults.string(forKey: Self.launchDestinationKey) == "last_run" {
                defaults.set(Self.lastRunDestination, forKey: Self.launchDestinationKey)
            }
            restoreLaunchDestination(defaults.string(forKey: Self.launchDestinationKey))
        }
    }

    func restoreLaunchDestination(_ destination: String?) {
        guard destination == Self.lastRunDestination, selectedRunID == nil else { return }
        let visible = runs.filter { !$0.isArchived }
        selectedRunID = visible.filter { $0.lastViewedAt != nil }.max {
            ($0.lastViewedAt ?? .distantPast) < ($1.lastViewedAt ?? .distantPast)
        }?.id ?? visible.first?.id ?? runs.first?.id
    }
}
