import Foundation

// MARK: - Project Coordination Wire Models (RFC v1.2)

public enum ApprovalPolicyWire: String, Codable, Sendable, CaseIterable, Equatable, Hashable {
    case autoOnCleanReplay = "auto_on_clean_replay"
    case manualReapprove = "manual_reapprove"

    public var label: String {
        switch self {
        case .autoOnCleanReplay: "零冲突自动落盘"
        case .manualReapprove: "重放后手动复审"
        }
    }
}

public enum RunRelationModeWire: String, Codable, Sendable, Equatable, Hashable {
    case independent
    case dependent
    case alternative
}

public enum TicketWakeStageWire: String, Codable, Sendable, Equatable, Hashable {
    case delivered
    case candidateReady = "candidate_ready"
}

public enum TriageModeWire: String, Codable, Sendable, Equatable, Hashable {
    case auto
    case rules
    case ai
}

public enum TicketPriorityWire: String, Codable, Sendable, Equatable, Hashable {
    case normal
    case urgent
}

public enum TicketStateWire: String, Codable, Sendable, Equatable, Hashable {
    case draft
    case triaging
    case needsTriage = "needs_triage"
    case queuedWaiting = "queued_waiting"
    case queuedCapacity = "queued_capacity"
    case blockedDepFailed = "blocked_dep_failed"
    case dispatching
    case dispatched
    case merged
    case cancelled

    public var label: String {
        switch self {
        case .draft: "草稿"
        case .triaging: "准入研判中"
        case .needsTriage: "待裁决"
        case .queuedWaiting: "等待前置"
        case .queuedCapacity: "等待并发空槽"
        case .blockedDepFailed: "前置失败阻塞"
        case .dispatching: "正在唤醒"
        case .dispatched: "已派发"
        case .merged: "已合并"
        case .cancelled: "已取消"
        }
    }
}

public enum CollisionScopeWire: String, Codable, Sendable, Equatable, Hashable {
    case intraRun = "intra_run"
    case crossRun = "cross_run"
}

public enum DetectionLevelWire: String, Codable, Sendable, Equatable, Hashable {
    case l1Path = "l1_path"
    case l2Hunk = "l2_hunk"
    case l3Symbol = "l3_symbol"
    case l4MergeTree = "l4_merge_tree"
    case l4Verify = "l4_verify"

    public var shortLabel: String {
        switch self {
        case .l1Path: "L1 路径"
        case .l2Hunk: "L2 区间"
        case .l3Symbol: "L3 符号"
        case .l4MergeTree: "L4 预合并"
        case .l4Verify: "L4 验证"
        }
    }
}

public enum CoordSeverityWire: String, Codable, Sendable, Equatable, Hashable {
    case info
    case low
    case medium
    case high
    case critical

    public var label: String {
        switch self {
        case .info: "提示"
        case .low: "低风险"
        case .medium: "中风险"
        case .high: "高风险"
        case .critical: "阻断"
        }
    }

    public var rank: Int {
        switch self {
        case .info: 0
        case .low: 1
        case .medium: 2
        case .high: 3
        case .critical: 4
        }
    }
}

public enum CollisionStateWire: String, Codable, Sendable, Equatable, Hashable {
    case open
    case monitoring
    case coordinating
    case resolving
    case resolved
    case intentional
    case blocked
}

public enum DeliveryQueueStateWire: String, Codable, Sendable, Equatable, Hashable {
    case queued
    case rebasing
    case conflicted
    case mediating
    case verifying
    case needsReapproval = "needs_reapproval"
    case readyToLand = "ready_to_land"
    case applying
    case delivered
    case failed
    case cancelled

    public var label: String {
        switch self {
        case .queued: "排队中"
        case .rebasing: "重放中"
        case .conflicted: "存在冲突"
        case .mediating: "调解中"
        case .verifying: "复测中"
        case .needsReapproval: "待二次批准"
        case .readyToLand: "待落盘"
        case .applying: "正在合入"
        case .delivered: "已交付"
        case .failed: "失败"
        case .cancelled: "已取消"
        }
    }
}

public enum ReplayKindWire: String, Codable, Sendable, Equatable, Hashable {
    case fastForward = "fast_forward"
    case cleanReplay = "clean_replay"
    case aiMediated = "ai_mediated"
    case manualMediated = "manual_mediated"

    public var label: String {
        switch self {
        case .fastForward: "快进合入"
        case .cleanReplay: "零冲突重放"
        case .aiMediated: "AI 调解"
        case .manualMediated: "人工调解"
        }
    }
}

public struct BaseHunkWire: Codable, Equatable, Sendable, Hashable {
    public let start: UInt32
    public let len: UInt32
}

public struct CoordDaemonStatusWire: Codable, Equatable, Sendable {
    public let state: String
    public let pid: UInt32?
    public let startedAt: UInt64?
    public let endedAt: UInt64?
    public let error: String?
    public let log: String

