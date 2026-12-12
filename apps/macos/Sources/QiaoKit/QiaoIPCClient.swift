import Foundation

// MARK: - Request Payloads (Strict snake_case & deny_unknown_fields matching api.rs)

private struct SimpleOpPayload: Encodable, Sendable {
    let op: String
}

private struct AgentEnvironmentPayload: Encodable, Sendable {
    let op = "agent_environment"
    let library: String?
    let checkAuth: Bool

    enum CodingKeys: String, CodingKey {
        case op, library
        case checkAuth = "check_auth"
    }
}

private struct SetupHostPayload: Encodable, Sendable {
    let op = "setup_host"
    let host: String
    let library: String?
    let agent: String?
    let write: Bool
    let dryRun: Bool

    enum CodingKeys: String, CodingKey {
        case op, host, library, agent, write
        case dryRun = "dry_run"
    }
}

private struct RemoveHostSetupPayload: Encodable, Sendable {
    let op = "remove_host_setup"
    let host: String
    let library: String?
}

private struct HubRequest: Encodable, Sendable {
    let op: String
    let stateDir: String?
    var host: String?
    var port: UInt16?
    var ttlSecs: UInt32?
    var bind: String?
    var advertiseMDNS: Bool?
    var relay: String?

    enum CodingKeys: String, CodingKey {
        case op, host, port, bind, relay
        case stateDir = "state_dir"
        case ttlSecs = "ttl_secs"
        case advertiseMDNS = "advertise_mdns"
    }
}

private struct HubScanRequest: Encodable, Sendable {
    let op = "hub_scan"
    let stateDir: String?
    let timeoutMs: UInt64

    enum CodingKeys: String, CodingKey {
        case op
        case stateDir = "state_dir"
        case timeoutMs = "timeout_ms"
    }
}

private struct HubConnectLanRequest: Encodable, Sendable {
    let op = "hub_connect_lan"
    let stateDir: String?
    let ip: String
    let offerPort: UInt16
    let deviceID: String?
    let hubHost: String?

    enum CodingKeys: String, CodingKey {
        case op, ip
        case stateDir = "state_dir"
        case offerPort = "offer_port"
        case deviceID = "device_id"
        case hubHost = "hub_host"
    }
}

private struct HubConnectAssistRequest: Encodable, Sendable {
    let op = "hub_connect_assist"
    let stateDir: String?
    let assistCode: String
    let passcode: String?
    let relay: String?

    enum CodingKeys: String, CodingKey {
        case op, passcode, relay
        case stateDir = "state_dir"
        case assistCode = "assist_code"
    }
}

private struct HubStopResult: Decodable { let stopped: Bool; let running: Bool }

private struct RecipesRequest: Encodable, Sendable {
    let op = "recipes"
    let project: String?
}

private struct HubNodesResult: Decodable { let nodes: [HubNodeWire] }
private struct RecipesResult: Decodable { let recipes: [RecipeWire] }

private struct ModelsOpPayload: Encodable, Sendable {
    let op = "models"
    let agent: String
}

private struct CleanupPayload: Encodable, Sendable {
    let op: String
    let library: String?
    let dryRun: Bool
    let keepLatestAttempt: Bool

    enum CodingKeys: String, CodingKey {
        case op, library
        case dryRun = "dry_run"
        case keepLatestAttempt = "keep_latest_attempt"
    }
}

private struct SetModelPolicyOpPayload: Encodable, Sendable {
    let op = "set_model_policy"
    let requireChoice: Bool

    enum CodingKeys: String, CodingKey {
        case op
        case requireChoice = "require_choice"
    }
}

private struct SelectModelOpPayload: Encodable, Sendable {
    let op = "select_model"
    let task: Int64
    let expectedAttempt: UInt32
    let model: String?
    let defaultModel: Bool
    let reasoningEffort: String?
    let defaultEffort: Bool?

    enum CodingKeys: String, CodingKey {
        case op
        case task
        case expectedAttempt = "expected_attempt"
        case model
        case defaultModel = "default_model"
        case reasoningEffort = "reasoning_effort"
        case defaultEffort = "default_effort"
    }
}

private struct ValidateOpPayload: Encodable, Sendable {
    let op = "validate"
    let pipeline: PipelineWire
}

private struct SubmitOpPayload: Encodable, Sendable {
    let op: String
    var pipeline: PipelineWire?
    var request: String
    let project: String?
    var dispatch: DispatchWire?
    var planner: String?
    var contextCapsule: ContextCapsuleWire?
    var disablePlaybook: Bool?

    enum CodingKeys: String, CodingKey {
        case op, pipeline, request, project, dispatch, planner, contextCapsule = "context_capsule", disablePlaybook = "disable_playbook"
    }
}

private struct PlaybookDistillRequest: Encodable, Sendable {
    let op = "playbook_distill"
    let project: String
    let library: String
    let write: Bool
}

private struct EnqueueOpPayload: Encodable, Sendable {
    let op = "enqueue"
    let agent: String
    let instruction: String
}

private struct ContinueTaskPayload: Encodable, Sendable {
    let op = "continue_task"
    let task: Int64
    let message: String
    let agent: String?
}

private struct EventsOpPayload: Encodable, Sendable {
    let op = "events"
    let after: Int64
    let limit: Int
}

private struct StartOpPayload: Encodable, Sendable {
    let op = "start"
    let project: String?
    let workDir: String
    let check: [String]
    let checkMode: CheckMode
    let snapshotCommand: [String]?
    let snapshotDir: String?
    let previewCommand: [String]?

    enum CodingKeys: String, CodingKey {
        case op
        case project
        case workDir = "work_dir"
        case check
        case checkMode = "check_mode"
        case snapshotCommand = "snapshot_command", snapshotDir = "snapshot_dir", previewCommand = "preview_command"
    }
}

private struct TaskOpPayload: Encodable, Sendable {
    let op: String
    let task: Int64
}

private struct QuestionsPayload: Encodable, Sendable {
    let op = "questions"
    let task: Int64?
}

private struct AnswerQuestionPayload: Encodable, Sendable {
    let op = "answer_question"
    let questionID: Int64
    let answers: [QuestionAnswerWire]
    let skipped: Bool

    enum CodingKeys: String, CodingKey {
        case op, answers, skipped
        case questionID = "question_id"
    }
}

private struct IntegrationRecoveryPayload: Encodable, Sendable {
    let op: String
    let task: Int64
    let expectedAttempt: UInt32
    var agent: String?
    var model: String?
    var reasoningEffort: String?

    enum CodingKeys: String, CodingKey {
        case op, task, agent, model
        case expectedAttempt = "expected_attempt"
        case reasoningEffort = "reasoning_effort"
    }
}

private struct GuidancePayload: Encodable, Sendable {
    let op = "guidance"
    let task: Int64
    let text: String
}

private struct ReclaimPayload: Encodable, Sendable {
    let op = "reclaim"
    let task: Int64
    let keepWorktree = true
    let expectedAttempt: UInt32

    enum CodingKeys: String, CodingKey {
        case op, task
        case expectedAttempt = "expected_attempt"
        case keepWorktree = "keep_worktree"
    }
}

private struct RetryOpPayload: Encodable, Sendable {
    let op = "retry"
    let task: Int64
    let abandonClaim: Bool
    let feedback: String?
    let expectedAttempt: UInt32?
    let model: String?
    let defaultModel: Bool

