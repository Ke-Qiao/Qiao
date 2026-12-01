import Foundation

public struct ContextCapsuleWire: Codable, Hashable, Sendable {
    public var sourceAgent: String
    public var sourceSessionID: String
    public var sourceTitle: String
    public var distilledSummary: String
    public var decisions: [String]
    public var constraints: [String]
    public var referencedFiles: [String]
    public var openQuestions: [String]

    enum CodingKeys: String, CodingKey {
        case sourceAgent = "source_agent", sourceSessionID = "source_session_id", sourceTitle = "source_title"
        case distilledSummary = "distilled_summary", referencedFiles = "referenced_files", openQuestions = "open_questions"
        case decisions, constraints
    }

    public init(sourceAgent: String, sourceSessionID: String, sourceTitle: String, distilledSummary: String,
                decisions: [String] = [], constraints: [String] = [], referencedFiles: [String] = [], openQuestions: [String] = []) {
        self.sourceAgent = sourceAgent
        self.sourceSessionID = sourceSessionID
        self.sourceTitle = sourceTitle
        self.distilledSummary = distilledSummary
        self.decisions = decisions
        self.constraints = constraints
        self.referencedFiles = referencedFiles
        self.openQuestions = openQuestions
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        sourceAgent = try c.decode(String.self, forKey: .sourceAgent)
        sourceSessionID = try c.decode(String.self, forKey: .sourceSessionID)
        sourceTitle = try c.decode(String.self, forKey: .sourceTitle)
        distilledSummary = try c.decode(String.self, forKey: .distilledSummary)
        func list(_ key: CodingKeys) throws -> [String] {
            try c.contains(key) ? c.decode([String].self, forKey: key) : []
        }
        decisions = try list(.decisions)
        constraints = try list(.constraints)
        referencedFiles = try list(.referencedFiles)
        openQuestions = try list(.openQuestions)
    }

    var legacyPrompt: String {
        var lines = ["Context Capsule", sourceTitle, "Source: \(sourceAgent) / \(sourceSessionID)", distilledSummary]
        for (heading, values) in [("Decisions", decisions), ("Constraints", constraints),
                                  ("Referenced files", referencedFiles), ("Open questions", openQuestions)] where !values.isEmpty {
            lines += [heading] + values.map { "- " + $0 }
        }
        return SessionDistiller.redact(lines.joined(separator: "\n"))
    }
}

public struct PlaybookReadWire: Codable, Sendable {
    public let path: String
    public let markdown: String?
}

public struct PlaybookDistillWire: Codable, Sendable {
    public let path: String
    public let markdown: String
    public let candidates: [String]
    public let omittedCandidates: Int
    public let scannedRuns: Int
    public let skipped: Int
    public let truncated: Bool
    public let written: Bool

    enum CodingKeys: String, CodingKey {
        case path, markdown, candidates, skipped, truncated, written
        case omittedCandidates = "omitted_candidates", scannedRuns = "scanned_runs"
    }
}

public struct TimelineWire: Codable, Sendable, Equatable {
    public let runStartedAt: String?
    public let runEndedAt: String?
    public let totalDurationMs: UInt64
    public let criticalPathTaskIDs: [Int64]
    public let bottleneckTaskID: Int64?
    public let spans: [TimelineSpanWire]

    enum CodingKeys: String, CodingKey {
        case runStartedAt = "run_started_at", runEndedAt = "run_ended_at", totalDurationMs = "total_duration_ms"
        case criticalPathTaskIDs = "critical_path_task_ids", bottleneckTaskID = "bottleneck_task_id", spans
    }
}

public struct TimelineSpanWire: Codable, Sendable, Equatable, Identifiable {
    public struct ID: Hashable, Sendable {
        public let taskID: Int64
        public let attempt: UInt32
    }

    public var id: ID { ID(taskID: taskID, attempt: attempt) }
    public let taskID: Int64
    public let nodeSlug: String
    public let agent: String
    public let attempt: UInt32
    public let model: String?
    public let reasoningEffort: String?
    public let status: String
    public let queuedAt: String?
    public let startedAt: String?
    public let endedAt: String?
    public let waitMs: UInt64
    public let activeMs: UInt64
    public let inputTokens: UInt64?
    public let outputTokens: UInt64?
    public let activityCount: Int