    enum CodingKeys: String, CodingKey {
        case state, pid, error, log
        case startedAt = "started_at"
        case endedAt = "ended_at"
    }
}

public struct CoordProjectMetaWire: Codable, Equatable, Sendable {
    public let projectID: String
    public let commonDir: String
    public let defaultApprovalPolicy: ApprovalPolicyWire
    public let maxConcurrentRuns: UInt32
    public let defaultTicketWakeStage: TicketWakeStageWire
    public let defaultTriageMode: TriageModeWire
    public let createdAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case projectID = "project_id"
        case commonDir = "common_dir"
        case defaultApprovalPolicy = "default_approval_policy"
        case maxConcurrentRuns = "max_concurrent_runs"
        case defaultTicketWakeStage = "default_ticket_wake_stage"
        case defaultTriageMode = "default_triage_mode"
        case createdAtMs = "created_at_ms"
    }
}

public struct CoordRunRecordWire: Codable, Equatable, Identifiable, Sendable {
    public var id: String { runUUID }
    public let runUUID: String
    public let sourceTicketID: Int64?
    public let dbPath: String
    public let projectRoot: String
    public let baseOID: String
    public let targetRef: String?
    public let requestSummary: String
    public let relationMode: RunRelationModeWire
    public let alternativeGroup: String?
    public let runStatus: String
    public let candidateTaskID: Int64?
    public let candidateOID: String?
    public let candidateRevision: Int64?
    public let lastObservedMs: Int64
    public let createdAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case runUUID = "run_uuid"
        case sourceTicketID = "source_ticket_id"
        case dbPath = "db_path"
        case projectRoot = "project_root"
        case baseOID = "base_oid"
        case targetRef = "target_ref"
        case requestSummary = "request_summary"
        case relationMode = "relation_mode"
        case alternativeGroup = "alternative_group"
        case runStatus = "run_status"
        case candidateTaskID = "candidate_task_id"
        case candidateOID = "candidate_oid"
        case candidateRevision = "candidate_revision"
        case lastObservedMs = "last_observed_ms"
        case createdAtMs = "created_at_ms"
    }
}

public struct CoordCollisionParticipantWire: Codable, Equatable, Identifiable, Sendable {
    public var id: String { "\(runUUID):\(taskID):\(attempt)" }
    public let runUUID: String
    public let taskID: Int64
    public let attempt: UInt32
    public let agent: String
    public let status: String
    public let touch: CollisionTaskWire.Touch
    public let baseHunks: [BaseHunkWire]

    enum CodingKeys: String, CodingKey {
        case runUUID = "run_uuid"
        case taskID = "task_id"
        case attempt, agent, status, touch
        case baseHunks = "base_hunks"
    }
}

public struct CoordCollisionRecordWire: Codable, Equatable, Identifiable, Sendable {
    public var id: String { collisionID }
    public let collisionID: String
    public let scope: CollisionScopeWire
    public let detectionLevel: DetectionLevelWire
    public let severity: CoordSeverityWire
    public let state: CollisionStateWire
    public let path: String
    public let symbol: String?
    public let participants: [CoordCollisionParticipantWire]
    public let mergeTreeConflict: Bool
    public let firstSeenMs: Int64
    public let updatedAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case collisionID = "collision_id"
        case scope
        case detectionLevel = "detection_level"
        case severity, state, path, symbol, participants
        case mergeTreeConflict = "merge_tree_conflict"
        case firstSeenMs = "first_seen_ms"
        case updatedAtMs = "updated_at_ms"
    }
}

public struct CoordDeliveryAttemptWire: Codable, Equatable, Identifiable, Sendable {
    public var id: String { "\(entryID):\(attempt)" }
    public let entryID: Int64
    public let attempt: UInt32
    public let expectedTargetOID: String
    public let worktreePath: String?
    public let pinnedRef: String?
    public let replayKind: ReplayKindWire
    public let candidateOID: String?
    public let resolverAgent: String?
    public let conflictedPaths: [String]
    public let remergeDiffExcerpt: String?
    public let remergeDiffTruncated: Bool
    public let checkStatus: String
    public let checkLogPath: String?
    public let reapprovedAtMs: Int64?
    public let startedAtMs: Int64
    public let endedAtMs: Int64?

    enum CodingKeys: String, CodingKey {
        case entryID = "entry_id"
        case attempt
        case expectedTargetOID = "expected_target_oid"
        case worktreePath = "worktree_path"
        case pinnedRef = "pinned_ref"
        case replayKind = "replay_kind"
        case candidateOID = "candidate_oid"
        case resolverAgent = "resolver_agent"
        case conflictedPaths = "conflicted_paths"
        case remergeDiffExcerpt = "remerge_diff_excerpt"
        case remergeDiffTruncated = "remerge_diff_truncated"
        case checkStatus = "check_status"
        case checkLogPath = "check_log_path"
        case reapprovedAtMs = "reapproved_at_ms"
        case startedAtMs = "started_at_ms"
        case endedAtMs = "ended_at_ms"
    }
}

