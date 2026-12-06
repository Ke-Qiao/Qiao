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

    public var label: String {
        switch self {
        case .independent: "独立并行"
        case .dependent: "串行依赖"
        case .alternative: "备选方案"
        }
    }
}

public enum TriageTierWire: String, Codable, Sendable, Equatable, Hashable {
    case rules
    case ai
    case manual

    public var label: String {
        switch self {
        case .rules: "规则"
        case .ai: "AI 研判"
        case .manual: "人工裁决"
        }
    }
}

public enum TriageDecisionWire: String, Codable, Sendable, Equatable, Hashable {
    case parallelNow = "parallel_now"
    case deferAfter = "defer_after"
    case stackOnCandidate = "stack_on_candidate"
    case amendOrMerge = "amend_or_merge"
    case holdForTriage = "hold_for_triage"

    public var label: String {
        switch self {
        case .parallelNow: "立即并行"
        case .deferAfter: "等待前置交付"
        case .stackOnCandidate: "候选堆叠"
        case .amendOrMerge: "建议合并/修订"
        case .holdForTriage: "待人工裁决"
        }
    }
}

public enum TicketResolveActionWire: String, Codable, Sendable, Equatable, Hashable {
    case parallel
    case wait
    case stack
    case merge
    case alternative
    case split
    case cancel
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
    public let triageTier: TriageTierWire?
    public let triageDecision: TriageDecisionWire?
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
        case priority
        case triageTier = "triage_tier"
        case triageDecision = "triage_decision"
        case state
        case boundRunUUID = "bound_run_uuid"
        case deps
        case createdAtMs = "created_at_ms"
        case updatedAtMs = "updated_at_ms"
    }
}

public struct CoordRunDepWire: Codable, Equatable, Identifiable, Sendable {
    public var id: String { "\(childRunUUID)->\(parentRunUUID)" }
    public let childRunUUID: String
    public let parentRunUUID: String
    public let depMode: String
    public let pinnedParentOID: String?
    public let stale: Bool
    public let createdAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case childRunUUID = "child_run_uuid"
        case parentRunUUID = "parent_run_uuid"
        case depMode = "dep_mode"
        case pinnedParentOID = "pinned_parent_oid"
        case stale
        case createdAtMs = "created_at_ms"
    }
}

public enum CoordRequestDeliveryModeWire: String, Codable, Sendable, Equatable, Hashable {
    case sidecarAdvisory = "sidecar_advisory"
    case mcpStructured = "mcp_structured"
    case boundaryHandoff = "boundary_handoff"

    public var label: String {
        switch self {
        case .sidecarAdvisory: "原生侧车建议"
        case .mcpStructured: "MCP 结构化请求"
        case .boundaryHandoff: "边界交接"
        }
    }
}

public enum CoordRequestStatusWire: String, Codable, Sendable, Equatable, Hashable {
    case pending
    case delivered
    case accepted
    case cannotAvoid = "cannot_avoid"
    case timedOut = "timed_out"
    case superseded

    public var label: String {
        switch self {
        case .pending: "等待响应"
        case .delivered: "已投递"
        case .accepted: "已采纳避让"
        case .cannotAvoid: "无法避让"
        case .timedOut: "已超时"
        case .superseded: "已延期/替代"
        }
    }
}

public struct CoordRequestRecordWire: Codable, Equatable, Identifiable, Sendable {
    public var id: String { requestID }
    public let requestID: String
    public let collisionID: String
    public let targetRunUUID: String
    public let targetTaskID: Int64
    public let targetAttempt: UInt32
    public let deliveryMode: CoordRequestDeliveryModeWire
    public let requestKind: String
    public let status: CoordRequestStatusWire
    public let createdAtMs: Int64
    public let expiresAtMs: Int64?
    public let updatedAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case requestID = "request_id"
        case collisionID = "collision_id"
        case targetRunUUID = "target_run_uuid"
        case targetTaskID = "target_task_id"
        case targetAttempt = "target_attempt"
        case deliveryMode = "delivery_mode"
        case requestKind = "request_kind"
        case status
        case createdAtMs = "created_at_ms"
        case expiresAtMs = "expires_at_ms"
        case updatedAtMs = "updated_at_ms"
    }
}

