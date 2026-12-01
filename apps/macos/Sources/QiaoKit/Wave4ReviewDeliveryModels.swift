import Foundation

public struct PreviewGateOptions: Codable, Hashable, Sendable {
    public var snapshotCommand: [String]?
    public var snapshotDir: String?
    public var previewCommand: [String]?

    public init(snapshotCommand: [String]? = nil, snapshotDir: String? = nil, previewCommand: [String]? = nil) {
        self.snapshotCommand = snapshotCommand?.isEmpty == false ? snapshotCommand : nil
        self.snapshotDir = snapshotDir
        self.previewCommand = previewCommand?.isEmpty == false ? previewCommand : nil
    }

    enum CodingKeys: String, CodingKey {
        case snapshotCommand = "snapshot_command", snapshotDir = "snapshot_dir", previewCommand = "preview_command"
    }
}

public struct DiffAttributionWire: Codable, Sendable, Equatable {
    public let taskID: Int64
    public let commit: String
    public let files: [File]

    enum CodingKeys: String, CodingKey { case taskID = "task_id", commit, files }

    public struct File: Codable, Sendable, Equatable {
        public let path: String
        public let owners: [Owner]
        public let hunks: [Hunk]
    }

    public struct Owner: Codable, Sendable, Equatable, Identifiable {
        public let taskID: Int64
        public let nodeSlug: String
        public let agent: String
        public let attempt: UInt32
        public var id: Int64 { taskID }

        enum CodingKeys: String, CodingKey { case taskID = "task_id", nodeSlug = "node_slug", agent, attempt }
    }

    public struct Hunk: Codable, Sendable, Equatable {
        public let newStart, newCount: UInt32
        public let attributedTaskID: Int64?
        public let attributedAgent: String?
        public let ambiguous: Bool

        enum CodingKeys: String, CodingKey {
            case newStart = "new_start", newCount = "new_count", ambiguous
            case attributedTaskID = "attributed_task_id", attributedAgent = "attributed_agent"
        }

        public var lines: ClosedRange<Int> {
            let first = max(1, Int(newStart))
            return first...(first + max(1, Int(newCount)) - 1)
        }
    }
}

public struct InlineDiffCommentWire: Codable, Sendable, Equatable {
    public let file: String
    public let lineStart, lineEnd: UInt32
    public let body: String
    public let overrideTaskID: Int64?

    public init(file: String, lineStart: UInt32, lineEnd: UInt32, body: String, overrideTaskID: Int64? = nil) {
        self.file = file
        self.lineStart = lineStart
        self.lineEnd = lineEnd
        self.body = body
        self.overrideTaskID = overrideTaskID
    }

    enum CodingKeys: String, CodingKey {
        case file, body, lineStart = "line_start", lineEnd = "line_end", overrideTaskID = "override_task_id"
    }
}

public struct ReviseCommentsWire: Codable, Sendable, Equatable {
    public let revisedTasks: [RevisedTask]
    enum CodingKeys: String, CodingKey { case revisedTasks = "revised_tasks" }

    public struct RevisedTask: Codable, Sendable, Equatable {
        public let taskID: Int64
        public let newAttempt: UInt32
        public let commentCount: Int
        enum CodingKeys: String, CodingKey { case taskID = "task_id", newAttempt = "new_attempt", commentCount = "comment_count" }
    }
}

public struct PreviewArtifactsWire: Codable, Sendable, Equatable {
    public let pairs: [Pair]

    public struct Pair: Codable, Sendable, Hashable, Identifiable {
        public enum Status: String, Codable, Sendable { case added, removed, changed, unchanged }
        public let name: String
        public let status: Status
        public let changed: Bool
        public let baselinePath, candidatePath: String?
        public let baselineSHA256, candidateSHA256: String?
        public let baselineWidth, baselineHeight, candidateWidth, candidateHeight: UInt32?
        public var id: String { name }

        enum CodingKeys: String, CodingKey {
            case name, status, changed
            case baselinePath = "baseline_path", candidatePath = "candidate_path"
            case baselineSHA256 = "baseline_sha256", candidateSHA256 = "candidate_sha256"
            case baselineWidth = "baseline_width", baselineHeight = "baseline_height"
            case candidateWidth = "candidate_width", candidateHeight = "candidate_height"
        }
    }
}

public struct DeliveryStatusWire: Codable, Sendable, Equatable {
    public let headDiverged: Bool
    public let currentHead: String
    public let behindCommits: UInt32
    public let canFastForward, worktreeClean: Bool

    enum CodingKeys: String, CodingKey {
        case headDiverged = "head_diverged", currentHead = "current_head", behindCommits = "behind_commits"
        case canFastForward = "can_fast_forward", worktreeClean = "worktree_clean"
    }
}

public struct RebaseVerifyWire: Codable, Sendable, Equatable {
    public let taskID: Int64
    public let attempt: UInt32
    public let base, commit: String
    public let reviewRevision: Int64
    enum CodingKeys: String, CodingKey { case taskID = "task_id", attempt, base, commit, reviewRevision = "review_revision" }
}