    enum CodingKeys: String, CodingKey {
        case op
        case task
        case abandonClaim = "abandon_claim"
        case feedback
        case expectedAttempt = "expected_attempt"
        case model
        case defaultModel = "default_model"
    }
}

private struct ReviseOpPayload: Encodable, Sendable {
    let op = "revise"
    let task: Int64
    let expectedAttempt: UInt32
    let feedback: String
    let model: String?
    let defaultModel: Bool

    enum CodingKeys: String, CodingKey {
        case op
        case task
        case expectedAttempt = "expected_attempt"
        case feedback
        case model
        case defaultModel = "default_model"
    }
}

public enum DeliveryMode: String, CaseIterable, Encodable, Sendable {
    case ffOnly = "ff-only"
    case branch, squash, apply, export
}

public struct ApprovalDelivery: Equatable, Sendable {
    public let mode: DeliveryMode
    public let targetBranch: String?
    public let targetDir: String?
    public let message: String?

    public init(mode: DeliveryMode = .ffOnly, targetBranch: String? = nil, message: String? = nil, targetDir: String? = nil) {
        func nonempty(_ value: String?) -> String? {
            guard let trimmed = value?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else { return nil }
            return trimmed
        }
        self.mode = mode
        self.targetBranch = mode == .branch || mode == .squash ? nonempty(targetBranch) : nil
        self.targetDir = mode == .export ? targetDir : nil
        self.message = mode == .squash ? nonempty(message) : nil
    }
}

struct ApproveOpPayload: Encodable, Sendable {
    let op = "approve"
    let project: String
    let task: Int64
    let expect: String
    let reviewRevision: Int64
    let mode: DeliveryMode?
    let targetDir: String?
    let targetBranch: String?
    let message: String?

    init(project: String, task: Int64, expect: String, reviewRevision: Int64, delivery: ApprovalDelivery) {
        self.project = project
        self.task = task
        self.expect = expect
        self.reviewRevision = reviewRevision
        // The default request is also accepted by helpers predating delivery modes.
        self.mode = delivery.mode == .ffOnly ? nil : delivery.mode
        self.targetDir = delivery.targetDir
        self.targetBranch = delivery.targetBranch
        self.message = delivery.message
    }

    enum CodingKeys: String, CodingKey {
        case op, project, task, expect, mode, message
        case reviewRevision = "review_revision"
        case targetDir = "target_dir"
        case targetBranch = "target_branch"
    }
}

private struct CoordProjectOpPayload: Encodable, Sendable {
    let op: String
    let project: String
}

private struct CoordCollisionsOpPayload: Encodable, Sendable {
    let op = "coord_collisions"
    let project: String
    let runUUID: String?

    enum CodingKeys: String, CodingKey {
        case op, project
        case runUUID = "run_uuid"
    }
}

private struct CoordQueueOpPayload: Encodable, Sendable {
    let op = "coord_queue"
    let project: String
    let targetRef: String?
    let includeTerminal: Bool

    enum CodingKeys: String, CodingKey {
        case op, project
        case targetRef = "target_ref"
        case includeTerminal = "include_terminal"
    }
}

private struct CoordEnqueueOpPayload: Encodable, Sendable {
    let op = "coord_enqueue"
    let project: String?
    let task: Int64
    let expect: String
    let reviewRevision: Int64
    let mode: DeliveryMode?
    let targetBranch: String?
    let message: String?
    let approvalPolicy: ApprovalPolicyWire?
    let noDaemon: Bool?

    enum CodingKeys: String, CodingKey {
        case op, project, task, expect, mode, message
        case reviewRevision = "review_revision"
        case targetBranch = "target_branch"
        case approvalPolicy = "approval_policy"
        case noDaemon = "no_daemon"
    }
}

private struct CoordReapproveOpPayload: Encodable, Sendable {
    let op = "coord_reapprove"
    let project: String
    let entry: Int64
    let attempt: UInt32
    let expect: String
    let noDaemon: Bool?

    enum CodingKeys: String, CodingKey {
        case op, project, entry, attempt, expect
        case noDaemon = "no_daemon"
    }
}

private struct CoordEntryOpPayload: Encodable, Sendable {
    let op: String
    let project: String
    let entry: Int64
}

private struct CoordResolveOpPayload: Encodable, Sendable {
    let op = "coord_resolve"
    let project: String
    let entry: Int64
    let agent: String?
    let model: String?
    let reasoningEffort: String?

    enum CodingKeys: String, CodingKey {
        case op, project, entry, agent, model
        case reasoningEffort = "reasoning_effort"
    }
}

private struct CoordReorderOpPayload: Encodable, Sendable {
    let op = "coord_reorder"
    let project: String
    let targetRef: String
    let order: [Int64]

    enum CodingKeys: String, CodingKey {
        case op, project, order
        case targetRef = "target_ref"
    }
}

private struct CoordExpandScopeOpPayload: Encodable, Sendable {
    let op = "coord_expand_scope"
    let task: Int64
    let paths: [String]
    let allowAll: Bool

    enum CodingKeys: String, CodingKey {
        case op, task, paths
        case allowAll = "allow_all"
    }
}

private struct TicketSubmitOpPayload: Encodable, Sendable {
    let op = "ticket_submit"
    let project: String
    let title: String?
    let request: String
    let expectedPaths: [String]
    let allowedPaths: [String]
    let priority: TicketPriorityWire
    let triageMode: TriageModeWire?
    let dryRun: Bool
    let noStart: Bool

    enum CodingKeys: String, CodingKey {
        case op, project, title, request, priority
        case expectedPaths = "expected_paths"
        case allowedPaths = "allowed_paths"
        case triageMode = "triage_mode"
        case dryRun = "dry_run"
        case noStart = "no_start"
    }
}

private struct TicketResolveOpPayload: Encodable, Sendable {
    let op = "ticket_resolve"
    let project: String
    let ticketID: Int64
    let action: TicketResolveActionWire
    let after: String?
    let into: Int64?
    let noStart: Bool

    enum CodingKeys: String, CodingKey {
        case op, project, action, after, into
        case ticketID = "ticket_id"
        case noStart = "no_start"
    }
}

private struct TicketCancelOpPayload: Encodable, Sendable {
    let op = "ticket_cancel"
    let project: String
    let ticketID: Int64

    enum CodingKeys: String, CodingKey {
        case op, project
        case ticketID = "ticket_id"
    }
}

private struct CoordPauseOpPayload: Encodable, Sendable {
    let op = "coord_pause"
    let project: String
    let entry: Int64
    let paused: Bool
}

private struct CoordMarkOverlapOpPayload: Encodable, Sendable {
    let op = "coord_mark_overlap"
    let project: String
    let collision: String
    let intentional: Bool
}

private struct CoordTickOpPayload: Encodable, Sendable {
    let op = "coord_tick"
    let project: String
    let noStart: Bool?

    enum CodingKeys: String, CodingKey {
        case op, project
        case noStart = "no_start"
    }
}

private struct CoordPreviewOpPayload: Encodable, Sendable {
    let op = "coord_preview"
    let project: String
    let runs: [String]?
    let targetRef: String?
    let verify: Bool
    let check: [String]
    let force: Bool

    enum CodingKeys: String, CodingKey {
        case op, project, runs, verify, check, force
        case targetRef = "target_ref"
    }
}