public struct PreviewInputItemWire: Codable, Equatable, Sendable {
    public let runUUID: String
    public let treeOID: String
    public let isFinal: Bool

    enum CodingKeys: String, CodingKey {
        case runUUID = "run_uuid"
        case treeOID = "tree_oid"
        case isFinal = "is_final"
    }
}

public struct CoordPreviewResponseWire: Codable, Equatable, Sendable {
    public let projectID: String
    public let targetRef: String?
    public let targetTipOID: String
    public let mergeStatus: String
    public let mergedTreeOID: String?
    public let conflictedPaths: [String]
    public let inputs: [PreviewInputItemWire]
    public let verifyStatus: String?
    public let verifyLogPath: String?
    public let verifyError: String?

    enum CodingKeys: String, CodingKey {
        case projectID = "project_id"
        case targetRef = "target_ref"
        case targetTipOID = "target_tip_oid"
        case mergeStatus = "merge_status"
        case mergedTreeOID = "merged_tree_oid"
        case conflictedPaths = "conflicted_paths"
        case inputs
        case verifyStatus = "verify_status"
        case verifyLogPath = "verify_log_path"
        case verifyError = "verify_error"
    }
}

public enum CoordLeaseStateWire: String, Codable, Sendable, Equatable, Hashable {
    case active
    case releasedUnlanded = "released_unlanded"
    case free

    public var label: String {
        switch self {
        case .active: "独占持有中"
        case .releasedUnlanded: "待落盘锁定"
        case .free: "已释放"
        }
    }
}

public struct CoordLeaseRecordWire: Codable, Equatable, Identifiable, Sendable {
    public var id: String { resourceKey }
    public let resourceKey: String
    public let holderRunUUID: String?
    public let holderTaskID: Int64?
    public let holderAttempt: UInt32?
    public let fenceToken: Int64
    public let state: CoordLeaseStateWire
    public let expiresAtMs: Int64?
    public let associatedGlobs: [String]
    public let updatedAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case resourceKey = "resource_key"
        case holderRunUUID = "holder_run_uuid"
        case holderTaskID = "holder_task_id"
        case holderAttempt = "holder_attempt"
        case fenceToken = "fence_token"
        case state
        case expiresAtMs = "expires_at_ms"
        case associatedGlobs = "associated_globs"
        case updatedAtMs = "updated_at_ms"
    }
}

public struct CoordSemanticFindingWire: Codable, Equatable, Identifiable, Sendable {
    public var id: String { "\(severity):\(title)" }
    public let severity: String
    public let title: String
    public let detail: String
    public let files: [String]
    public let runs: [String]
}

public struct CoordSemanticReviewResponseWire: Codable, Equatable, Sendable {
    public let projectID: String
    public let targetRef: String?
    public let targetTipOID: String
    public let runs: [String]
    public let reviewerAgent: String?
    public let verdict: String
    public let summary: String
    public let findings: [CoordSemanticFindingWire]
    public let collisionID: String?

    enum CodingKeys: String, CodingKey {
        case projectID = "project_id"
        case targetRef = "target_ref"
        case targetTipOID = "target_tip_oid"
        case runs
        case reviewerAgent = "reviewer_agent"
        case verdict, summary, findings
        case collisionID = "collision_id"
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
    public let runDeps: [CoordRunDepWire]
    public let leases: [CoordLeaseRecordWire]

