import Foundation

public enum ReviewSeverityWire: String, Codable, Sendable {
    case critical, major, minor
}

public struct AutoHealPolicyWire: Codable, Hashable, Sendable {
    public var maxRevisions: UInt32
    public var maxTokens: UInt64?
    public var onCheckFailure: Bool
    public var onReviewReject: Bool
    public var minSeverity: ReviewSeverityWire

    public init(maxRevisions: UInt32 = 0, maxTokens: UInt64? = nil, onCheckFailure: Bool = false,
                onReviewReject: Bool = false, minSeverity: ReviewSeverityWire = .major) {
        self.maxRevisions = maxRevisions
        self.maxTokens = maxTokens
        self.onCheckFailure = onCheckFailure
        self.onReviewReject = onReviewReject
        self.minSeverity = minSeverity
    }

    enum CodingKeys: String, CodingKey {
        case maxRevisions = "max_revisions"
        case maxTokens = "max_tokens"
        case onCheckFailure = "on_check_failure"
        case onReviewReject = "on_review_reject"
        case minSeverity = "min_severity"
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.pipelineFields(CodingKeys.self)
        maxRevisions = c.contains(.maxRevisions) ? try c.decode(UInt32.self, forKey: .maxRevisions) : 0
        maxTokens = try c.decodeIfPresent(UInt64.self, forKey: .maxTokens)
        onCheckFailure = c.contains(.onCheckFailure) ? try c.decode(Bool.self, forKey: .onCheckFailure) : false
        onReviewReject = c.contains(.onReviewReject) ? try c.decode(Bool.self, forKey: .onReviewReject) : false
        minSeverity = c.contains(.minSeverity) ? try c.decode(ReviewSeverityWire.self, forKey: .minSeverity) : .major
    }
}

public struct ReviewFindingWire: Codable, Equatable, Sendable {
    public let severity: ReviewSeverityWire
    public let file: String
    public let line: UInt32
    public let targetNode: String?
    public let comment: String

    enum CodingKeys: String, CodingKey {
        case severity, file, line, comment
        case targetNode = "target_node"
    }
}

/// One flattened record from `review_verdicts`, keyed by (task_id, attempt).
public struct ReviewVerdictWire: Codable, Equatable, Sendable {
    public enum Decision: String, Codable, Sendable {
        case approve
        case changesRequested = "changes_requested"
    }

    public let taskID: Int64
    public let attempt: UInt32
    public let verdict: Decision
    public let summary: String
    public let findings: [ReviewFindingWire]
    public let createdAt: String

    enum CodingKeys: String, CodingKey {
        case taskID = "task_id"
        case attempt, verdict, summary, findings
        case createdAt = "created_at"
    }
}

/// The backend records a row for each target of a round.
public struct HealRoundWire: Codable, Equatable, Sendable {
    public enum Trigger: String, Codable, Sendable {
        case checkFailure = "check_failure"
        case reviewReject = "review_reject"
    }

    public let round: UInt32
    public let triggerTaskID: Int64
    public let triggerAttempt: UInt32
    public let triggerKind: Trigger
    public let targetTaskID: Int64
    public let revisedAttempt: UInt32
    public let tokensUsedSnapshot: UInt64
    public let feedbackSummary: String
    public let createdAt: String

    enum CodingKeys: String, CodingKey {
        case round
        case triggerTaskID = "trigger_task_id"
        case triggerAttempt = "trigger_attempt"
        case triggerKind = "trigger_kind"
        case targetTaskID = "target_task_id"
        case revisedAttempt = "revised_attempt"
        case tokensUsedSnapshot = "tokens_used_snapshot"
        case feedbackSummary = "feedback_summary"
        case createdAt = "created_at"
    }
}

public struct HealStatusWire: Codable, Equatable, Sendable {
    public let policy: AutoHealPolicyWire?
    public let roundsUsed: UInt32
    public let tokensUsed: UInt64
    public let usageComplete: Bool
    public let budgetExhausted: Bool
    public let exhaustedReason: String?
    public let ledger: [HealRoundWire]

    public var isVisible: Bool { (policy?.maxRevisions ?? 0) > 0 || roundsUsed > 0 || budgetExhausted }

    enum CodingKeys: String, CodingKey {
        case policy, ledger
        case roundsUsed = "rounds_used"
        case tokensUsed = "tokens_used"
        case usageComplete = "usage_complete"
        case budgetExhausted = "budget_exhausted"
        case exhaustedReason = "exhausted_reason"
    }
}
