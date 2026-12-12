import Foundation

// MARK: - Protocol Envelope & Error

public struct QiaoAPIError: Error, LocalizedError, Sendable, Equatable {
    public let code: String
    public let message: String

    public init(code: String, message: String) {
        self.code = code
        self.message = message
    }

    public var errorDescription: String? {
        message
    }

    var isUnsupportedOperation: Bool {
        code == "invalid_request" && (message.localizedStandardContains("unknown variant")
            || message.localizedStandardContains("unrecognized"))
    }
}

// MARK: - Pipeline Definition Wire Models (deny_unknown_fields compliant)

private struct PipelineField: CodingKey {
    let stringValue: String
    var intValue: Int? { nil }
    init?(intValue: Int) { return nil }
    init?(stringValue: String) { self.stringValue = stringValue }
}

extension Decoder {
    func pipelineFields<Key: CodingKey>(_ keys: Key.Type, aliases: Set<String> = []) throws -> KeyedDecodingContainer<Key> {
        let fields = try container(keyedBy: PipelineField.self)
        if let unknown = fields.allKeys.first(where: { Key(stringValue: $0.stringValue) == nil && !aliases.contains($0.stringValue) }) {
            throw DecodingError.dataCorruptedError(forKey: unknown, in: fields,
                debugDescription: "管线包含未知字段 \(unknown.stringValue)")
        }
        return try container(keyedBy: keys)
    }
}

public struct DispatchWire: Codable, Sendable, Equatable, Hashable {
    public static let autoDefaults = DispatchWire(agents: TaskWire.nativeAgents, maxTasks: 3)

    public var agents: [String]
    public var maxTasks: Int
    public var workerAllowTakeover: Bool?

    public init(agents: [String], maxTasks: Int) {
        self.agents = agents
        self.maxTasks = maxTasks
    }

    enum CodingKeys: String, CodingKey {
        case agents
        case maxTasks = "max_tasks"
        case workerAllowTakeover = "worker_allow_takeover"
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.pipelineFields(CodingKeys.self)
        agents = try c.decode([String].self, forKey: .agents)
        maxTasks = try c.decode(Int.self, forKey: .maxTasks)
        workerAllowTakeover = c.contains(.workerAllowTakeover) ? try c.decode(Bool.self, forKey: .workerAllowTakeover) : nil
    }
}

public struct PipelineNodeWire: Codable, Sendable, Equatable, Hashable {
    public var requireBrowser: Bool?
    public var requireComputerUse: Bool?
    public var id: String
    public var agent: String
    public var instruction: String
    public var needs: [String]
    public var dispatch: DispatchWire?
    public var role: String?
    public var model: String?
    public var reasoningEffort: String?
    public var allowTakeover: Bool?
    public var onConflict: OnConflictWire?
    public var contractLockPaths: [String]?
    public var lockCreatedPaths: Bool?
    public var verifyRedCheck: [String]?
    public var runsOn: PlacementWire?
    public var redispatchPolicy: RedispatchPolicyWire?
    private var checks: [PipelineSetting]?
    private var retryPolicy: PipelineSetting?
    private var idleTimeoutSecs: UInt64?
    private var maxWallTimeSecs: UInt64?

    public var hasConfiguredChecks: Bool { checks?.isEmpty == false }
    public mutating func clearChecks() { checks = nil }

    enum CodingKeys: String, CodingKey {
        case id, agent, instruction, needs, dispatch, role, model, checks
        case requireBrowser = "require_browser"
        case requireComputerUse = "require_computer_use"
        case reasoningEffort = "reasoning_effort"
        case allowTakeover = "allow_takeover"
        case onConflict = "on_conflict"
        case contractLockPaths = "contract_lock_paths"
        case lockCreatedPaths = "lock_created_paths"
        case verifyRedCheck = "verify_red_check"
        case runsOn = "runs_on"
        case redispatchPolicy = "redispatch_policy"
        case retryPolicy = "retry_policy"
        case idleTimeoutSecs = "idle_timeout_secs"
        case maxWallTimeSecs = "max_wall_time_secs"
    }

    public init(
        id: String,
        agent: String,
        instruction: String,
        needs: [String] = [],
        dispatch: DispatchWire? = nil,
        role: String? = nil,
        model: String? = nil,
        reasoningEffort: String? = nil,
        allowTakeover: Bool? = nil,
        onConflict: OnConflictWire? = nil,
        contractLockPaths: [String]? = nil,
        lockCreatedPaths: Bool? = nil,
        verifyRedCheck: [String]? = nil,
        runsOn: PlacementWire? = nil,
        redispatchPolicy: RedispatchPolicyWire? = nil,
        requireBrowser: Bool? = nil,
        requireComputerUse: Bool? = nil
    ) {
        self.requireBrowser = requireBrowser
        self.requireComputerUse = requireComputerUse
        self.id = id
        self.agent = agent
        self.instruction = instruction
        self.needs = needs
        self.dispatch = dispatch
        self.role = role
        self.model = model
        self.reasoningEffort = reasoningEffort
        self.allowTakeover = allowTakeover
        self.onConflict = onConflict
        self.contractLockPaths = contractLockPaths
        self.lockCreatedPaths = lockCreatedPaths
        self.verifyRedCheck = verifyRedCheck
        self.runsOn = runsOn
        self.redispatchPolicy = redispatchPolicy
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.pipelineFields(CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        agent = try c.decode(String.self, forKey: .agent)
        instruction = try c.decode(String.self, forKey: .instruction)
        needs = c.contains(.needs) ? try c.decode([String].self, forKey: .needs) : []
        dispatch = try c.decodeIfPresent(DispatchWire.self, forKey: .dispatch)
        role = try c.decodeIfPresent(String.self, forKey: .role)
        model = try c.decodeIfPresent(String.self, forKey: .model)
        reasoningEffort = try c.decodeIfPresent(String.self, forKey: .reasoningEffort)
        checks = try c.decodeIfPresent([PipelineSetting].self, forKey: .checks)
        retryPolicy = try c.decodeIfPresent(PipelineSetting.self, forKey: .retryPolicy)
        idleTimeoutSecs = try c.decodeIfPresent(UInt64.self, forKey: .idleTimeoutSecs)
        maxWallTimeSecs = try c.decodeIfPresent(UInt64.self, forKey: .maxWallTimeSecs)
        allowTakeover = c.contains(.allowTakeover) ? try c.decode(Bool.self, forKey: .allowTakeover) : nil
        onConflict = try c.decodeIfPresent(OnConflictWire.self, forKey: .onConflict)
        contractLockPaths = c.contains(.contractLockPaths) ? try c.decode([String].self, forKey: .contractLockPaths) : nil
        lockCreatedPaths = c.contains(.lockCreatedPaths) ? try c.decode(Bool.self, forKey: .lockCreatedPaths) : nil
        verifyRedCheck = try c.decodeIfPresent([String].self, forKey: .verifyRedCheck)
        runsOn = try c.decodeIfPresent(PlacementWire.self, forKey: .runsOn)
        redispatchPolicy = try c.decodeIfPresent(RedispatchPolicyWire.self, forKey: .redispatchPolicy)
        requireBrowser = try c.decodeIfPresent(Bool.self, forKey: .requireBrowser)
        requireComputerUse = try c.decodeIfPresent(Bool.self, forKey: .requireComputerUse)
    }

    public var isCodingRole: Bool {
        role.map { $0 == "code" } ?? (dispatch == nil && TaskWire.localAgents.contains(agent))
    }
}

// The canvas edits nodes. Keep the backend-owned service and attachment settings
// intact, including nested scope and budget fields, for its validate and submit calls.
private enum PipelineSetting: Codable, Hashable, Sendable {
    case null, bool(Bool), number(Decimal), text(String), list([Self]), object([String: Self])