    enum CodingKeys: String, CodingKey {
        case meta, daemon, runs, leases
        case activeRuns = "active_runs"
        case unlandedRuns = "unlanded_runs"
        case pendingTickets = "pending_tickets"
        case openCollisions = "open_collisions"
        case highCollisions = "high_collisions"
        case queueDepth = "queue_depth"
        case runDeps = "run_deps"
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        meta = try c.decode(CoordProjectMetaWire.self, forKey: .meta)
        daemon = try c.decode(CoordDaemonStatusWire.self, forKey: .daemon)
        activeRuns = try c.decode(Int.self, forKey: .activeRuns)
        unlandedRuns = try c.decode(Int.self, forKey: .unlandedRuns)
        pendingTickets = try c.decode(Int.self, forKey: .pendingTickets)
        openCollisions = try c.decode(Int.self, forKey: .openCollisions)
        highCollisions = try c.decode(Int.self, forKey: .highCollisions)
        queueDepth = try c.decode(Int.self, forKey: .queueDepth)
        runs = try c.decode([CoordRunRecordWire].self, forKey: .runs)
        runDeps = try c.decodeIfPresent([CoordRunDepWire].self, forKey: .runDeps) ?? []
        leases = try c.decodeIfPresent([CoordLeaseRecordWire].self, forKey: .leases) ?? []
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

public struct BriefRunItemWire: Codable, Equatable, Identifiable, Sendable {
    public var id: String { runUUID }
    public let runUUID: String
    public let requestSummary: String
    public let runStatus: String
    public let relationMode: RunRelationModeWire
    public let targetRef: String?
    public let expectedPaths: [String]
    public let observedPaths: [String]
    public let lockedContracts: [String]

    enum CodingKeys: String, CodingKey {
        case runUUID = "run_uuid"
        case requestSummary = "request_summary"
        case runStatus = "run_status"
        case relationMode = "relation_mode"
        case targetRef = "target_ref"
        case expectedPaths = "expected_paths"
        case observedPaths = "observed_paths"
        case lockedContracts = "locked_contracts"
    }
}

public struct BriefTicketItemWire: Codable, Equatable, Identifiable, Sendable {
    public var id: Int64 { ticketID }
    public let ticketID: Int64
    public let title: String
    public let state: TicketStateWire
    public let priority: TicketPriorityWire
    public let expectedPaths: [String]
    public let waitingOn: [String]

    enum CodingKeys: String, CodingKey {
        case ticketID = "ticket_id"
        case title, state, priority
        case expectedPaths = "expected_paths"
        case waitingOn = "waiting_on"
    }
}

public struct CoordBriefResponseWire: Codable, Equatable, Sendable {
    public let projectID: String
    public let commonDir: String
    public let headOID: String
    public let headBranch: String?
    public let activeRuns: [BriefRunItemWire]
    public let unlandedRuns: [BriefRunItemWire]
    public let pendingTickets: [BriefTicketItemWire]
    public let openCollisions: Int
    public let markdown: String
    public let truncated: Bool

    enum CodingKeys: String, CodingKey {
        case projectID = "project_id"
        case commonDir = "common_dir"
        case headOID = "head_oid"
        case headBranch = "head_branch"
        case activeRuns = "active_runs"
        case unlandedRuns = "unlanded_runs"
        case pendingTickets = "pending_tickets"
        case openCollisions = "open_collisions"
        case markdown, truncated
    }
}

public struct TicketSubmitResponseWire: Codable, Equatable, Sendable {
    public let dryRun: Bool
    public let decision: TriageDecisionWire
    public let triageTier: TriageTierWire
    public let ticket: CoordTicketRecordWire?
    public let dispatchedRunUUID: String?
    public let dispatchedDBPath: String?

    enum CodingKeys: String, CodingKey {
        case dryRun = "dry_run"
        case decision
        case triageTier = "triage_tier"
        case ticket
        case dispatchedRunUUID = "dispatched_run_uuid"
        case dispatchedDBPath = "dispatched_db_path"
    }
}

public struct CoordExpandScopeResponseWire: Codable, Equatable, Sendable {
    public let taskID: Int64
    public let allowedPaths: [String]
    public let expandedPaths: [String]
    public let commit: String
    public let status: String

    enum CodingKeys: String, CodingKey {
        case taskID = "task_id"
        case allowedPaths = "allowed_paths"
        case expandedPaths = "expanded_paths"
        case commit, status
    }
}