private struct CoordNegotiateOpPayload: Encodable, Sendable {
    let op = "coord_negotiate"
    let project: String
}

private struct CoordRequestsOpPayload: Encodable, Sendable {
    let op = "coord_requests"
    let project: String
    let runUUID: String?
    let activeOnly: Bool

    enum CodingKeys: String, CodingKey {
        case op, project
        case runUUID = "run_uuid"
        case activeOnly = "active_only"
    }
}

private struct CoordRefreshDepOpPayload: Encodable, Sendable {
    let op = "coord_refresh_dep"
    let project: String
    let childRunUUID: String
    let parentRunUUID: String
    let oid: String?

    enum CodingKeys: String, CodingKey {
        case op, project, oid
        case childRunUUID = "child_run_uuid"
        case parentRunUUID = "parent_run_uuid"
    }
}

private struct CoordLeasesOpPayload: Encodable, Sendable {
    let op = "coord_leases"
    let project: String
    let includeFree: Bool

    enum CodingKeys: String, CodingKey {
        case op, project
        case includeFree = "include_free"
    }
}

private struct CoordLeaseReleaseOpPayload: Encodable, Sendable {
    let op = "coord_lease_release"
    let project: String
    let resourceKey: String
    let runUUID: String?
    let fenceToken: Int64?
    let unlanded: Bool

    enum CodingKeys: String, CodingKey {
        case op, project, unlanded
        case resourceKey = "resource_key"
        case runUUID = "run_uuid"
        case fenceToken = "fence_token"
    }
}

private struct CoordSemanticReviewOpPayload: Encodable, Sendable {
    let op = "coord_semantic_review"
    let project: String
    let runs: [String]?
    let targetRef: String?
    let agent: String?

    enum CodingKeys: String, CodingKey {
        case op, project, runs, agent
        case targetRef = "target_ref"
    }
}

private struct TicketListOpPayload: Encodable, Sendable {
    let op = "ticket_list"
    let project: String
    let includeTerminal: Bool

    enum CodingKeys: String, CodingKey {
        case op, project
        case includeTerminal = "include_terminal"
    }
}

private struct ActivityOpPayload: Encodable, Sendable {
    let op = "activity"
    let task: Int64
    let attempt: UInt32
    let after: Int64
    let limit: Int
}

private struct CheckLogOpPayload: Encodable, Sendable {
    let op = "check_log"
    let task: Int64
    let attempt: UInt32
    let offset: UInt64
    let limit: Int
}

private struct WireRequestEnvelope<Payload: Encodable>: Encodable {
    let v: UInt32 = 1
    let id: UInt64
    let request: Payload
}

private struct WireReplyHeader: Decodable {
    let id: UInt64?
}

private struct WireReplyEnvelope<ResultValue: Decodable>: Decodable {
    struct WireErrorBody: Decodable {
        let code: String
        let message: String
    }

    let v: UInt32
    let id: UInt64?
    let result: ResultValue?
    let error: WireErrorBody?
}

// MARK: - QiaoIPCClient Actor