    init(from decoder: Decoder) throws {
        let value = try decoder.singleValueContainer()
        if value.decodeNil() { self = .null }
        else if let bool = try? value.decode(Bool.self) { self = .bool(bool) }
        else if let text = try? value.decode(String.self) { self = .text(text) }
        else if let number = try? value.decode(Decimal.self) { self = .number(number) }
        else if let items = try? value.decode([Self].self) { self = .list(items) }
        else { self = .object(try value.decode([String: Self].self)) }
    }

    func encode(to encoder: Encoder) throws {
        var value = encoder.singleValueContainer()
        switch self {
        case .null: try value.encodeNil()
        case .bool(let b): try value.encode(b)
        case .number(let n): try value.encode(n)
        case .text(let s): try value.encode(s)
        case .list(let items): try value.encode(items)
        case .object(let fields): try value.encode(fields)
        }
    }
}

public struct PipelineWire: Codable, Sendable, Equatable, Hashable {
    public var nodes: [PipelineNodeWire]
    public var autoHeal: AutoHealPolicyWire?
    public var contextCapsule: ContextCapsuleWire?
    public var disablePlaybook: Bool?
    public var workerPool: WorkerPoolPolicyWire?
    private var services: [String: [String: PipelineSetting]]?
    private var attachments: [[String: PipelineSetting]]?
    private var exportPolicyTOML: String?
    public private(set) var defaultModel: String?
    public private(set) var defaultEffort: String?
    private var retryPolicy: PipelineSetting?
    public var onConflict: OnConflictWire?

    enum CodingKeys: String, CodingKey {
        case nodes, services, attachments, contextCapsule = "context_capsule", disablePlaybook = "disable_playbook"
        case autoHeal = "auto_heal"
        case workerPool = "worker_pool"
        case exportPolicyTOML = "export_policy_toml"
        case defaultModel = "default_model"
        case defaultEffort = "default_effort"
        case retryPolicy = "retry_policy"
        case onConflict = "on_conflict"
    }

    private enum Alias: String, CodingKey { case healBudget = "heal_budget" }

    public init(nodes: [PipelineNodeWire], autoHeal: AutoHealPolicyWire? = nil, workerPool: WorkerPoolPolicyWire? = nil) {
        self.nodes = nodes
        self.autoHeal = autoHeal
        self.workerPool = workerPool
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.pipelineFields(CodingKeys.self, aliases: [Alias.healBudget.rawValue])
        let alias = try decoder.container(keyedBy: Alias.self)
        if alias.contains(.healBudget) {
            guard !c.contains(.autoHeal) else {
                throw DecodingError.dataCorruptedError(forKey: .autoHeal, in: c, debugDescription: "重复定义自愈策略")
            }
            autoHeal = try alias.decodeIfPresent(AutoHealPolicyWire.self, forKey: .healBudget)
        } else {
            autoHeal = try c.decodeIfPresent(AutoHealPolicyWire.self, forKey: .autoHeal)
        }
        nodes = try c.decode([PipelineNodeWire].self, forKey: .nodes)
        contextCapsule = try c.decodeIfPresent(ContextCapsuleWire.self, forKey: .contextCapsule)
        disablePlaybook = try c.decodeIfPresent(Bool.self, forKey: .disablePlaybook)
        workerPool = try c.decodeIfPresent(WorkerPoolPolicyWire.self, forKey: .workerPool)
        services = c.contains(.services) ? try c.decode([String: [String: PipelineSetting]].self, forKey: .services) : nil
        attachments = c.contains(.attachments) ? try c.decode([[String: PipelineSetting]].self, forKey: .attachments) : nil
        exportPolicyTOML = try c.decodeIfPresent(String.self, forKey: .exportPolicyTOML)
        defaultModel = try c.decodeIfPresent(String.self, forKey: .defaultModel)
        defaultEffort = try c.decodeIfPresent(String.self, forKey: .defaultEffort)
        retryPolicy = try c.decodeIfPresent(PipelineSetting.self, forKey: .retryPolicy)
        onConflict = try c.decodeIfPresent(OnConflictWire.self, forKey: .onConflict)
    }

