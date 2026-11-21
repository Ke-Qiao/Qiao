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
}

// MARK: - Pipeline Definition Wire Models (deny_unknown_fields compliant)

private struct PipelineField: CodingKey {
    let stringValue: String
    var intValue: Int? { nil }
    init?(intValue: Int) { return nil }
    init?(stringValue: String) { self.stringValue = stringValue }
}

private extension Decoder {
    func pipelineFields<Key: CodingKey>(_ keys: Key.Type) throws -> KeyedDecodingContainer<Key> {
        let fields = try container(keyedBy: PipelineField.self)
        if let unknown = fields.allKeys.first(where: { Key(stringValue: $0.stringValue) == nil }) {
            throw DecodingError.dataCorruptedError(forKey: unknown, in: fields,
                debugDescription: "管线包含未知字段 \(unknown.stringValue)")
        }
        return try container(keyedBy: keys)
    }
}

public struct DispatchWire: Codable, Sendable, Equatable, Hashable {
    public var agents: [String]
    public var maxTasks: Int

    public init(agents: [String], maxTasks: Int) {
        self.agents = agents
        self.maxTasks = maxTasks
    }

    enum CodingKeys: String, CodingKey {
        case agents
        case maxTasks = "max_tasks"
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.pipelineFields(CodingKeys.self)
        agents = try c.decode([String].self, forKey: .agents)
        maxTasks = try c.decode(Int.self, forKey: .maxTasks)
    }
}

public struct PipelineNodeWire: Codable, Sendable, Equatable, Hashable {
    public var id: String
    public var agent: String
    public var instruction: String
    public var needs: [String]
    public var dispatch: DispatchWire?

    public init(
        id: String,
        agent: String,
        instruction: String,
        needs: [String] = [],
        dispatch: DispatchWire? = nil
    ) {
        self.id = id
        self.agent = agent
        self.instruction = instruction
        self.needs = needs
        self.dispatch = dispatch
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.pipelineFields(CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        agent = try c.decode(String.self, forKey: .agent)
        instruction = try c.decode(String.self, forKey: .instruction)
        needs = c.contains(.needs) ? try c.decode([String].self, forKey: .needs) : []
        dispatch = try c.decodeIfPresent(DispatchWire.self, forKey: .dispatch)
    }
}

public struct PipelineWire: Codable, Sendable, Equatable, Hashable {
    public var nodes: [PipelineNodeWire]

    public init(nodes: [PipelineNodeWire]) {
        self.nodes = nodes
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.pipelineFields(CodingKeys.self)
        nodes = try c.decode([PipelineNodeWire].self, forKey: .nodes)
    }

    /// Mirrors `Pipeline::requires_project` in `crates/core/src/pipeline.rs`.
    public var requiresProject: Bool {
        nodes.contains { node in
            if ["codex", "claude", "integrator"].contains(node.agent) {
                return true
            }
            if let dispatch = node.dispatch {
                return dispatch.agents.contains { ["codex", "claude"].contains($0) }
            }
            return false
        }
    }

    public var hasIntegrator: Bool {
        nodes.contains { $0.agent == "integrator" }
    }
}

// MARK: - Core Snapshot & Domain Wire Models

public struct ProjectWire: Codable, Sendable, Equatable, Hashable {
    public let root: String
    public let base: String
    public let branch: String?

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

public struct TaskWire: Codable, Sendable, Equatable, Hashable, Identifiable {
    public let id: Int64
    public let agent: String
    public let instruction: String
    public let status: String
    public let token: String?
    public let result: String?

    public var isCodingRole: Bool {
        agent == "codex" || agent == "claude"
    }

    public var isIntegrator: Bool {
        agent == "integrator"
    }

    public var isReviewableGitTask: Bool {
        status == "completed" && (isCodingRole || isIntegrator)
    }

    public var adapterKind: String {
        switch agent {
        case "codex", "claude": return "native"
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

    enum CodingKeys: String, CodingKey {
        case taskID = "task_id"
        case commit
    }

    public var shortCommit: String {
        String(commit.prefix(7))
    }
}

public struct SnapshotWire: Codable, Sendable, Equatable {
    public let project: ProjectWire?
    public let tasks: [TaskWire]
    public let edges: [EdgeWire]
    public let status: String
    public let cursor: Int64
    public let approval: ApprovalWire?
    public var canEnqueue: Bool? = nil

    enum CodingKeys: String, CodingKey {
        case project, tasks, edges, status, cursor, approval
        case canEnqueue = "can_enqueue"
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
    public let modelSelected: Bool?
    public let nativeProcess: NativeProcessWire?

    public var id: UInt32 { number }

    enum CodingKeys: String, CodingKey {
        case number
        case status
        case result
        case requestedModel = "requested_model"
        case modelSelected = "model_selected"
        case nativeProcess = "native_process"
    }
}

public enum ModelSelectionChoice: Sendable, Equatable, Hashable {
    case inherit
    case nativeDefault
    case specific(String)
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
    public let project: String
    public let workDir: String
    public let check: [String]

    enum CodingKeys: String, CodingKey {
        case project
        case workDir = "work_dir"
        case check
    }
}

public struct ReviewWire: Codable, Sendable, Equatable {
    public let taskID: Int64
    public let attempt: UInt32
    public let commit: String
    public let diff: String
    public let diffTruncated: Bool
    public let checkLog: String?
    public let logTruncated: Bool

    enum CodingKeys: String, CodingKey {
        case taskID = "task_id"
        case attempt
        case commit
        case diff
        case diffTruncated = "diff_truncated"
        case checkLog = "check_log"
        case logTruncated = "log_truncated"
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

public struct ApproveResponseWire: Codable, Sendable, Equatable {
    public let approved: String
}