public struct CoordDeliveryEntryWire: Codable, Equatable, Identifiable, Sendable {
    public var id: Int64 { entryID }
    public let entryID: Int64
    public let targetRef: String
    public let position: Int64
    public let runUUID: String
    public let sourceTaskID: Int64
    public let sourceCommitOID: String
    public let sourceReviewRevision: Int64
    public let deliveryMode: String
    public let squashMessage: String?
    public let approvalPolicy: ApprovalPolicyWire
    public let approvedToQueueAtMs: Int64?
    public let state: DeliveryQueueStateWire
    public let activeAttempt: UInt32
    public let paused: Bool
    public let lastError: String?
    public let attempts: [CoordDeliveryAttemptWire]
    public let createdAtMs: Int64
    public let updatedAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case entryID = "entry_id"
        case targetRef = "target_ref"
        case position
        case runUUID = "run_uuid"
        case sourceTaskID = "source_task_id"
        case sourceCommitOID = "source_commit_oid"
        case sourceReviewRevision = "source_review_revision"
        case deliveryMode = "delivery_mode"
        case squashMessage = "squash_message"
        case approvalPolicy = "approval_policy"
        case approvedToQueueAtMs = "approved_to_queue_at_ms"
        case state
        case activeAttempt = "active_attempt"
        case paused
        case lastError = "last_error"
        case attempts
        case createdAtMs = "created_at_ms"
        case updatedAtMs = "updated_at_ms"
    }

    public var shortTargetBranch: String {
        targetRef.hasPrefix("refs/heads/")
            ? String(targetRef.dropFirst("refs/heads/".count))
            : targetRef
    }
}

public struct CoordTicketDepWire: Codable, Equatable, Sendable {
    public let ticketID: Int64
    public let dependsOnKind: String
    public let dependsOnID: String
    public let depReason: String
    public let triggerStage: String
    public let state: String
    public let resolvedOID: String?

    enum CodingKeys: String, CodingKey {
        case ticketID = "ticket_id"
        case dependsOnKind = "depends_on_kind"
        case dependsOnID = "depends_on_id"
        case depReason = "dep_reason"
        case triggerStage = "trigger_stage"
        case state
        case resolvedOID = "resolved_oid"
    }
}

public struct CoordTicketRecordWire: Codable, Equatable, Identifiable, Sendable {
    public var id: Int64 { ticketID }
    public let ticketID: Int64
    public let title: String
    public let request: String
    public let targetRef: String?
    public let explicitExpectedPaths: [String]
    public let predictedExpectedPaths: [String]
    public let priority: TicketPriorityWire
    public let state: TicketStateWire
    public let boundRunUUID: String?
    public let deps: [CoordTicketDepWire]
    public let createdAtMs: Int64
    public let updatedAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case ticketID = "ticket_id"
        case title, request
        case targetRef = "target_ref"
        case explicitExpectedPaths = "explicit_expected_paths"
        case predictedExpectedPaths = "predicted_expected_paths"
        case priority, state
        case boundRunUUID = "bound_run_uuid"
        case deps
        case createdAtMs = "created_at_ms"
        case updatedAtMs = "updated_at_ms"
    }
}

public struct CoordStatusResponseWire: Codable, Equatable, Sendable {
    public let meta: CoordProjectMetaWire
    public let daemon: CoordDaemonStatusWire
    public let activeRuns: Int
    public let unlandedRuns: Int
    public let pendingTickets: Int
    public let openCollisions: Int
    public let highCollisions: Int
    public let queueDepth: Int
    public let runs: [CoordRunRecordWire]

    enum CodingKeys: String, CodingKey {
        case meta, daemon, runs
        case activeRuns = "active_runs"
        case unlandedRuns = "unlanded_runs"
        case pendingTickets = "pending_tickets"
        case openCollisions = "open_collisions"
        case highCollisions = "high_collisions"
        case queueDepth = "queue_depth"
    }
}

public struct CoordCollisionsResponseWire: Codable, Equatable, Sendable {
    public let projectID: String
    public let checkedAt: String
    public let collisions: [CoordCollisionRecordWire]
    public let scannedRuns: [String]
    public let unreadableRuns: [String]

    enum CodingKeys: String, CodingKey {
        case projectID = "project_id"
        case checkedAt = "checked_at"
        case collisions
        case scannedRuns = "scanned_runs"
        case unreadableRuns = "unreadable_runs"
    }
}

public struct CoordQueueResponseWire: Codable, Equatable, Sendable {
    public let projectID: String
    public let targetRef: String?
    public let entries: [CoordDeliveryEntryWire]
    public let daemon: CoordDaemonStatusWire

    enum CodingKeys: String, CodingKey {
        case projectID = "project_id"
        case targetRef = "target_ref"
        case entries, daemon
    }
}

public struct CoordTickResponseWire: Codable, Equatable, Sendable {
    public let progressed: Bool
}

public struct TicketListResponseWire: Codable, Equatable, Sendable {
    public let tickets: [CoordTicketRecordWire]
}