    /// Mirrors `Pipeline::requires_project` in `crates/core/src/pipeline.rs`.
    public var requiresProject: Bool {
        nodes.contains { node in
            if node.isCodingRole || node.agent == "integrator" || node.role == "integrate" {
                return true
            }
            if let dispatch = node.dispatch {
                return dispatch.agents.contains { TaskWire.localAgents.contains($0) }
            }
            return false
        }
    }

    public var needsDriver: Bool {
        hasIntegrator || nodes.contains { TaskWire.localAgents.contains($0.agent) || $0.dispatch?.agents.contains(where: TaskWire.localAgents.contains) == true }
    }

    public var hasIntegrator: Bool {
        nodes.contains { $0.agent == "integrator" }
    }

    public var integratorsHaveChecks: Bool {
        hasIntegrator && nodes.filter { $0.agent == "integrator" }.allSatisfy(\.hasConfiguredChecks)
    }

    /// Scope lists refer to node IDs just like graph edges. Keep a listed node's
    /// identity when it is renamed or deleted in the editor.
    public mutating func updateAttachmentTargets(renamed: [String: String], removed: Set<String>) {
        guard var attachments, !renamed.isEmpty || !removed.isEmpty else { return }
        for index in attachments.indices {
            for key in ["visible_scope", "takeover_targets"] {
                guard case .object(var scope) = attachments[index][key],
                      scope["scope"] == .text("node_slugs"),
                      case .list(let targets) = scope["targets"] else { continue }
                scope["targets"] = .list(targets.compactMap { target in
                    guard case .text(let id) = target else { return target }
                    if removed.contains(id) { return nil }
                    return renamed[id].map(PipelineSetting.text) ?? target
                })
                attachments[index][key] = .object(scope)
            }
        }
        self.attachments = attachments
    }
}

// MARK: - Core Snapshot & Domain Wire Models

public enum WorkspaceKind: String, Codable, Sendable {
    case git, folder
}

public enum CheckMode: String, Codable, Sendable, CaseIterable {
    case auto
    case aiReviewOnly = "ai_review_only"
    case custom

    public static func legacy(check: [String]) -> Self { check.isEmpty ? .auto : .custom }

    /// CLI Auto can carry an explicit command. Present it as editable when reopening the form.
    public func editorSelection(check: [String]) -> Self {
        self == .auto && !check.isEmpty ? .custom : self
    }
}

public struct ProjectWire: Codable, Sendable, Equatable, Hashable {
    public let root: String
    public let base: String
    public let branch: String?

    public let workspaceKind: WorkspaceKind

    enum CodingKeys: String, CodingKey {
        case root, base, branch
        case workspaceKind = "workspace_kind"
    }

    public init(root: String, base: String, branch: String?, workspaceKind: WorkspaceKind = .git) {
        self.root = root
        self.base = base
        self.branch = branch
        self.workspaceKind = workspaceKind
    }

    public init(from decoder: any Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        root = try values.decode(String.self, forKey: .root)
        base = try values.decode(String.self, forKey: .base)
        branch = try values.decodeIfPresent(String.self, forKey: .branch)
        workspaceKind = try values.decodeIfPresent(WorkspaceKind.self, forKey: .workspaceKind) ?? .git
    }

    public var shortBase: String {
        String(base.prefix(7))
    }

    public var displayBranch: String {
        guard let branch else { return "detached" }
        if branch.hasPrefix("refs/heads/") {
            return String(branch.dropFirst("refs/heads/".count))
        }
        return branch
    }

    public var repoName: String {
        URL(fileURLWithPath: root).lastPathComponent
    }
}

public struct MergeConflictWire: Codable, Sendable, Hashable {
    public let conflictedFiles: [String]
    public let worktree: String
    public let summary: String
    public let parentCommits: [String]?
    public let mergeBases: [String]?

    enum CodingKeys: String, CodingKey {
        case worktree, summary
        case conflictedFiles = "conflicted_files"
        case parentCommits = "parent_commits"
        case mergeBases = "merge_bases"
    }
}

public struct TaskWire: Codable, Sendable, Equatable, Hashable, Identifiable {
    public let id: Int64
    public let agent: String
    public let instruction: String
    public let status: String
    public let token: String?
    public let result: String?
    public let role: String?
    public let nodeKey: String?
    public let conflict: MergeConflictWire?
    public var retryAfterMs: Int64?
    public var retryErrorClass: String?
    public var retryReason: String?
    public var autoRetriesUsed: UInt32?
    public var autoRetriesMax: UInt32?
    public var remoteWorker: RemoteWorkerWire?

    enum CodingKeys: String, CodingKey {
        case id, agent, instruction, status, token, result, role, conflict
        case nodeKey = "node_key"
        case retryAfterMs = "retry_after_ms"
        case retryErrorClass = "retry_error_class"
        case retryReason = "retry_reason"
        case autoRetriesUsed = "auto_retries_used"
        case autoRetriesMax = "auto_retries_max"
        case remoteWorker = "remote_worker"
    }

    init(id: Int64, agent: String, instruction: String, status: String, token: String?, result: String?, role: String? = nil, nodeKey: String? = nil, conflict: MergeConflictWire? = nil) {
        self.id = id
        self.agent = agent
        self.instruction = instruction
        self.status = status
        self.token = token
        self.result = result
        self.role = role
        self.nodeKey = nodeKey
        self.conflict = conflict
    }

    public static let nativeAgents = ["codex", "claude", "agy-cli"]
    public static let desktopAgents = ["agy-app", "codex-app", "claude-app"]
    public static let localAgents = nativeAgents + desktopAgents
    public var isDesktop: Bool { Self.desktopAgents.contains(agent) }
    public var isLocalAgent: Bool { isNative || isDesktop }

    public var isNative: Bool { Self.nativeAgents.contains(agent) }

    public var isCodingRole: Bool {
        role.map { $0 == "code" } ?? isLocalAgent
    }

    public var isNativeCodingRole: Bool { isNative && isCodingRole }