/// Thread-safe JSON-Lines v1 IPC client bound to one Qiao run database (`qiao --db <path> api`).
/// Closing or dropping this client never stops a detached background driver started via `start` or `resume`.
public actor QiaoIPCClient {
    public static let maxFrameBytes = 2 * 1024 * 1024

    public let executableURL: URL
    public let databaseURL: URL
    private let catalogConfiguration: ModelCatalogConfiguration
    private let workerProxyConfiguration: WorkerProxyConfiguration
    private let agentBinaryOverrides: AgentBinaryOverrides

    private var process: Process?
    private var stdinHandle: FileHandle?
    private var nextRequestID: UInt64 = 1
    private var pendingContinuations: [UInt64: CheckedContinuation<Data, any Error>] = [:]
    private var pendingOrder: [UInt64] = []
    private var unsupportedOperations: [BackendCapability: QiaoAPIError] = [:]
    private var stderrTail: String = ""
    var unsupportedCapabilities: Set<BackendCapability> { Set(unsupportedOperations.keys) }

    public init(
        executableURL: URL, databaseURL: URL,
        catalogConfiguration: ModelCatalogConfiguration = .load(),
        workerProxyConfiguration: WorkerProxyConfiguration = .launchOverride(),
        agentBinaryOverrides: AgentBinaryOverrides = .load()
    ) {
        self.executableURL = executableURL
        self.databaseURL = databaseURL
        self.catalogConfiguration = catalogConfiguration
        self.workerProxyConfiguration = workerProxyConfiguration
        self.agentBinaryOverrides = agentBinaryOverrides
    }

    public func close() {
        try? stdinHandle?.close()
        stdinHandle = nil
        if let process, process.isRunning {
            process.terminate()
        }
        process = nil
        failAllPending(with: QiaoAPIError(code: "connection_closed", message: "本地 API 连接已关闭"))
    }

    // MARK: - All 22 Backend Operations (Schema v4 / API v1)

    public func doctor() async throws -> [DiscoveredAgentWire] {
        try await call(SimpleOpPayload(op: "doctor"))
    }

    public func inventory() async throws -> InventoryWire {
        try await call(SimpleOpPayload(op: "inventory"))
    }

    public func agentEnvironment(library: URL? = nil, checkAuth: Bool = false) async throws -> AgentEnvironmentWire? {
        try await supportedCall(
            .agentEnvironment,
            AgentEnvironmentPayload(library: library?.path(percentEncoded: false), checkAuth: checkAuth)
        )
    }

    public func setupHost(
        _ host: String,
        library: URL? = nil,
        agent: String? = nil,
        write: Bool = false,
        dryRun: Bool = false
    ) async throws -> SetupHostResultWire? {
        try await supportedCall(
            .setupHost,
            SetupHostPayload(
                host: host,
                library: library?.path(percentEncoded: false),
                agent: agent,
                write: write,
                dryRun: dryRun
            )
        )
    }

    public func removeHostSetup(_ host: String, library: URL? = nil) async throws -> RemoveHostSetupResultWire? {
        try await supportedCall(
            .removeHostSetup,
            RemoveHostSetupPayload(host: host, library: library?.path(percentEncoded: false))
        )
    }

    /// A nil result identifies a helper predating the operation. An empty list is a successful reply.
    public func hubNodes(stateDir: URL? = nil) async throws -> [HubNodeWire]? {
        let result: HubNodesResult? = try await supportedCall(.hubNodes,
            HubRequest(op: "hub_nodes", stateDir: stateDir?.path))
        return result?.nodes
    }

    public func hubEnroll(host: String? = nil, port: UInt16? = nil, ttlSecs: UInt32? = nil,
                          stateDir: URL? = nil) async throws -> HubEnrollWire? {
        try await supportedCall(.hubEnroll, HubRequest(op: "hub_enroll", stateDir: stateDir?.path,
                                                       host: host, port: port, ttlSecs: ttlSecs))
    }

    public func hubStatus(stateDir: URL? = nil) async throws -> HubStatusWire? {
        try await supportedCall(.hubStatus, HubRequest(op: "hub_status", stateDir: stateDir?.path))
    }

    public func hubStart(
        bind: String = "0.0.0.0:7443",
        advertiseMDNS: Bool = false,
        relay: String? = nil,
        stateDir: URL? = nil
    ) async throws -> HubStatusWire? {
        let trimmedRelay = relay?.trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveRelay = trimmedRelay?.isEmpty == false ? trimmedRelay : nil
        do {
            return try await supportedCall(
                .hubStart,
                HubRequest(
                    op: "hub_start",
                    stateDir: stateDir?.path,
                    bind: bind,
                    advertiseMDNS: advertiseMDNS,
                    relay: effectiveRelay
                )
            )
        } catch let error as QiaoAPIError where effectiveRelay != nil && error.code == "invalid_request"
            && error.message.hasPrefix("unknown field `relay`") {
            throw QiaoAPIError(code: "unsupported_relay", message: "当前 qiao 后端不支持中继服务器参数，请更新后端后重试。")
        }
    }

    public func hubStop(stateDir: URL? = nil) async throws -> Bool {
        let res: HubStopResult? = try await supportedCall(.hubStop,
            HubRequest(op: "hub_stop", stateDir: stateDir?.path))
        return res?.stopped ?? false
    }

    public func hubScan(timeoutMs: UInt64 = 2000, stateDir: URL? = nil) async throws -> HubScanWire? {
        try await supportedCall(.hubScan, HubScanRequest(stateDir: stateDir?.path, timeoutMs: timeoutMs))
    }

    public func hubConnectLan(
        ip: String,
        offerPort: UInt16,
        deviceID: String? = nil,
        hubHost: String? = nil,
        stateDir: URL? = nil
    ) async throws -> HubConnectResultWire? {
        let trimmedDeviceID = deviceID?.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedHubHost = hubHost?.trimmingCharacters(in: .whitespacesAndNewlines)
        return try await supportedCall(
            .hubConnectLan,
            HubConnectLanRequest(
                stateDir: stateDir?.path,
                ip: ip,
                offerPort: offerPort,
                deviceID: trimmedDeviceID?.isEmpty == false ? trimmedDeviceID : nil,
                hubHost: trimmedHubHost?.isEmpty == false ? trimmedHubHost : nil
            )
        )
    }

    public func hubConnectAssist(
        assistCode: String,
        passcode: String? = nil,
        relay: String? = nil,
        stateDir: URL? = nil
    ) async throws -> HubConnectResultWire? {
        let trimmedPasscode = passcode?.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedRelay = relay?.trimmingCharacters(in: .whitespacesAndNewlines)
        return try await supportedCall(
            .hubConnectAssist,
            HubConnectAssistRequest(
                stateDir: stateDir?.path,
                assistCode: assistCode,
                passcode: trimmedPasscode?.isEmpty == false ? trimmedPasscode : nil,
                relay: trimmedRelay?.isEmpty == false ? trimmedRelay : nil
            )
        )
    }

    public func recipes(project: String? = nil) async throws -> [RecipeWire]? {
        let result: RecipesResult? = try await supportedCall(.recipes, RecipesRequest(project: project))
        return result?.recipes
    }

    public func cleanup(dryRun: Bool, library: URL? = nil, keepLatestAttempt: Bool = false) async throws -> CleanupReport {
        let result: CleanupReport = try await call(CleanupPayload(op: dryRun ? "gc" : "cleanup",
            library: library?.path(percentEncoded: false), dryRun: dryRun, keepLatestAttempt: keepLatestAttempt))
        guard result.dryRun == dryRun else {
            throw QiaoAPIError(code: "cleanup_mode", message: "清理回执与请求的预演模式不一致。")
        }
        return result
    }

    public func models(agent: String) async throws -> ModelCatalogWire {
        try await call(ModelsOpPayload(agent: agent))
    }

    public func modelPolicy() async throws -> ModelPolicyWire {
        try await call(SimpleOpPayload(op: "model_policy"))
    }

    @discardableResult
    public func setModelPolicy(requireChoice: Bool) async throws -> ModelPolicyWire {
        try await call(SetModelPolicyOpPayload(requireChoice: requireChoice))
    }

    @discardableResult
    public func selectModel(
        task: Int64,
        expectedAttempt: UInt32,
        choice: ModelSelectionChoice,
        effort: ModelSelectionChoice = .inherit
    ) async throws -> TaskWire {
        let (model, defaultModel) = Self.encodeChoice(choice)
        let (reasoningEffort, defaultEffort) = Self.encodeChoice(effort)
        return try await call(
            SelectModelOpPayload(
                task: task,
                expectedAttempt: expectedAttempt,
                model: model,
                defaultModel: defaultModel,
                reasoningEffort: reasoningEffort,
                defaultEffort: defaultEffort ? true : nil
            )
        )
    }

    public func sessions() async throws -> [MCPSessionWire] {
        try await call(SimpleOpPayload(op: "sessions"))
    }

    @discardableResult
    public func validate(pipeline: PipelineWire) async throws -> Bool {
        let res: ValidateResponseWire
        do { res = try await call(ValidateOpPayload(pipeline: pipeline)) }
        catch let error as QiaoAPIError where error.code == "invalid_request" && Self.isLegacyHandoffField(error.message) {
            var legacy = pipeline
            legacy.contextCapsule = nil
            legacy.disablePlaybook = nil
            res = try await call(ValidateOpPayload(pipeline: legacy))
        }
        return res.valid
    }

    public func submit(
        pipeline: PipelineWire,
        request: String,
        projectPath: String?, contextCapsule: ContextCapsuleWire? = nil, disablePlaybook: Bool = false
    ) async throws -> [String: Int64] {
        try await submit(SubmitOpPayload(op: "submit", pipeline: pipeline, request: request, project: projectPath,
                                         contextCapsule: contextCapsule, disablePlaybook: disablePlaybook ? true : nil))
    }

    public func submitAuto(
        request: String,
        projectPath: String?, dispatch: DispatchWire? = nil,
        planner: String? = nil,
        contextCapsule: ContextCapsuleWire? = nil, disablePlaybook: Bool = false
    ) async throws -> [String: Int64] {
        do {
            return try await submit(SubmitOpPayload(op: "submit_auto", request: request, project: projectPath, dispatch: dispatch,
                                                    planner: planner,
                                                    contextCapsule: contextCapsule, disablePlaybook: disablePlaybook ? true : nil))
        } catch let error as QiaoAPIError where dispatch != nil && error.code == "invalid_request"
            && (error.isUnsupportedOperation || error.message.hasPrefix("unknown field `dispatch`")) {
            throw QiaoAPIError(code: "unsupported_dispatch", message: "请更新 Qiao 后端，以使用所选的助手和子任务上限。")
        }
    }

    // Rust rejects unknown fields before dispatch. Only this rejection is safe to retry.
    private func submit(_ payload: SubmitOpPayload) async throws -> [String: Int64] {
        do { return try await call(payload) }
        catch let error as QiaoAPIError where error.code == "invalid_request" && Self.isLegacyHandoffField(error.message) {
            var legacy = payload
            if let capsule = payload.contextCapsule ?? payload.pipeline?.contextCapsule {
                legacy.request += "\n\n" + capsule.legacyPrompt
            }
            legacy.contextCapsule = nil
            legacy.disablePlaybook = nil
            legacy.pipeline?.contextCapsule = nil
            legacy.pipeline?.disablePlaybook = nil
            return try await call(legacy)
        }
    }

    private static func isLegacyHandoffField(_ message: String) -> Bool {
        message.hasPrefix("unknown field `context_capsule`") || message.hasPrefix("unknown field `disable_playbook`")
    }

    public func supports(_ capability: BackendCapability) -> Bool { unsupportedOperations[capability] == nil }

    /// Some reads (for example, context_capsule) legitimately return null on a capable backend.
    private func supportedCall<P: Encodable & Sendable, R: Decodable & Sendable>(
        _ capability: BackendCapability, _ payload: P, allowsNull: Bool = false
    ) async throws -> R? {
        guard supports(capability) else { return nil }
        do {
            if allowsNull { return try await callOptional(payload, capability: capability) }
            let result: R = try await call(payload, capability: capability)
            return result
        } catch let error as QiaoAPIError where unsupportedOperations[capability] == error {
            return nil
        }
    }

    public func contextCapsule() async throws -> ContextCapsuleWire? {
        try await supportedCall(.contextCapsule, SimpleOpPayload(op: "context_capsule"), allowsNull: true)
    }

    public func playbookRead(project: String) async throws -> PlaybookReadWire? {
        try await supportedCall(.playbookRead, ["op": "playbook_read", "project": project], allowsNull: true)
    }

    public func playbookDistill(project: String, library: String, write: Bool = false) async throws -> PlaybookDistillWire? {
        try await supportedCall(.playbookDistill, PlaybookDistillRequest(project: project, library: library, write: write), allowsNull: true)
    }

    public func timeline() async throws -> TimelineWire? {
        try await supportedCall(.timeline, SimpleOpPayload(op: "timeline"), allowsNull: true)
    }

    public func analytics(project: String, library: String) async throws -> ROIAnalyticsWire? {
        try await supportedCall(.analytics, ["op": "analytics", "project": project, "library": library], allowsNull: true)
    }

    public func exportBundle(out: URL) async throws -> QiaoRunExportWire? {
        try await supportedCall(.exportBundle, ["op": "export_bundle", "out": out.path], allowsNull: true)
    }

    public func inspectBundle(file: URL) async throws -> QiaoRunBundleWire? {
        try await supportedCall(.inspectBundle, ["op": "inspect_bundle", "file": file.path], allowsNull: true)
    }

    public func enqueue(agent: String, instruction: String) async throws -> TaskWire {
        try await call(EnqueueOpPayload(agent: agent, instruction: instruction))
    }

    public func continueTask(taskID: Int64, message: String, agent: String? = nil) async throws -> TaskWire {
        try await call(ContinueTaskPayload(task: taskID, message: message, agent: agent))
    }

    public func snapshot() async throws -> SnapshotWire {
        try await call(SimpleOpPayload(op: "snapshot"))
    }

    public func questions(taskID: Int64? = nil) async throws -> [TaskQuestionCardWire] {
        try await call(QuestionsPayload(task: taskID))
    }

    public func answerQuestion(questionID: Int64, answers: [QuestionAnswerWire], skipped: Bool = false) async throws -> TaskQuestionCardWire {
        try await call(AnswerQuestionPayload(questionID: questionID, answers: answers, skipped: skipped))
    }

    public func pipelineTemplate() async throws -> PipelineWire? {
        try await callOptional(SimpleOpPayload(op: "pipeline_template"))
    }

    public func readiness() async throws -> ReadinessWire {
        try await call(SimpleOpPayload(op: "readiness"))
    }

    public func dispatchPlan(task: Int64) async throws -> DispatchPlanRecord? {
        try await callOptional(TaskOpPayload(op: "dispatch_plan", task: task))
    }

    public func events(after cursor: Int64, limit: Int = 200) async throws -> EventsPageWire {
        let clamped = max(1, min(1000, limit))
        return try await call(EventsOpPayload(after: max(0, cursor), limit: clamped))
    }

    public func driver() async throws -> DriverStatusWire {
        try await call(SimpleOpPayload(op: "driver"))
    }

    public func start(projectPath: String?, workDirPath: String, check: [String], checkMode: CheckMode? = nil,
                      previewOptions: PreviewGateOptions = .init()) async throws -> DriverStatusWire {
        let mode = checkMode ?? .legacy(check: check)
        return try await call(StartOpPayload(project: projectPath, workDir: workDirPath, check: mode == .aiReviewOnly ? [] : check, checkMode: mode,
                                      snapshotCommand: previewOptions.snapshotCommand, snapshotDir: previewOptions.snapshotDir,
                                      previewCommand: previewOptions.previewCommand))
    }

    public func runConfig() async throws -> RunConfigWire? {
        try await callOptional(SimpleOpPayload(op: "run_config"))
    }

    public func resume() async throws -> DriverStatusWire {
        try await call(SimpleOpPayload(op: "resume"))
    }

    public func cancel() async throws -> Bool {
        let res: CancelResponseWire = try await call(SimpleOpPayload(op: "cancel"))
        return res.changed
    }

    public func attempts(task: Int64) async throws -> [AttemptWire] {
        try await call(TaskOpPayload(op: "attempts", task: task))
    }

    public func status(task: Int64) async throws -> TaskWire {
        try await call(TaskOpPayload(op: "status", task: task))
    }

    public func conflictInfo(task: Int64) async throws -> ConflictInfoWire? {
        try await callOptional(TaskOpPayload(op: "conflict_info", task: task), capability: .conflictInfo)
    }

    public func contractLocks() async throws -> ContractLocksWire {
        try await call(SimpleOpPayload(op: "contract_locks"), capability: .contractLocks)
    }

    func failedConflictReview(task: Int64) async throws -> FailedConflictReviewWire {
        try await call(TaskOpPayload(op: "review", task: task))
    }

    public func resolveConflict(task: Int64, expectedAttempt: UInt32, agent: String,
                                model: String? = nil, reasoningEffort: String? = nil) async throws -> TaskWire {
        try await call(IntegrationRecoveryPayload(op: "resolve_conflict", task: task, expectedAttempt: expectedAttempt,
                                                  agent: agent, model: model, reasoningEffort: reasoningEffort),
                       capability: .resolveConflict)
    }

    public func continueIntegration(task: Int64, expectedAttempt: UInt32) async throws -> TaskWire {
        try await call(IntegrationRecoveryPayload(op: "continue_integration", task: task, expectedAttempt: expectedAttempt))
    }

    public func cancelTask(task: Int64) async throws -> TaskWire {
        try await call(TaskOpPayload(op: "cancel_task", task: task))
    }

    public func guidance(task: Int64, text: String) async throws -> GuidanceReceiptWire {
        try await call(GuidancePayload(task: task, text: text))
    }

    public func collisions() async throws -> CollisionReportWire? {
        try await supportedCall(.collisions, SimpleOpPayload(op: "collisions"))
    }

    public func guidance(task: Int64) async throws -> [GuidanceEntryWire]? {
        try await supportedCall(.guidance, TaskOpPayload(op: "guidance", task: task))
    }

    public func steer(task: Int64, message: String, expectedAttempt: UInt32? = nil,
                      mode: SteeringMode = .nextTurn, invalidateInFlight: Bool = false) async throws -> GuidanceReceiptWire? {
        try await supportedCall(.steer, SteerPayload(task: task, expectedAttempt: expectedAttempt, message: message,
                                                      mode: mode, invalidateInFlight: invalidateInFlight))
    }

    public func takeover(task: Int64, to: String, expectedAttempt: UInt32, model: String? = nil,
                         effort: String? = nil, reason: String? = nil, preserveWorktree: Bool = false,
                         forceStop: Bool = false) async throws -> TakeoverReceiptWire? {
        try await supportedCall(.takeover, TakeoverPayload(task: task, expectedAttempt: expectedAttempt, to: to,
                                                             model: model, effort: effort, reason: reason,
                                                             preserveWorktree: preserveWorktree, forceStop: forceStop))
    }

    public func humanPatch(task: Int64, expectedAttempt: UInt32, summary: String? = nil) async throws -> HumanPatchReceiptWire? {
        try await supportedCall(.humanPatch, HumanPatchPayload(task: task, expectedAttempt: expectedAttempt, summary: summary))
    }

    public func reclaim(task: Int64, expectedAttempt: UInt32) async throws -> ReclaimedWorktreeWire {
        try await call(ReclaimPayload(task: task, expectedAttempt: expectedAttempt))
    }

    public func retry(
        task: Int64,
        abandonClaim: Bool = false,
        expectedAttempt: UInt32? = nil,
        choice: ModelSelectionChoice = .inherit,
        feedback: String? = nil
    ) async throws -> TaskWire {
        let (model, defaultModel) = Self.encodeChoice(choice)
        return try await call(
            RetryOpPayload(
                task: task,
                abandonClaim: abandonClaim,
                feedback: feedback,
                expectedAttempt: expectedAttempt,
                model: model,
                defaultModel: defaultModel
            )
        )
    }

    public func review(task: Int64) async throws -> ReviewWire {
        try await call(TaskOpPayload(op: "review", task: task))
    }

    public func reviewVerdicts() async throws -> [ReviewVerdictWire] {
        try await supportedCall(.reviewVerdicts, SimpleOpPayload(op: "review_verdicts")) ?? []
    }

    public func healStatus() async throws -> HealStatusWire? {
        try await supportedCall(.healStatus, SimpleOpPayload(op: "heal_status"))
    }

    public func diffAttribution(task: Int64) async throws -> DiffAttributionWire? {
        try await supportedCall(.diffAttribution, TaskOpPayload(op: "diff_attribution", task: task))
    }

    public func reviseComments(integrationTask: Int64, comments: [InlineDiffCommentWire],
                               model: String? = nil, reasoningEffort: String? = nil) async throws -> ReviseCommentsWire? {
        try await supportedCall(.reviseComments, ReviseCommentsRequest(integrationTask: integrationTask, comments: comments,
                                                                       model: model, reasoningEffort: reasoningEffort))
    }

    public func previewArtifacts(task: Int64, attempt: UInt32? = nil) async throws -> PreviewArtifactsWire? {
        try await supportedCall(.previewArtifacts, PreviewArtifactsRequest(task: task, attempt: attempt))
    }

    /// The diagnostics connection has no database. Recognized reads may fail on the missing task.
    /// Only an unknown operation changes the capability set, and these probes cannot modify a run.
    func unavailableReviewReads() async -> Set<BackendCapability> {
        _ = try? await diffAttribution(task: 0)
        _ = try? await previewArtifacts(task: 0)
        _ = try? await deliveryStatus(project: ".", task: 0)
        _ = try? await prDraft(project: ".", task: 0)
        return unsupportedCapabilities
    }

    public func deliveryStatus(project: String, task: Int64) async throws -> DeliveryStatusWire? {
        try await supportedCall(.deliveryStatus, ReviewDeliveryRequest(op: "delivery_status", project: project, task: task))
    }

    public func rebaseVerify(project: String, task: Int64, expect: String, reviewRevision: Int64,
                             onto: String? = nil) async throws -> RebaseVerifyWire? {
        try await supportedCall(.rebaseVerify, ReviewDeliveryRequest(op: "rebase_verify", project: project, task: task,
                                expect: expect, reviewRevision: reviewRevision, onto: onto))
    }

    public func prDraft(project: String, task: Int64, title: String? = nil) async throws -> PRDraftWire? {
        try await supportedCall(.prDraft, ReviewDeliveryRequest(op: "pr_draft", project: project, task: task, title: title))
    }

    public func createPR(project: String, task: Int64, expect: String, reviewRevision: Int64, targetBranch: String,
                         baseBranch: String? = nil, push: Bool = false, dryRun: Bool = true) async throws -> CreatePRWire? {
        try await supportedCall(.createPR, ReviewDeliveryRequest(op: "create_pr", project: project, task: task,
                                expect: expect, reviewRevision: reviewRevision, targetBranch: targetBranch,
                                baseBranch: baseBranch, push: push, dryRun: dryRun))
    }

    public func revise(
        task: Int64,
        expectedAttempt: UInt32,
        feedback: String,
        choice: ModelSelectionChoice = .inherit
    ) async throws -> TaskWire {
        let (model, defaultModel) = Self.encodeChoice(choice)
        return try await call(
            ReviseOpPayload(
                task: task,
                expectedAttempt: expectedAttempt,
                feedback: feedback,
                model: model,
                defaultModel: defaultModel
            )
        )
    }

    @discardableResult
    public func approve(projectPath: String, task: Int64, expectCommit: String, reviewRevision: Int64,
                        delivery: ApprovalDelivery = .init()) async throws -> String {
        let res: ApproveResponseWire = try await call(
            ApproveOpPayload(project: projectPath, task: task, expect: expectCommit, reviewRevision: reviewRevision, delivery: delivery)
        )
        return res.approved
    }

    // MARK: - Project Coordination (RFC v1.2)

    public func coordBrief(project: String) async throws -> CoordBriefResponseWire? {
        try await supportedCall(.coordBrief, CoordProjectOpPayload(op: "coord_brief", project: project))
    }

    public func coordStatus(project: String) async throws -> CoordStatusResponseWire? {
        try await supportedCall(.coordStatus, CoordProjectOpPayload(op: "coord_status", project: project))
    }

    public func coordCollisions(project: String, runUUID: String? = nil) async throws -> CoordCollisionsResponseWire? {
        try await supportedCall(.coordCollisions, CoordCollisionsOpPayload(project: project, runUUID: runUUID))
    }

    public func coordQueue(project: String, targetRef: String? = nil, includeTerminal: Bool = true) async throws -> CoordQueueResponseWire? {
        try await supportedCall(.coordQueue, CoordQueueOpPayload(project: project, targetRef: targetRef, includeTerminal: includeTerminal))
    }

    public func coordEnqueue(
        project: String?,
        task: Int64,
        expectCommit: String,
        reviewRevision: Int64,
        delivery: ApprovalDelivery = .init(),
        approvalPolicy: ApprovalPolicyWire? = nil,
        noDaemon: Bool = false
    ) async throws -> CoordDeliveryEntryWire? {
        try await supportedCall(
            .coordQueue,
            CoordEnqueueOpPayload(
                project: project,
                task: task,
                expect: expectCommit,
                reviewRevision: reviewRevision,
                mode: delivery.mode,
                targetBranch: delivery.targetBranch,
                message: delivery.message,
                approvalPolicy: approvalPolicy,
                noDaemon: noDaemon ? true : nil
            )
        )
    }

    public func coordReapprove(
        project: String,
        entry: Int64,
        attempt: UInt32,
        expectCommit: String,
        noDaemon: Bool = false
    ) async throws -> CoordDeliveryEntryWire? {
        try await supportedCall(
            .coordQueue,
            CoordReapproveOpPayload(
                project: project,
                entry: entry,
                attempt: attempt,
                expect: expectCommit,
                noDaemon: noDaemon ? true : nil
            )
        )
    }

    public func coordResolve(
        project: String,
        entry: Int64,
        agent: String? = nil,
        model: String? = nil,
        reasoningEffort: String? = nil
    ) async throws -> CoordDeliveryEntryWire? {
        try await supportedCall(
            .coordQueue,
            CoordResolveOpPayload(
                project: project,
                entry: entry,
                agent: agent,
                model: model,
                reasoningEffort: reasoningEffort
            )
        )
    }

    public func coordReorder(
        project: String,
        targetRef: String,
        order: [Int64]
    ) async throws -> CoordQueueResponseWire? {
        try await supportedCall(
            .coordQueue,
            CoordReorderOpPayload(project: project, targetRef: targetRef, order: order)
        )
    }

    public func coordExpandScope(
        task: Int64,
        paths: [String] = [],
        allowAll: Bool = false
    ) async throws -> CoordExpandScopeResponseWire? {
        try await supportedCall(
            .coordScope,
            CoordExpandScopeOpPayload(task: task, paths: paths, allowAll: allowAll)
        )
    }

    public func coordPause(project: String, entry: Int64, paused: Bool) async throws -> CoordDeliveryEntryWire? {
        try await supportedCall(.coordQueue, CoordPauseOpPayload(project: project, entry: entry, paused: paused))
    }

    public func coordCancelDelivery(project: String, entry: Int64) async throws -> CoordDeliveryEntryWire? {
        try await supportedCall(.coordQueue, CoordEntryOpPayload(op: "coord_cancel_delivery", project: project, entry: entry))
    }

    public func coordMarkOverlap(project: String, collision: String, intentional: Bool) async throws -> CoordCollisionRecordWire? {
        try await supportedCall(
            .coordCollisions,
            CoordMarkOverlapOpPayload(project: project, collision: collision, intentional: intentional)
        )
    }

    public func coordTick(project: String, noStart: Bool = false) async throws -> CoordTickResponseWire? {
        try await supportedCall(.coordQueue, CoordTickOpPayload(project: project, noStart: noStart ? true : nil))
    }

    public func coordPreview(
        project: String,
        runs: [String]? = nil,
        targetRef: String? = nil,
        verify: Bool = false,
        check: [String] = [],
        force: Bool = false
    ) async throws -> CoordPreviewResponseWire? {
        try await supportedCall(
            .coordCollisions,
            CoordPreviewOpPayload(
                project: project,
                runs: runs,
                targetRef: targetRef,
                verify: verify,
                check: check,
                force: force
            )
        )
    }

    public func coordNegotiate(project: String) async throws -> [CoordRequestRecordWire]? {
        try await supportedCall(.coordCollisions, CoordNegotiateOpPayload(project: project))
    }

    public func coordRequests(
        project: String,
        runUUID: String? = nil,
        activeOnly: Bool = false
    ) async throws -> [CoordRequestRecordWire]? {
        try await supportedCall(
            .coordCollisions,
            CoordRequestsOpPayload(project: project, runUUID: runUUID, activeOnly: activeOnly)
        )
    }

    public func coordRefreshDep(
        project: String,
        childRunUUID: String,
        parentRunUUID: String,
        oid: String? = nil
    ) async throws -> CoordRunDepWire? {
        try await supportedCall(
            .coordStatus,
            CoordRefreshDepOpPayload(
                project: project,
                childRunUUID: childRunUUID,
                parentRunUUID: parentRunUUID,
                oid: oid
            )
        )
    }

    public func coordLeases(
        project: String,
        includeFree: Bool = false
    ) async throws -> [CoordLeaseRecordWire]? {
        try await supportedCall(
            .coordStatus,
            CoordLeasesOpPayload(project: project, includeFree: includeFree)
        )
    }

    public func coordLeaseRelease(
        project: String,
        resourceKey: String,
        runUUID: String? = nil,
        fenceToken: Int64? = nil,
        unlanded: Bool = false
    ) async throws -> CoordLeaseRecordWire? {
        try await supportedCall(
            .coordStatus,
            CoordLeaseReleaseOpPayload(
                project: project,
                resourceKey: resourceKey,
                runUUID: runUUID,
                fenceToken: fenceToken,
                unlanded: unlanded
            )
        )
    }

    public func coordSemanticReview(
        project: String,
        runs: [String]? = nil,
        targetRef: String? = nil,
        agent: String? = nil
    ) async throws -> CoordSemanticReviewResponseWire? {
        try await supportedCall(
            .coordCollisions,
            CoordSemanticReviewOpPayload(
                project: project,
                runs: runs,
                targetRef: targetRef,
                agent: agent
            )
        )
    }

    public func ticketList(project: String, includeTerminal: Bool = false) async throws -> [CoordTicketRecordWire]? {
        let result: TicketListResponseWire? = try await supportedCall(
            .coordTickets,
            TicketListOpPayload(project: project, includeTerminal: includeTerminal)
        )
        return result?.tickets
    }

    public func ticketSubmit(
        project: String,
        title: String? = nil,
        request: String,
        expectedPaths: [String] = [],
        allowedPaths: [String] = [],
        priority: TicketPriorityWire = .normal,
        triageMode: TriageModeWire? = nil,
        dryRun: Bool = false,
        noStart: Bool = false
    ) async throws -> TicketSubmitResponseWire? {
        try await supportedCall(
            .coordTickets,
            TicketSubmitOpPayload(
                project: project,
                title: title,
                request: request,
                expectedPaths: expectedPaths,
                allowedPaths: allowedPaths,
                priority: priority,
                triageMode: triageMode,
                dryRun: dryRun,
                noStart: noStart
            )
        )
    }

    public func ticketResolve(
        project: String,
        ticketID: Int64,
        action: TicketResolveActionWire,
        after: String? = nil,
        into: Int64? = nil,
        noStart: Bool = false
    ) async throws -> CoordTicketRecordWire? {
        try await supportedCall(
            .coordTickets,
            TicketResolveOpPayload(
                project: project,
                ticketID: ticketID,
                action: action,
                after: after,
                into: into,
                noStart: noStart
            )
        )
    }

    public func ticketCancel(project: String, ticketID: Int64) async throws -> CoordTicketRecordWire? {
        try await supportedCall(
            .coordTickets,
            TicketCancelOpPayload(project: project, ticketID: ticketID)
        )
    }

    public func activity(
        task: Int64,
        attempt: UInt32,
        after: Int64 = 0,
        limit: Int = 200
    ) async throws -> ActivityPageWire {
        let clampedLimit = min(1000, max(1, limit))
        return try await call(
            ActivityOpPayload(task: task, attempt: attempt, after: max(0, after), limit: clampedLimit)
        )
    }

    public func usage() async throws -> RunUsageWire {
        try await call(SimpleOpPayload(op: "usage"))
    }

    public func checkLog(
        task: Int64,
        attempt: UInt32,
        offset: UInt64 = 0,
        limit: Int = 16 * 1024
    ) async throws -> CheckLogPageWire {
        let clampedLimit = min(65_536, max(1, limit))
        return try await call(
            CheckLogOpPayload(task: task, attempt: attempt, offset: offset, limit: clampedLimit)
        )
    }

    private static func encodeChoice(_ choice: ModelSelectionChoice) -> (String?, Bool) {
        switch choice {
        case .inherit:
            return (nil, false)
        case .nativeDefault:
            return (nil, true)
        case .specific(let id):
            return (id, false)
        }
    }

    // MARK: - Connection & Framing Mechanics

    private func call<Payload: Encodable & Sendable, ResultValue: Decodable & Sendable>(
        _ payload: Payload, capability: BackendCapability? = nil
    ) async throws -> ResultValue {
        guard let value: ResultValue = try await callOptional(payload, capability: capability) else {
            throw QiaoAPIError(code: "empty_result", message: "后端回复未包含有效数据")
        }
        return value
    }

    private func callOptional<Payload: Encodable & Sendable, ResultValue: Decodable & Sendable>(
        _ payload: Payload, capability: BackendCapability? = nil
    ) async throws -> ResultValue? {
        if let capability, let error = unsupportedOperations[capability] { throw error }
        try ensureRunningProcess()

        let requestID = nextRequestID
        nextRequestID += 1

        let envelope = WireRequestEnvelope(id: requestID, request: payload)
        var frameData = try JSONEncoder().encode(envelope)
        frameData.append(0x0A)

        guard frameData.count <= Self.maxFrameBytes else {
            throw QiaoAPIError(code: "frame_too_large", message: "请求内容超出 2 MiB 协议限制")
        }

        let responseLineData: Data = try await withCheckedThrowingContinuation { continuation in
            pendingContinuations[requestID] = continuation
            pendingOrder.append(requestID)
            do {
                guard let stdinHandle else {
                    throw QiaoAPIError(code: "broken_pipe", message: "API 标准输入管道不可用")
                }
                try stdinHandle.write(contentsOf: frameData)
            } catch {
                pendingContinuations.removeValue(forKey: requestID)
                pendingOrder.removeAll { $0 == requestID }
                continuation.resume(throwing: error)
            }
        }

        let decoded = try JSONDecoder().decode(WireReplyEnvelope<ResultValue>.self, from: responseLineData)
        if let err = decoded.error {
            let error = QiaoAPIError(code: err.code, message: err.message)
            if let capability { recordUnsupported(error, for: capability) }
            throw error
        }
        return decoded.result
    }

    private func recordUnsupported(_ error: QiaoAPIError, for capability: BackendCapability) {
        let writeOnlyGuidance = capability == .guidance && error.code == "invalid_request"
            && error.message.contains("missing field `text`")
        guard writeOnlyGuidance || error.isUnsupportedOperation else { return }
        unsupportedOperations[capability] = error
        guard capability == .guidance else { return }

        if writeOnlyGuidance {
            // The original guidance operation accepts text, but predates these steering actions.
            for action in [BackendCapability.steer, .takeover, .humanPatch] { unsupportedOperations[action] = error }
        } else {
            unsupportedOperations[.persistentGuidance] = error
            if let list = error.message.range(of: "expected one of ") {
                let advertised = error.message[list.upperBound...]
                let actions: [BackendCapability] = [.collisions, .steer, .takeover, .humanPatch]
                for action in actions where !advertised.contains("`\(action.rawValue)`") { unsupportedOperations[action] = error }
            }
        }
    }

    private func ensureRunningProcess() throws {
        if let process, process.isRunning, stdinHandle != nil {
            return
        }

        if let process {
            guard pendingContinuations.isEmpty else {
                // Its last successful response may still be buffered ahead of EOF.
                throw QiaoAPIError(code: "reconnecting", message: "正在处理上一条连接的最后响应，请再试一次。")
            }
            handleStdoutEOF(from: process)
        }
        let proc = Process()
        proc.executableURL = executableURL
        let baseWithOverrides = agentBinaryOverrides.environment(inheriting: ProcessInfo.processInfo.environment)
        let environment = catalogConfiguration.environment(inheriting: baseWithOverrides)
        proc.environment = try workerProxyConfiguration.environment(inheriting: environment)
        proc.arguments = ["--db", databaseURL.path(percentEncoded: false), "api"]

        let inPipe = Pipe()
        let outPipe = Pipe()
        let errPipe = Pipe()
        proc.standardInput = inPipe
        proc.standardOutput = outPipe
        proc.standardError = errPipe

        stderrTail = ""
        try proc.run()

        self.process = proc
        self.stdinHandle = inPipe.fileHandleForWriting

        let stdoutReadHandle = outPipe.fileHandleForReading
        let stderrReadHandle = errPipe.fileHandleForReading

        DispatchQueue.global(qos: .utility).async { [weak self] in
            while true {
                let chunk = stderrReadHandle.availableData
                if chunk.isEmpty { break }
                if let text = String(data: chunk, encoding: .utf8) {
                    Task { await self?.appendStderr(text, from: proc) }
                }
            }
        }

        let (lines, writer) = AsyncStream.makeStream(of: Data.self)
        DispatchQueue.global(qos: .userInitiated).async {
            var buffer = Data()
            while true {
                let chunk = stdoutReadHandle.availableData
                if chunk.isEmpty { break }
                // An inspected archive can be 64 MiB. Search each incoming byte only once.
                var remainder = chunk[...]
                while let newline = remainder.firstIndex(of: 0x0A) {
                    buffer.append(contentsOf: remainder[..<newline])
                    if !buffer.isEmpty { writer.yield(buffer) }
                    buffer = Data()
                    remainder = remainder[remainder.index(after: newline)...]
                }
                buffer.append(contentsOf: remainder)
            }
            writer.finish()
        }
        Task { [weak self] in
            for await line in lines {
                await self?.deliverInboundLine(line, from: proc)
            }
            await self?.handleStdoutEOF(from: proc)
        }
    }

    private func appendStderr(_ chunk: String, from source: Process) {
        guard process === source else { return }
        stderrTail.append(chunk)
        if stderrTail.count > 4096 {
            stderrTail = String(stderrTail.suffix(4096))
        }
    }

    private func deliverInboundLine(_ lineData: Data, from source: Process) {
        guard process === source else { return }
        let matchedID: UInt64?
        if let header = try? JSONDecoder().decode(WireReplyHeader.self, from: lineData),
           let id = header.id {
            matchedID = id
        } else {
            matchedID = pendingOrder.first
        }

        guard let targetID = matchedID,
              let continuation = pendingContinuations.removeValue(forKey: targetID) else {
            return
        }
        pendingOrder.removeAll { $0 == targetID }
        continuation.resume(returning: lineData)
    }

    private func handleStdoutEOF(from source: Process) {
        guard process === source else { return }
        process = nil
        stdinHandle = nil
        let detail = stderrTail.trimmingCharacters(in: .whitespacesAndNewlines)
        let msg = detail.isEmpty ? "Qiao 本地 API 进程已退出" : "Qiao 本地 API 异常退出：\(detail)"
        failAllPending(with: QiaoAPIError(code: "process_exited", message: msg))
    }

    private func failAllPending(with error: any Error) {
        let continuations = pendingContinuations.values
        pendingContinuations.removeAll()
        pendingOrder.removeAll()
        for continuation in continuations {
            continuation.resume(throwing: error)
        }
    }
}
