import Foundation

public struct CollisionReportWire: Codable, Equatable, Sendable {
    public let checkedAt: String
    public let parallelTasks: [Int64]
    public let unreadableTasks: [Int64]
    public let overlaps: [CollisionOverlapWire]

    enum CodingKeys: String, CodingKey {
        case checkedAt = "checked_at", parallelTasks = "parallel_tasks", unreadableTasks = "unreadable_tasks", overlaps
    }

    public func overlaps(for taskID: Int64) -> [CollisionOverlapWire] {
        overlaps.filter { $0.tasks.contains { $0.taskID == taskID } }
    }
}

public struct CollisionOverlapWire: Codable, Equatable, Identifiable, Sendable {
    public enum Severity: String, Codable, Sendable { case high, warning }

    public let path: String
    public let severity: Severity
    public let tasks: [CollisionTaskWire]
    public var id: String { path }
}

public struct CollisionTaskWire: Codable, Equatable, Identifiable, Sendable {
    public enum Touch: String, Codable, Sendable { case dirty, committed, both }

    public let taskID: Int64
    public let attempt: UInt32
    public let agent: String
    public let status: String
    public let touch: Touch
    public var id: Int64 { taskID }

    enum CodingKeys: String, CodingKey {
        case taskID = "task_id", attempt, agent, status, touch
    }
}

extension DAGLayoutResult {
    func hasParallelCodingTasks(edges: [EdgeWire]) -> Bool {
        let ordered = columns.flatMap { column in
            column.compactMap { node -> Int64? in
                guard case let .task(task) = node.kind, task.isCodingRole else { return nil }
                return task.id
            }
        }
        // In topological order all coding tasks form one chain exactly when each
        // consecutive pair is connected, including through non-coding stages.
        return zip(ordered, ordered.dropFirst()).contains { first, second in
            !DAGLayoutEngine.affectedDescendants(of: first, edges: edges).contains(second)
        }
    }
}

public enum SteeringMode: String, Codable, CaseIterable, Sendable {
    case nextTurn = "next_turn"
    case currentTurn = "current_turn"
}

extension AttemptWire {
    /// The directory Rust captures for a takeover or a human patch.
    public var interventionWorktreePath: String? { worktree ?? nativeProcess?.cwd }
}

public struct GuidanceEntryWire: Codable, Equatable, Identifiable, Sendable {
    public enum Status: String, Codable, Sendable { case pending, delivered, acked }
    public enum EffectMode: String, Codable, Sendable {
        case nextAttempt = "next_attempt", supplementInFlight = "supplement_in_flight", hardConstraint = "hard_constraint"
    }

    public let guidanceID: Int64
    public let taskID: Int64
    public let actor: String
    public let content: String
    public let effectMode: EffectMode
    public let targetAttempt: UInt32?
    public let createdAtMs: Int64
    public let status: Status
    public let deliveryAttempt: UInt32?
    public let deliveredAtMs: Int64?
    public let ackedAtMs: Int64?
    public var id: Int64 { guidanceID }

    enum CodingKeys: String, CodingKey {
        case guidanceID = "guidance_id", taskID = "task_id", actor, content, status
        case effectMode = "effect_mode", targetAttempt = "target_attempt", createdAtMs = "created_at_ms"
        case deliveryAttempt = "delivery_attempt", deliveredAtMs = "delivered_at_ms", ackedAtMs = "acked_at_ms"
    }
}

struct SteerPayload: Encodable, Sendable {
    let op = "steer"
    let task: Int64
    let expectedAttempt: UInt32?
    let message: String
    let mode: SteeringMode
    let invalidateInFlight: Bool

    enum CodingKeys: String, CodingKey {
        case op, task, message, mode, expectedAttempt = "expected_attempt", invalidateInFlight = "invalidate_in_flight"
    }
}

struct TakeoverPayload: Encodable, Sendable {
    let op = "takeover"
    let task: Int64
    let expectedAttempt: UInt32
    let to: String
    let model: String?
    let effort: String?
    let reason: String?
    let preserveWorktree: Bool
    let forceStop: Bool

    enum CodingKeys: String, CodingKey {
        case op, task, to, model, effort, reason, expectedAttempt = "expected_attempt"
        case preserveWorktree = "preserve_worktree", forceStop = "force_stop"
    }
}

struct HumanPatchPayload: Encodable, Sendable {
    let op = "human_patch"
    let task: Int64
    let expectedAttempt: UInt32
    let summary: String?

    enum CodingKeys: String, CodingKey {
        case op, task, summary, expectedAttempt = "expected_attempt"
    }
}

// Both mutation replies extend the top-level Rust Task object.
public struct TakeoverReceiptWire: Codable, Equatable, Sendable {
    public let task: TaskWire
    public let attempt: UInt32
    public let handoffCommit: String?
    public let handoffSummary: String?

    enum CodingKeys: String, CodingKey {
        case attempt, handoffCommit = "handoff_commit", handoffSummary = "handoff_summary"
    }

    public init(from decoder: any Decoder) throws {
        task = try TaskWire(from: decoder)
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        attempt = try fields.decode(UInt32.self, forKey: .attempt)
        handoffCommit = try fields.decodeIfPresent(String.self, forKey: .handoffCommit)
        handoffSummary = try fields.decodeIfPresent(String.self, forKey: .handoffSummary)
    }

    public func encode(to encoder: any Encoder) throws {
        try task.encode(to: encoder)
        var fields = encoder.container(keyedBy: CodingKeys.self)
        try fields.encode(attempt, forKey: .attempt)
        try fields.encode(handoffCommit, forKey: .handoffCommit)
        try fields.encode(handoffSummary, forKey: .handoffSummary)
    }
}

public struct HumanPatchReceiptWire: Codable, Equatable, Sendable {
    public let task: TaskWire
    public let attempt: UInt32
    public let commit: String
    public let actor: String

    enum CodingKeys: String, CodingKey { case attempt, commit, actor }

    public init(from decoder: any Decoder) throws {
        task = try TaskWire(from: decoder)
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        attempt = try fields.decode(UInt32.self, forKey: .attempt)
        commit = try fields.decode(String.self, forKey: .commit)
        actor = try fields.decode(String.self, forKey: .actor)
    }

    public func encode(to encoder: any Encoder) throws {
        try task.encode(to: encoder)
        var fields = encoder.container(keyedBy: CodingKeys.self)
        try fields.encode(attempt, forKey: .attempt)
        try fields.encode(commit, forKey: .commit)
        try fields.encode(actor, forKey: .actor)
    }
}