    public var isAGYCodingRole: Bool {
        agent == "agy" && role == "code"
    }

    public var isIntegrator: Bool {
        agent == "integrator"
    }

    public var isReviewableGitTask: Bool {
        status == "completed" && (isCodingRole || isIntegrator)
    }

    public var adapterKind: String {
        Self.adapterKind(for: agent)
    }

    public static func adapterKind(for agent: String) -> String {
        switch agent {
        case let agent where nativeAgents.contains(agent): return "native"
        case let agent where desktopAgents.contains(agent): return "desktop_app"
        case "integrator": return "builtin"
        case "aider": return "discovery_only"
        default: return "mcp"
        }
    }
}

public struct EdgeWire: Codable, Sendable, Equatable, Hashable {
    public let from: Int64
    public let to: Int64

    public init(from: Int64, to: Int64) {
        self.from = from
        self.to = to
    }
}

public struct ApprovalWire: Codable, Sendable, Equatable, Hashable {
    public let taskID: Int64
    public let commit: String
    public var reviewRevision: Int64? = nil
    public var mode: String?
    public var targetBranch: String?
    public var targetDir: String?
    public var rollbackDir: String?
    public var deliveredCommit: String?

    enum CodingKeys: String, CodingKey {
        case taskID = "task_id"
        case commit
        case reviewRevision = "review_revision"
        case mode
        case targetBranch = "target_branch"
        case targetDir = "target_dir", rollbackDir = "rollback_dir"
        case deliveredCommit = "delivered_commit"
    }

    public var shortCommit: String {
        String(commit.prefix(7))
    }
}

public struct AgentCooldownWire: Codable, Sendable, Equatable {
    public let agent: String
    public let readyAtMs: Int64
    public let errorClass: String
    public let reason: String?

    enum CodingKeys: String, CodingKey {
        case agent, reason
        case readyAtMs = "ready_at_ms"
        case errorClass = "error_class"
    }
}

public struct QuestionOptionWire: Codable, Sendable, Hashable, Identifiable {
    public var id: String { label }
    public let label: String
    public let description: String?
    public let recommended: Bool

    public init(label: String, description: String? = nil, recommended: Bool = false) {
        self.label = label
        self.description = description
        self.recommended = recommended
    }

    public init(from decoder: any Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        label = try values.decode(String.self, forKey: .label)
        description = try values.decodeIfPresent(String.self, forKey: .description)
        recommended = try values.decodeIfPresent(Bool.self, forKey: .recommended) ?? false
    }
}

public struct QuestionItemWire: Codable, Sendable, Hashable, Identifiable {
    public let id: String
    public let question: String
    public let multiSelect: Bool
    public let options: [QuestionOptionWire]

    public init(id: String, question: String, multiSelect: Bool = false, options: [QuestionOptionWire]) {
        self.id = id
        self.question = question
        self.multiSelect = multiSelect
        self.options = options
    }

    enum CodingKeys: String, CodingKey {
        case id, question, options
        case multiSelect = "multi_select"
    }

    public init(from decoder: any Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        id = try values.decode(String.self, forKey: .id)
        question = try values.decode(String.self, forKey: .question)
        multiSelect = try values.decodeIfPresent(Bool.self, forKey: .multiSelect) ?? false
        options = try values.decode([QuestionOptionWire].self, forKey: .options)
    }
}

public struct QuestionAnswerWire: Codable, Sendable, Hashable, Identifiable {
    public var id: String { questionID }
    public let questionID: String
    public let selectedLabels: [String]
    public let customText: String?

    public init(questionID: String, selectedLabels: [String] = [], customText: String? = nil) {
        self.questionID = questionID
        self.selectedLabels = selectedLabels
        self.customText = customText
    }

    enum CodingKeys: String, CodingKey {
        case questionID = "question_id", selectedLabels = "selected_labels", customText = "custom_text"
    }

    public init(from decoder: any Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        questionID = try values.decode(String.self, forKey: .questionID)
        selectedLabels = try values.decodeIfPresent([String].self, forKey: .selectedLabels) ?? []
        customText = try values.decodeIfPresent(String.self, forKey: .customText)
    }
}

public struct TaskQuestionCardWire: Codable, Sendable, Hashable, Identifiable {
    public let id: Int64
    public let taskID: Int64
    public let attempt: UInt32
    public let status: String
    public let title: String
    public let allowSkip: Bool
    public let questions: [QuestionItemWire]
    public let answers: [QuestionAnswerWire]?
    public let askedAtMs: Int64
    public let answeredAtMs: Int64?

    public init(id: Int64, taskID: Int64, attempt: UInt32, status: String, title: String,
                allowSkip: Bool, questions: [QuestionItemWire], answers: [QuestionAnswerWire]? = nil,
                askedAtMs: Int64, answeredAtMs: Int64? = nil) {
        self.id = id
        self.taskID = taskID
        self.attempt = attempt
        self.status = status
        self.title = title
        self.allowSkip = allowSkip
        self.questions = questions
        self.answers = answers
        self.askedAtMs = askedAtMs
        self.answeredAtMs = answeredAtMs
    }

    enum CodingKeys: String, CodingKey {
        case id, attempt, status, title, questions, answers
        case taskID = "task_id", allowSkip = "allow_skip", askedAtMs = "asked_at_ms", answeredAtMs = "answered_at_ms"
    }
}

public struct SnapshotWire: Codable, Sendable, Equatable {
    public let project: ProjectWire?
    public let tasks: [TaskWire]
    public let edges: [EdgeWire]
    public let status: String
    public let cursor: Int64
    public let approval: ApprovalWire?
    public var activeReviewRevision: Int64? = nil
    public var activeReviewTaskID: Int64? = nil
    public var reviewGatePassed: Bool? = nil
    public var canEnqueue: Bool? = nil
    public var canContinueConversation: Bool? = nil
    public var nextRetryAtMs: Int64? = nil
    public var agentCooldowns: [AgentCooldownWire] = []
    public var pendingQuestions: [TaskQuestionCardWire]? = nil

