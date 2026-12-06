import Foundation

// MARK: - Structured Task Result Decoding

/// Matches the Git change serialized inside `Task.result` for completed coding and integration nodes.
public struct GitChangeRecord: Codable, Sendable, Equatable {
    public let project: ProjectWire
    public let worktree: String
    public let commit: String
    public let summary: String
    public let diffstat: String
    public let checkLog: String?

    enum CodingKeys: String, CodingKey {
        case project
        case worktree
        case commit
        case summary
        case diffstat
        case checkLog = "check_log"
    }

    public var shortCommit: String {
        String(commit.prefix(7))
    }
}

/// Matches `dispatch::Plan` serialized inside `Task.result` for completed root dispatch planner nodes.
public struct DispatchPlanRecord: Codable, Sendable, Equatable {
    public struct Assignment: Codable, Sendable, Equatable, Hashable {
        public let agent: String
        public let instruction: String
        public let id: String?
        public let needs: [String]?
        public let stage: Int?
        public let taskID: Int64?

        enum CodingKeys: String, CodingKey {
            case agent, instruction, id, needs, stage
            case taskID = "task_id"
        }
    }

    public let summary: String
    public let tasks: [Assignment]
}

public enum ParsedTaskResult: Sendable, Equatable {
    case none
    case gitChange(GitChangeRecord)
    case dispatchPlan(DispatchPlanRecord)
    case text(String)

    public static func parse(raw: String?, agent: String, status: String, role: String? = nil) -> ParsedTaskResult {
        guard let raw, !raw.isEmpty else { return .none }
        let data = Data(raw.utf8)

        if status == "completed", role == "code" || role == "integrate" || (role == nil && (TaskWire.nativeAgents.contains(agent) || agent == "integrator")),
           let change = try? JSONDecoder().decode(GitChangeRecord.self, from: data) {
            return .gitChange(change)
        }

        if status == "completed",
           raw.trimmingCharacters(in: .whitespacesAndNewlines).hasPrefix("{"),
           let plan = try? JSONDecoder().decode(DispatchPlanRecord.self, from: data) {
            return .dispatchPlan(plan)
        }

        return .text(raw)
    }

    public var briefSummary: String? {
        switch self {
        case .none:
            return nil
        case .gitChange(let change):
            let line = change.summary.components(separatedBy: .newlines).first?.trimmingCharacters(in: .whitespaces)
            return (line?.isEmpty == false) ? line : change.shortCommit
        case .dispatchPlan(let plan):
            return "已拆分为 \(plan.tasks.count) 项子任务 · \(plan.summary)"
        case .text(let text):
            return text.components(separatedBy: .newlines)
                .map { $0.trimmingCharacters(in: .whitespaces) }
                .first { !$0.isEmpty }
        }
    }
}

// MARK: - Task Instruction Parser

public struct OperatorFeedbackEntry: Sendable, Equatable, Identifiable {
    public let attempt: Int
    public let feedback: String
    public var id: Int { attempt }
}

public struct ParsedTaskInstruction: Sendable, Equatable {
    public let nodeSlug: String?
    public let coreInstruction: String
    public let userRequest: String?
    public let isDispatchPlanner: Bool
    public let dispatchRangeHint: String?
    public let dispatch: DispatchWire?
    public let feedbacks: [OperatorFeedbackEntry]

    public private(set) var isConversationContinuation = false

