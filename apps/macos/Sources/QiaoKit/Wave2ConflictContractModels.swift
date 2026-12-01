import Foundation

public struct OnConflictWire: Codable, Hashable, Sendable {
    public var agent: String
    public var maxAttempts: UInt32?
    public var model: String?
    public var reasoningEffort: String?

    public init(agent: String, maxAttempts: UInt32? = nil, model: String? = nil, reasoningEffort: String? = nil) {
        self.agent = agent
        self.maxAttempts = maxAttempts
        self.model = model
        self.reasoningEffort = reasoningEffort
    }

    enum CodingKeys: String, CodingKey {
        case agent, model
        case maxAttempts = "max_attempts"
        case reasoningEffort = "reasoning_effort"
    }

    public init(from decoder: any Decoder) throws {
        let fields = try decoder.pipelineFields(CodingKeys.self)
        agent = try fields.decode(String.self, forKey: .agent)
        maxAttempts = try fields.decodeIfPresent(UInt32.self, forKey: .maxAttempts)
        model = try fields.decodeIfPresent(String.self, forKey: .model)
        reasoningEffort = try fields.decodeIfPresent(String.self, forKey: .reasoningEffort)
    }
}

/// `review.conflict_resolution` has the same fields as `conflict_info`, plus any earlier merges in this candidate.
public struct ConflictInfoWire: Codable, Equatable, Sendable {
    public let taskID: Int64
    public let attempt: UInt32
    public let worktreePath: String
    public let baseCommit: String?
    public let oursCommit: String
    public let theirsCommit: String
    public let conflictedPaths: [String]
    public let resolutionCommit: String?
    public let resolutionDiffSummary: String?
    public let diffTruncated: Bool
    public let resolverAgent: String?
    public let status: String
    public let previous: [ConflictInfoWire]?

    enum CodingKeys: String, CodingKey {
        case attempt, status, previous
        case taskID = "task_id"
        case worktreePath = "worktree_path"
        case baseCommit = "base_commit"
        case oursCommit = "ours_commit"
        case theirsCommit = "theirs_commit"
        case conflictedPaths = "conflicted_paths"
        case resolutionCommit = "resolution_commit"
        case resolutionDiffSummary = "resolution_diff_summary"
        case diffTruncated = "diff_truncated"
        case resolverAgent = "resolver_agent"
    }
}

/// A failed integration review has a null candidate commit and no candidate diff.
struct FailedConflictReviewWire: Decodable, Sendable {
    let taskID: Int64
    let attempt: UInt32
    let conflictResolution: ConflictInfoWire?

    enum CodingKeys: String, CodingKey {
        case taskID = "task_id"
        case attempt
        case conflictResolution = "conflict_resolution"
    }
}

public struct ContractLockWire: Codable, Equatable, Sendable {
    public let contractTaskID: Int64
    public let attempt: UInt32
    public let commitOID: String
    public let lockedPaths: [String]
    public let redVerified: Bool
    public let redExitCode: Int32?
    public let active: Bool

    enum CodingKeys: String, CodingKey {
        case contractTaskID = "contract_task_id"
        case attempt, active
        case commitOID = "commit_oid"
        case lockedPaths = "locked_paths"
        case redVerified = "red_verified"
        case redExitCode = "red_exit_code"
    }
}

public struct ContractViolationWire: Codable, Equatable, Sendable {
    public let taskID: Int64
    public let attempt: UInt32
    public let commitOID: String
    public let contractTaskID: Int64
    public let contractAttempt: UInt32
    public let paths: [String]

    enum CodingKeys: String, CodingKey {
        case taskID = "task_id"
        case attempt, paths
        case commitOID = "commit_oid"
        case contractTaskID = "contract_task_id"
        case contractAttempt = "contract_attempt"
    }
}

public struct ContractLocksWire: Codable, Equatable, Sendable {
    public let locks: [ContractLockWire]
    public let violations: [ContractViolationWire]
}