    public var activePendingQuestions: [TaskQuestionCardWire] {
        pendingQuestions ?? []
    }

    enum CodingKeys: String, CodingKey {
        case project, tasks, edges, status, cursor, approval
        case activeReviewRevision = "active_review_revision"
        case activeReviewTaskID = "active_review_task_id"
        case reviewGatePassed = "review_gate_passed"
        case canEnqueue = "can_enqueue"
        case canContinueConversation = "can_continue_conversation"
        case nextRetryAtMs = "next_retry_at_ms"
        case agentCooldowns = "agent_cooldowns"
        case pendingQuestions = "pending_questions"
    }

    public func approvalTask(events: [RunEventWire]) -> TaskWire? {
        guard approval == nil, status == "completed", reviewGatePassed != false, let revision = activeReviewRevision else { return nil }
        let taskID = activeReviewTaskID ?? events.last { $0.kind == "review_ready" && $0.status == "r\(revision)" }?.taskID
        let integrators = tasks.filter { $0.isIntegrator && $0.status == "completed" }
        if let taskID { return integrators.first { $0.id == taskID } }
        return integrators.count == 1 ? integrators.first : nil
    }

    public var tasksWaitingOnDependencies: Set<Int64> {
        let completed = Set(tasks.lazy.filter { $0.status == "completed" }.map(\.id))
        return Set(edges.lazy.filter { !completed.contains($0.from) }.map(\.to))
    }

    public var readyTasks: [TaskWire] {
        guard status != "cancelled", approval == nil else { return [] }
        let blocked = tasksWaitingOnDependencies
        let nowMs = Int64(Date.now.timeIntervalSince1970 * 1000)
        return tasks.filter { $0.status == "queued" && !blocked.contains($0.id) && ($0.retryAfterMs ?? 0) <= nowMs }
    }

    public var readyExternalTasks: [TaskWire] { readyTasks.filter { $0.adapterKind == "mcp" } }
}

extension SnapshotWire {
    public init(from decoder: any Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        project = try values.decodeIfPresent(ProjectWire.self, forKey: .project)
        tasks = try values.decode([TaskWire].self, forKey: .tasks)
        edges = try values.decode([EdgeWire].self, forKey: .edges)
        status = try values.decode(String.self, forKey: .status)
        cursor = try values.decode(Int64.self, forKey: .cursor)
        approval = try values.decodeIfPresent(ApprovalWire.self, forKey: .approval)
        activeReviewRevision = try values.decodeIfPresent(Int64.self, forKey: .activeReviewRevision)
        activeReviewTaskID = try values.decodeIfPresent(Int64.self, forKey: .activeReviewTaskID)
        reviewGatePassed = try values.decodeIfPresent(Bool.self, forKey: .reviewGatePassed)
        canEnqueue = try values.decodeIfPresent(Bool.self, forKey: .canEnqueue)
        canContinueConversation = try values.decodeIfPresent(Bool.self, forKey: .canContinueConversation)
        nextRetryAtMs = try values.decodeIfPresent(Int64.self, forKey: .nextRetryAtMs)
        agentCooldowns = try values.decodeIfPresent([AgentCooldownWire].self, forKey: .agentCooldowns) ?? []
        pendingQuestions = try values.decodeIfPresent([TaskQuestionCardWire].self, forKey: .pendingQuestions)
    }
}

// MARK: - Events, Attempts, Review & Driver Wire Models

public struct RunEventWire: Codable, Sendable, Equatable, Identifiable {
    public let seq: Int64
    public let taskID: Int64?
    public let kind: String
    public let status: String
    public let timestamp: String

    public var id: Int64 { seq }

    enum CodingKeys: String, CodingKey {
        case seq
        case taskID = "task_id"
        case kind
        case status
        case timestamp
    }
}

public struct EventsPageWire: Codable, Sendable, Equatable {
    public let nextCursor: Int64
    public let events: [RunEventWire]

    enum CodingKeys: String, CodingKey {
        case nextCursor = "next_cursor"
        case events
    }
}

public struct ReadinessWire: Decodable, Sendable {
    public let tasks: [TaskReadinessWire]
}

public struct TaskReadinessWire: Decodable, Sendable {
    public let id: Int64
    public let status: String
    public let waitingOn: [Int64]
    public let awaitingModel: Bool
    public let nextForRole: Bool

    enum CodingKeys: String, CodingKey {
        case id, status
        case waitingOn = "waiting_on"
        case awaitingModel = "awaiting_model"
        case nextForRole = "next_for_role"
    }
}

public struct NativeProcessWire: Codable, Sendable, Equatable {
    public let cwd: String
    public let workerPID: UInt32
    public let nativePID: UInt32

    enum CodingKeys: String, CodingKey {
        case cwd
        case workerPID = "worker_pid"
        case nativePID = "native_pid"
    }
}

public struct AttemptWire: Codable, Sendable, Equatable, Identifiable {
    public let number: UInt32
    public let status: String
    public let result: String?
    public let requestedModel: String?
    public let requestedReasoningEffort: String?
    public let modelSelected: Bool?
    public let nativeProcess: NativeProcessWire?
    public let usage: TokenUsageWire?
    public let startedAtMs: Int64?
    public let endedAtMs: Int64?
    public let worktree: String?
    public let conflict: MergeConflictWire?

    public var duration: Duration? {
        guard let start = startedAtMs, let end = endedAtMs, start >= 0, end >= start else { return nil }
        return .milliseconds(end - start)
    }

    public var id: UInt32 { number }