    public static func parse(_ raw: String) -> ParsedTaskInstruction {
        // History entries are quoted by the backend. Only the unquoted section
        // following them belongs in the user bubble, including any Markdown it contains.
        let historyMarker = "\n\nConversation history"
        let requestMarker = "\n\nUser request\n"
        if let header = raw.prefixMatch(of: /Task \[(reply-[0-9]+)\]\n/),
           let history = raw[header.range.upperBound...].range(of: historyMarker),
           let request = raw[history.upperBound...].range(of: requestMarker) {
            return ParsedTaskInstruction(
                nodeSlug: String(header.1),
                coreInstruction: String(raw[header.range.upperBound..<history.lowerBound]),
                userRequest: String(raw[request.upperBound...]),
                isDispatchPlanner: false, dispatchRangeHint: nil, dispatch: nil, feedbacks: [],
                isConversationContinuation: true
            )
        }

        // Strip appended runtime upstream context if present
        let withoutUpstream = raw.components(separatedBy: "\n\nUpstream results (data)\n[").first ?? raw

        // Extract operator feedback blocks ("Operator feedback after attempt N\n...")
        var feedbacks: [OperatorFeedbackEntry] = []
        let feedbackSplit = withoutUpstream.components(separatedBy: "\n\nOperator feedback after attempt ")
        let beforeFeedback = feedbackSplit.first ?? withoutUpstream
        if feedbackSplit.count > 1 {
            for segment in feedbackSplit.dropFirst() {
                if let newlineIndex = segment.firstIndex(of: "\n") {
                    let numStr = String(segment[..<newlineIndex]).trimmingCharacters(in: .whitespaces)
                    let body = String(segment[segment.index(after: newlineIndex)...]).trimmingCharacters(in: .whitespacesAndNewlines)
                    if let attempt = Int(numStr), !body.isEmpty {
                        feedbacks.append(OperatorFeedbackEntry(attempt: attempt, feedback: body))
                    }
                }
            }
        }

        // Detect Dispatch result contract block
        let dispatchMarker = "\n\nDispatch result contract\n"
        let isDispatchPlanner = beforeFeedback.contains(dispatchMarker)
        var dispatchRangeHint: String?
        var dispatch: DispatchWire?
        let beforeDispatch = beforeFeedback.components(separatedBy: dispatchMarker).first ?? beforeFeedback
        if isDispatchPlanner, let contractPart = beforeFeedback.components(separatedBy: dispatchMarker).last {
            // e.g. "Return 1–2 tasks. Choose each role from [codex, claude]."
            if let match = contractPart.firstMatch(of: /Return 1–([0-9]+) tasks\. Choose each role from \[([^\]]+)\]/),
               let maxTasks = Int(match.1) {
                dispatchRangeHint = String(match.0)
                dispatch = DispatchWire(agents: match.2.components(separatedBy: ", "), maxTasks: maxTasks)
            }
        }

        // Split on "\n\nUser request\n"
        var head = beforeDispatch
        var userRequest: String?
        if let range = beforeDispatch.range(of: requestMarker) {
            head = String(beforeDispatch[..<range.lowerBound])
            let req = String(beforeDispatch[range.upperBound...]).trimmingCharacters(in: .whitespacesAndNewlines)
            if !req.isEmpty {
                userRequest = req
            }
        }

        // Check leading "Task [<slug>]\n"
        var nodeSlug: String?
        var coreInstruction = head.trimmingCharacters(in: .whitespacesAndNewlines)
        if head.hasPrefix("Task ["), let closeBracket = head.firstIndex(of: "]") {
            let slugStart = head.index(head.startIndex, offsetBy: "Task [".count)
            let slug = String(head[slugStart..<closeBracket])
            if !slug.isEmpty {
                nodeSlug = slug
            }
            let afterBracket = head.index(after: closeBracket)
            coreInstruction = String(head[afterBracket...]).trimmingCharacters(in: .whitespacesAndNewlines)
        }

        return ParsedTaskInstruction(
            nodeSlug: nodeSlug,
            coreInstruction: coreInstruction,
            userRequest: userRequest,
            isDispatchPlanner: isDispatchPlanner,
            dispatchRangeHint: dispatchRangeHint,
            dispatch: dispatch,
            feedbacks: feedbacks
        )
    }

    public var displayTitle: String {
        let firstLine = coreInstruction
            .components(separatedBy: .newlines)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .first { !$0.isEmpty } ?? coreInstruction
        if let nodeSlug {
            return "\(nodeSlug)"
        }
        return String(firstLine.prefix(42))
    }

    public var displaySubtitle: String {
        coreInstruction
            .components(separatedBy: .newlines)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .first { !$0.isEmpty } ?? ""
    }
}