    enum CodingKeys: String, CodingKey {
        case agent, attempt, model, status
        case taskID = "task_id", nodeSlug = "node_slug", reasoningEffort = "reasoning_effort"
        case queuedAt = "queued_at", startedAt = "started_at", endedAt = "ended_at"
        case waitMs = "wait_ms", activeMs = "active_ms"
        case inputTokens = "input_tokens", outputTokens = "output_tokens", activityCount = "activity_count"
    }
}

public struct ROIAnalyticsWire: Codable, Sendable {
    public let project: String
    public let library: String
    public let summary: Summary
    public let groups: [Group]
    public let skipped: Int
    public let truncated: Bool

    public struct Summary: Codable, Sendable {
        public let totalRuns: Int
        public let approvedRuns: Int
        public let failedRuns: Int
        public let totalRevisions: UInt64

        enum CodingKeys: String, CodingKey {
            case totalRuns = "total_runs", approvedRuns = "approved_runs", failedRuns = "failed_runs", totalRevisions = "total_revisions"
        }
    }

    public struct Group: Codable, Sendable, Identifiable {
        public struct ID: Hashable, Sendable {
            public let agent: String
            public let model: String?
            public let reasoningEffort: String?
        }

        public var id: ID { ID(agent: agent, model: model, reasoningEffort: reasoningEffort) }
        public let agent: String
        public let model: String?
        public let reasoningEffort: String?
        public let attempts: UInt64
        public let completedAttempts: UInt64
        public let failedAttempts: UInt64
        public let firstPassRate: Double
        public let avgRevisionsPerTask: Double
        public let medianActiveMs: UInt64
        public let totalInputTokens: UInt64
        public let totalOutputTokens: UInt64
        public let cacheReadTokens: UInt64
        public let approvedRuns: UInt64

        enum CodingKeys: String, CodingKey {
            case agent, model, attempts, reasoningEffort = "reasoning_effort"
            case completedAttempts = "completed_attempts", failedAttempts = "failed_attempts", firstPassRate = "first_pass_rate"
            case avgRevisionsPerTask = "avg_revisions_per_task", medianActiveMs = "median_active_ms"
            case totalInputTokens = "total_input_tokens", totalOutputTokens = "total_output_tokens"
            case cacheReadTokens = "cache_read_tokens", approvedRuns = "approved_runs"
        }
    }
}

public struct QiaoRunExportWire: Codable, Sendable {
    public let format: String
    public let sha256: String
    public let path: String
    public let bytes: UInt64
}

/// Portable snapshots contain only the fields preserved by the exporter.
public struct QiaoRunBundleWire: Codable, Sendable, Identifiable {
    public var id: String { sha256 }
    public let format: String
    public let sha256: String
    public let payload: Payload

    public struct Payload: Codable, Sendable {
        public let metadata: Metadata
        public let snapshot: Snapshot
        public let timeline: TimelineWire
        public let usage: RunUsageWire
        public let events: [RunEventWire]
        public let reviews: [Review]
        public let approval: ApprovalWire?
    }

    public struct Metadata: Codable, Sendable {
        public let runUUID: String?
        public let createdAt: String?
        public let requestSummary: String?
        public let project: String?
        public let base: String?
        public let branch: String?

        enum CodingKeys: String, CodingKey {
            case runUUID = "run_uuid", createdAt = "created_at", requestSummary = "request_summary", project, base, branch
        }
    }

    public struct Snapshot: Codable, Sendable {
        public let tasks: [ReplayTask]
        public let edges: [EdgeWire]
        public let status: String
        public let cursor: Int64
        public let activeReviewRevision: Int64?
        public let activeReviewTaskID: Int64?

        enum CodingKeys: String, CodingKey {
            case tasks, edges, status, cursor, activeReviewRevision = "active_review_revision", activeReviewTaskID = "active_review_task_id"
        }
    }

    public struct ReplayTask: Codable, Sendable, Identifiable {
        public let id: Int64
        public let nodeSlug: String?
        public let agent: String
        public let role: String?
        public let status: String
        public let instruction: String
        public let result: String?

        enum CodingKeys: String, CodingKey {
            case id, nodeSlug = "node_slug", agent, role, status, instruction, result
        }
    }

    public struct Review: Codable, Sendable {
        public let taskID: Int64
        public let attempt: UInt32
        public let commit: String?
        public let diff: String?
        public let omittedFiles: Int
        public let checkLog: String?
        public let logTruncated: Bool
        public let unavailable: [String]

        enum CodingKeys: String, CodingKey {
            case taskID = "task_id", attempt, commit, diff, omittedFiles = "omitted_files"
            case checkLog = "check_log", logTruncated = "log_truncated", unavailable
        }
    }
}