    public init(
        number: UInt32,
        status: String,
        result: String? = nil,
        requestedModel: String? = nil,
        requestedReasoningEffort: String? = nil,
        modelSelected: Bool? = nil,
        nativeProcess: NativeProcessWire? = nil,
        usage: TokenUsageWire? = nil,
        startedAtMs: Int64? = nil,
        endedAtMs: Int64? = nil,
        worktree: String? = nil,
        conflict: MergeConflictWire? = nil
    ) {
        self.number = number
        self.status = status
        self.result = result
        self.requestedModel = requestedModel
        self.requestedReasoningEffort = requestedReasoningEffort
        self.modelSelected = modelSelected
        self.nativeProcess = nativeProcess
        self.usage = usage
        self.startedAtMs = startedAtMs
        self.endedAtMs = endedAtMs
        self.worktree = worktree
        self.conflict = conflict
    }

    enum CodingKeys: String, CodingKey {
        case number
        case status
        case result
        case requestedModel = "requested_model"
        case requestedReasoningEffort = "requested_reasoning_effort"
        case modelSelected = "model_selected"
        case nativeProcess = "native_process"
        case startedAtMs = "started_at_ms"
        case endedAtMs = "ended_at_ms"
        case usage, worktree, conflict
    }
}

public enum ModelSelectionChoice: Sendable, Equatable, Hashable {
    case inherit
    case nativeDefault
    case specific(String)

    public var specificValue: String? {
        if case .specific(let value) = self { return value }
        return nil
    }
}

public struct ModelCatalogWire: Codable, Sendable, Equatable {
    public let agent: String
    public let source: String
    public let models: [String]
}

public struct AwaitingModelWire: Codable, Sendable, Equatable, Identifiable {
    public let taskID: Int64
    public let agent: String
    public let attempt: UInt32

    public var id: Int64 { taskID }

    enum CodingKeys: String, CodingKey {
        case taskID = "task_id"
        case agent
        case attempt
    }
}

public struct ModelPolicyWire: Codable, Sendable, Equatable {
    public let requireChoice: Bool
    public let awaiting: [AwaitingModelWire]

    enum CodingKeys: String, CodingKey {
        case requireChoice = "require_choice"
        case awaiting
    }
}

public struct RunConfigWire: Codable, Sendable, Equatable {
    public let project: String?
    public let workDir: String
    public let check: [String]
    public var checkMode: CheckMode?
    public var effectiveCheckMode: CheckMode { checkMode ?? .legacy(check: check) }
    public var snapshotCommand: [String]? = nil
    public var snapshotDir: String? = nil
    public var previewCommand: [String]? = nil
    public var concurrency: UInt32? = nil

    public var previewOptions: PreviewGateOptions {
        .init(snapshotCommand: snapshotCommand, snapshotDir: snapshotDir, previewCommand: previewCommand)
    }

    enum CodingKeys: String, CodingKey {
        case project
        case workDir = "work_dir"
        case check, concurrency
        case checkMode = "check_mode"
        case snapshotCommand = "snapshot_command", snapshotDir = "snapshot_dir", previewCommand = "preview_command"
    }
}

public struct ReviewWire: Codable, Sendable, Equatable {
    public let taskID: Int64
    public let attempt: UInt32
    public let commit: String
    public let reviewRevision: Int64?
    public let diff: String
    public let diffTruncated: Bool
    public let checkLog: String?
    public let logTruncated: Bool
    public internal(set) var conflictResolution: ConflictInfoWire?
    public var reviewGatePassed: Bool? = nil

    enum CodingKeys: String, CodingKey {
        case taskID = "task_id"
        case attempt
        case commit
        case reviewRevision = "review_revision"
        case diff
        case diffTruncated = "diff_truncated"
        case checkLog = "check_log"
        case logTruncated = "log_truncated"
        case conflictResolution = "conflict_resolution"
        case reviewGatePassed = "review_gate_passed"
    }

    public var shortCommit: String {
        String(commit.prefix(7))
    }
}

public struct DriverStatusWire: Codable, Sendable, Equatable {
    public let state: String
    public let mode: String?
    public let pid: UInt32?
    public let startedAt: UInt64?
    public let endedAt: UInt64?
    public let error: String?
    public let log: String

    enum CodingKeys: String, CodingKey {
        case state
        case mode
        case pid
        case startedAt = "started_at"
        case endedAt = "ended_at"
        case error
        case log
    }
}

// MARK: - Doctor, Inventory & MCP Sessions Wire Models

public struct DiscoveredAgentWire: Codable, Sendable, Equatable, Identifiable {
    public let id: String
    public let executable: String?
}

public struct MCPSessionWire: Codable, Sendable, Equatable, Identifiable, Hashable {
    public let sessionID: String
    public let agent: String
    public let clientName: String
    public let source: String
    public let connectedAtMs: UInt64
    public let lastSeenMs: UInt64

    public var id: String { sessionID }

    enum CodingKeys: String, CodingKey {
        case sessionID = "session_id"
        case agent
        case clientName = "client_name"
        case source
        case connectedAtMs = "connected_at_ms"
        case lastSeenMs = "last_seen_ms"
    }
}

public struct InventoryAssignmentWire: Codable, Sendable, Equatable, Hashable, Identifiable {
    public let id: Int64
    public let status: String
}

public struct InventoryAgentWire: Codable, Sendable, Equatable, Identifiable, Hashable {
    public let id: String
    public let adapter: String
    public let executable: String?
    public let desktopApp: String?
    public let tasks: [InventoryAssignmentWire]
    public let sessions: [MCPSessionWire]

    enum CodingKeys: String, CodingKey {
        case id
        case adapter
        case executable
        case desktopApp = "desktop_app"
        case tasks
        case sessions
    }
}

public struct InventoryDriverWire: Codable, Sendable, Equatable {
    public let state: String
    public let mode: String?
    public let pid: UInt32?
}

public struct InventoryWire: Codable, Sendable, Equatable {
    public let project: ProjectWire?
    public let driver: InventoryDriverWire?
    public let agents: [InventoryAgentWire]
}

// MARK: - Small Action Responses

public struct ValidateResponseWire: Codable, Sendable, Equatable {
    public let valid: Bool
}

public struct CancelResponseWire: Codable, Sendable, Equatable {
    public let changed: Bool
}

public struct GuidanceReceiptWire: Codable, Equatable, Sendable {
    public let outcome: String
    public let guidanceID: Int64
    public let taskID: Int64
    public let inputVersion: Int64