public struct PRDraftWire: Codable, Sendable, Equatable {
    public let taskID: Int64
    public let commit: String
    public let reviewRevision: Int64
    public let title, body, checkLogSHA256: String

    enum CodingKeys: String, CodingKey {
        case taskID = "task_id", commit, reviewRevision = "review_revision", title, body, checkLogSHA256 = "check_log_sha256"
    }
}

public struct CreatePRWire: Codable, Sendable, Equatable {
    public let draft: PRDraftWire
    public let commands: [[String]]
    public let recoveryCommand: [String]
    public let mode, targetBranch: String
    public let dryRun: Bool
    public let url: String?

    enum CodingKeys: String, CodingKey {
        case commands, recoveryCommand = "recovery_command", mode, targetBranch = "target_branch", dryRun = "dry_run", url
    }

    // Rust extends the draft object with delivery fields at the same JSON level.
    public init(from decoder: any Decoder) throws {
        draft = try PRDraftWire(from: decoder)
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        commands = try fields.decode([[String]].self, forKey: .commands)
        recoveryCommand = try fields.decode([String].self, forKey: .recoveryCommand)
        mode = try fields.decode(String.self, forKey: .mode)
        targetBranch = try fields.decode(String.self, forKey: .targetBranch)
        dryRun = try fields.decode(Bool.self, forKey: .dryRun)
        url = try fields.decodeIfPresent(String.self, forKey: .url)
    }

    public func encode(to encoder: any Encoder) throws {
        try draft.encode(to: encoder)
        var fields = encoder.container(keyedBy: CodingKeys.self)
        try fields.encode(commands, forKey: .commands)
        try fields.encode(recoveryCommand, forKey: .recoveryCommand)
        try fields.encode(mode, forKey: .mode)
        try fields.encode(targetBranch, forKey: .targetBranch)
        try fields.encode(dryRun, forKey: .dryRun)
        try fields.encodeIfPresent(url, forKey: .url)
    }
}

struct ReviseCommentsRequest: Encodable, Sendable {
    let op = "revise_comments"
    let integrationTask: Int64
    let comments: [InlineDiffCommentWire]
    let model, reasoningEffort: String?
    enum CodingKeys: String, CodingKey {
        case op, integrationTask = "integration_task", comments, model, reasoningEffort = "reasoning_effort"
    }
}

struct PreviewArtifactsRequest: Encodable, Sendable {
    let op = "preview_artifacts"
    let task: Int64
    let attempt: UInt32?
}

struct ReviewDeliveryRequest: Encodable, Sendable {
    let op: String
    let project: String
    let task: Int64
    var expect: String?
    var reviewRevision: Int64?
    var onto, title, targetBranch, baseBranch: String?
    var push, dryRun: Bool?

    enum CodingKeys: String, CodingKey {
        case op, project, task, expect, reviewRevision = "review_revision", onto, title
        case targetBranch = "target_branch", baseBranch = "base_branch", push, dryRun = "dry_run"
    }
}

/// Task numbers are local to a run. A review revision identifies the evidence the operator saw.
public struct ReviewCandidate: Hashable, Identifiable, Sendable {
    public let runID: UUID
    public let taskID: Int64
    public let commit: String
    public let reviewRevision: Int64
    public let branch: String
    public var id: Self { self }

    @MainActor public init?(store: WorkbenchStore, review: ReviewWire?) {
        guard let review, review.reviewGatePassed != false, let runID = store.selectedRunID, let snapshot = store.snapshot,
              snapshot.approvalTask(events: store.events)?.id == review.taskID,
              let revision = review.reviewRevision, revision > 0,
              revision == snapshot.activeReviewRevision, !review.commit.isEmpty else { return nil }
        self.runID = runID
        taskID = review.taskID
        commit = review.commit
        reviewRevision = revision
        branch = snapshot.project?.displayBranch ?? "目标分支"
    }

    @MainActor public func isCurrent(in store: WorkbenchStore) -> Bool {
        self == ReviewCandidate(store: store, review: store.taskReviews[taskID])
    }

    /// A branch approval remains pinned while the operator finishes the remote PR step.
    @MainActor public init?(approvedBranchIn store: WorkbenchStore) {
        guard let runID = store.selectedRunID, let snapshot = store.snapshot, let approval = snapshot.approval,
              approval.mode == "branch", approval.targetBranch != nil, let revision = approval.reviewRevision,
              revision > 0, !approval.commit.isEmpty else { return nil }
        self.runID = runID
        taskID = approval.taskID
        commit = approval.commit
        reviewRevision = revision
        branch = snapshot.project?.displayBranch ?? "目标分支"
    }

    func matches(_ draft: PRDraftWire) -> Bool {
        taskID == draft.taskID && commit == draft.commit && reviewRevision == draft.reviewRevision
    }
}