    enum CodingKeys: String, CodingKey {
        case outcome
        case guidanceID = "guidance_id"
        case taskID = "task_id"
        case inputVersion = "input_version"
    }
}

public struct ReclaimedWorktreeWire: Codable, Sendable {
    public struct Claim: Codable, Sendable {
        public let id: Int64
        public let attempt: UInt32
        public let token: String
        public let instruction: String?
        public let key: String?
    }
    public let task: Claim
    public let worktree: String
}

public struct ApproveResponseWire: Codable, Sendable, Equatable {
    public let approved: String
}

// MARK: - v2 Activity, Token Usage, Check Log & Project Runs Wire Models

public enum BackendCapability: String, CaseIterable, Sendable, Hashable {
    case hubNodes = "hub_nodes"
    case hubEnroll = "hub_enroll"
    case hubStatus = "hub_status"
    case hubStart = "hub_start"
    case hubStop = "hub_stop"
    case hubScan = "hub_scan"
    case hubConnectLan = "hub_connect_lan"
    case hubConnectAssist = "hub_connect_assist"
    case recipes
    case readiness
    case dispatchPlan
    case activity
    case usage
    case checkLog
    case projectRuns
    case collisions, steer, guidance, takeover
    case humanPatch = "human_patch"
    case persistentGuidance
    case conflictInfo
    case resolveConflict
    case contractLocks
    case reviewVerdicts = "review_verdicts"
    case healStatus = "heal_status"
    case diffAttribution, reviseComments, previewArtifacts, deliveryStatus, rebaseVerify, prDraft, createPR
    case contextCapsule = "context_capsule"
    case playbookRead = "playbook_read"
    case playbookDistill = "playbook_distill"
    case timeline, analytics
    case exportBundle = "export_bundle"
    case inspectBundle = "inspect_bundle"
    case agentEnvironment = "agent_environment"
    case setupHost = "setup_host"
    case removeHostSetup = "remove_host_setup"
    case coordBrief = "coord_brief"
    case coordStatus = "coord_status"
    case coordCollisions = "coord_collisions"
    case coordQueue = "coord_queue"
    case coordTickets = "ticket_list"
    case coordPreview = "coord_preview"
    case coordScope = "coord_expand_scope"
}

public struct TokenUsageWire: Codable, Sendable, Equatable, Hashable {
    public let inputTokens: UInt64?
    public let outputTokens: UInt64?
    public let cacheReadTokens: UInt64?
    public let cacheWriteTokens: UInt64?

    public init(
        inputTokens: UInt64? = nil,
        outputTokens: UInt64? = nil,
        cacheReadTokens: UInt64? = nil,
        cacheWriteTokens: UInt64? = nil
    ) {
        self.inputTokens = inputTokens
        self.outputTokens = outputTokens
        self.cacheReadTokens = cacheReadTokens
        self.cacheWriteTokens = cacheWriteTokens
    }

    enum CodingKeys: String, CodingKey {
        case inputTokens = "input_tokens"
        case outputTokens = "output_tokens"
        case cacheReadTokens = "cache_read_tokens"
        case cacheWriteTokens = "cache_write_tokens"
    }

    public var hasAnyReportedField: Bool {
        inputTokens != nil || outputTokens != nil || cacheReadTokens != nil || cacheWriteTokens != nil
    }
}

public struct AgentActivityEventWire: Codable, Sendable, Equatable, Identifiable {
    public let seq: Int64
    public let kind: String
    public let timestamp: String
    public let toolName: String?
    public let detail: String?

    enum CodingKeys: String, CodingKey {
        case seq, kind, timestamp, detail
        case toolName = "tool_name"
    }

    public var id: Int64 { seq }

    public init(seq: Int64, kind: String, timestamp: String, toolName: String? = nil, detail: String? = nil) {
        self.seq = seq
        self.kind = kind
        self.timestamp = timestamp
        self.toolName = toolName
        self.detail = detail
    }
}

public struct ActivityPageWire: Codable, Sendable, Equatable {
    public let events: [AgentActivityEventWire]
    public let nextCursor: Int64
    public let truncated: Bool
    public let usage: TokenUsageWire?

    public init(events: [AgentActivityEventWire], nextCursor: Int64, truncated: Bool, usage: TokenUsageWire? = nil) {
        self.events = events
        self.nextCursor = nextCursor
        self.truncated = truncated
        self.usage = usage
    }

    enum CodingKeys: String, CodingKey {
        case events
        case nextCursor = "next_cursor"
        case truncated
        case usage
    }
}

public struct FieldAttemptsWire: Codable, Sendable, Equatable, Hashable {
    public let inputTokens: UInt64
    public let outputTokens: UInt64
    public let cacheReadTokens: UInt64
    public let cacheWriteTokens: UInt64

    public init(
        inputTokens: UInt64 = 0,
        outputTokens: UInt64 = 0,
        cacheReadTokens: UInt64 = 0,
        cacheWriteTokens: UInt64 = 0
    ) {
        self.inputTokens = inputTokens
        self.outputTokens = outputTokens
        self.cacheReadTokens = cacheReadTokens
        self.cacheWriteTokens = cacheWriteTokens
    }

    enum CodingKeys: String, CodingKey {
        case inputTokens = "input_tokens"
        case outputTokens = "output_tokens"
        case cacheReadTokens = "cache_read_tokens"
        case cacheWriteTokens = "cache_write_tokens"
    }
}

public struct AgentUsageWire: Codable, Sendable, Equatable, Identifiable, Hashable {
    public let agent: String
    public let attempts: UInt64
    public let reportedAttempts: UInt64
    public let tokens: TokenUsageWire
    public let fieldAttempts: FieldAttemptsWire?

    public var id: String { agent }

    public init(
        agent: String,
        attempts: UInt64,
        reportedAttempts: UInt64,
        tokens: TokenUsageWire,
        fieldAttempts: FieldAttemptsWire? = nil
    ) {
        self.agent = agent
        self.attempts = attempts
        self.reportedAttempts = reportedAttempts
        self.tokens = tokens
        self.fieldAttempts = fieldAttempts
    }

    enum CodingKeys: String, CodingKey {
        case agent
        case attempts
        case reportedAttempts = "reported_attempts"
        case tokens
        case fieldAttempts = "field_attempts"
    }
}

public struct RunUsageWire: Codable, Sendable, Equatable, Hashable {
    public let agents: [AgentUsageWire]

    public init(agents: [AgentUsageWire]) {
        self.agents = agents
    }
}

public struct CheckLogPageWire: Codable, Sendable, Equatable {
    public let task: Int64
    public let attempt: UInt32
    public let status: String
    public let available: Bool
    public let offset: UInt64
    public let nextOffset: UInt64
    public let size: UInt64
    public let hasMore: Bool
    public let data: [UInt8]

    public init(
        task: Int64,
        attempt: UInt32,
        status: String,
        available: Bool,
        offset: UInt64,
        nextOffset: UInt64,
        size: UInt64,
        hasMore: Bool,
        data: [UInt8]
    ) {
        self.task = task
        self.attempt = attempt
        self.status = status
        self.available = available
        self.offset = offset
        self.nextOffset = nextOffset
        self.size = size
        self.hasMore = hasMore
        self.data = data
    }

    enum CodingKeys: String, CodingKey {
        case task
        case attempt
        case status
        case available
        case offset
        case nextOffset = "next_offset"
        case size
        case hasMore = "has_more"
        case data
    }
}

public struct ProjectRunWire: Codable, Sendable, Equatable, Hashable {
    public let database: String
    public let project: String?
    public let base: String?
    public let branch: String?
    public let status: String
    public let taskCounts: [String: UInt64]
    public let driverState: String?
    public let liveSessions: Int?
    public let usage: RunUsageWire?
    public let createdAt: String?
    public let latestActivity: String?
    public let requestSummary: String?
    public let approved: Bool?

    public init(
        database: String,
        project: String? = nil,
        base: String?,
        branch: String?,
        status: String,
        taskCounts: [String: UInt64],
        driverState: String? = nil,
        liveSessions: Int? = nil,
        usage: RunUsageWire? = nil,
        createdAt: String? = nil,
        latestActivity: String? = nil,
        requestSummary: String? = nil,
        approved: Bool? = nil
    ) {
        self.database = database
        self.project = project
        self.base = base
        self.branch = branch
        self.status = status
        self.taskCounts = taskCounts
        self.driverState = driverState
        self.liveSessions = liveSessions
        self.usage = usage
        self.createdAt = createdAt
        self.latestActivity = latestActivity
        self.requestSummary = requestSummary
        self.approved = approved
    }

    enum CodingKeys: String, CodingKey {
        case database, project
        case base
        case branch
        case status
        case taskCounts = "task_counts"
        case driverState = "driver_state"
        case liveSessions = "live_sessions"
        case createdAt = "created_at"
        case latestActivity = "latest_activity"
        case requestSummary = "request_summary"
        case approved
        case usage
    }

    public var displayBranch: String {
        guard let branch else { return "detached" }
        if branch.hasPrefix("refs/heads/") {
            return String(branch.dropFirst("refs/heads/".count))
        }
        return branch
    }
}

public struct ProjectRunsOverviewWire: Codable, Sendable, Equatable {
    public let project: String?
    public let library: String
    public let runs: [ProjectRunWire]
    public let skipped: Int
    public let otherProjects: Int
    public let unbound: Int
    public let truncated: Bool

    public init(
        project: String?,
        library: String,
        runs: [ProjectRunWire],
        skipped: Int = 0,
        otherProjects: Int = 0,
        unbound: Int = 0,
        truncated: Bool = false
    ) {
        self.project = project
        self.library = library
        self.runs = runs
        self.skipped = skipped
        self.otherProjects = otherProjects
        self.unbound = unbound
        self.truncated = truncated
    }

    enum CodingKeys: String, CodingKey {
        case project
        case library
        case runs
        case skipped
        case otherProjects = "other_projects"
        case unbound
        case truncated
    }
}

// MARK: - Token Usage Formatting Contract (N1.3)

public enum UsageFormatter {
    private static let enUSPOSIX = Locale(identifier: "en_US_POSIX")

    /// Formats a nullable token count: `nil` -> `"—"`, explicit `0` -> `"0"`, large counts -> compact notation.
    public static func formatCount(_ count: UInt64?) -> String {
        guard let count else { return "—" }
        if count == 0 { return "0" }
        return count.formatted(.number.notation(.compactName).locale(enUSPOSIX))
    }

    /// Formats one attempt's inline summary (`输入 X · 输出 Y`), never adding cache fields onto `inputTokens`.
    public static func attemptSummary(_ usage: TokenUsageWire) -> String {
        "输入 \(formatCount(usage.inputTokens)) · 输出 \(formatCount(usage.outputTokens))"
    }

    /// Formats the cache breakdown tooltip (`缓存读 X · 缓存写 Y`).
    public static func cacheBreakdownTooltip(_ usage: TokenUsageWire) -> String {
        "缓存读 \(formatCount(usage.cacheReadTokens)) · 缓存写 \(formatCount(usage.cacheWriteTokens))"
    }

    /// Formats an aggregated field value for `AgentUsageWire`, annotating partial coverage when `covered < totalAttempts`.
    public static func formatFieldWithCoverage(
        value: UInt64?,
        coveredAttempts: UInt64?,
        totalAttempts: UInt64
    ) -> String {
        let base = formatCount(value)
        guard value != nil,
              let covered = coveredAttempts,
              totalAttempts > 0,
              covered < totalAttempts else {
            return base
        }
        return "\(base)（仅 \(covered) 次上报）"
    }
}
