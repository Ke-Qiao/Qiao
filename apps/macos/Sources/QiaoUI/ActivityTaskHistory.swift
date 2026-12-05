import Foundation

import QiaoKit

struct ActivityDetail: Equatable {
    var summary: String?
    var commit: String?
    var stat: DiffStat?
    var testsPassed = false
    var isFailure = false
    var badge: String?

    var hasMetadata: Bool { commit != nil || stat != nil || testsPassed || badge != nil }
}

/// Events have no attempt ID. Match the ordered terminal events for a task to its
/// ordered attempt receipts only when every event of that status has a receipt.
struct ActivityTaskHistory {
    let task: TaskWire
    let needsAttemptHistory: Bool
    private let currentState: Int64?
    private let latestApproval: Int64?
    private var attemptsByEvent: [Int64: AttemptWire] = [:]
    private var feedbackByEvent: [Int64: OperatorFeedbackEntry] = [:]

    init(task: TaskWire, events: [RunEventWire], attempts: [AttemptWire], feedbacks: [OperatorFeedbackEntry]) {
        self.task = task
        let states = events.filter { ["task_created", "task_status", "snapshot", "review_requested"].contains($0.kind) }
        let current = states.last
        currentState = current?.status == task.status ? current?.seq : nil
        let outcomes = states.filter { ["completed", "failed"].contains($0.status) }
        let requests = events.filter { $0.kind == "review_requested" }
        latestApproval = events.last { $0.kind == "review_approved" }?.seq
        needsAttemptHistory = !requests.isEmpty || outcomes.contains { $0.seq != current?.seq }

        if requests.count == feedbacks.count {
            for (event, feedback) in zip(requests, feedbacks) {
                feedbackByEvent[event.seq] = feedback
            }
        }

        guard let latest = attempts.last, latest.status == task.status, latest.result == task.result else { return }
        for (status, events) in Dictionary(grouping: outcomes, by: \.status) {
            let matching = attempts.filter { $0.status == status }
            guard events.count == matching.count else { continue }
            for (event, attempt) in zip(events, matching) {
                attemptsByEvent[event.seq] = attempt
            }
        }
    }

    func detail(for event: RunEventWire, review: ReviewWire? = nil, plan: DispatchPlanRecord? = nil,
                approval: ApprovalWire? = nil, developerMode: Bool = true) -> ActivityDetail {
        guard event.taskID == task.id else { return ActivityDetail() }
        switch event.kind {
        case "task_status", "snapshot":
            let attempt = attemptsByEvent[event.seq]
            let current = currentState == event.seq
            let raw = attempt?.result ?? (current ? task.result : nil)
            if event.status == "failed" {
                let summary = developerMode ? Self.firstLine(raw) : raw.map { FriendlyDiagnostics.explain($0).title }
                return ActivityDetail(summary: summary, isFailure: true)
            }
            guard event.status == "completed" else { return ActivityDetail() }
            let parsed = ParsedTaskResult.parse(raw: raw, agent: task.agent, status: event.status, role: task.role)
            switch parsed {
            case .gitChange(let change):
                let stat = DiffStat.parse(change.diffstat)
                let summary = task.isIntegrator ? NodeNaming.integrationSummary(stat) : Self.firstLine(change.summary)
                var detail = ActivityDetail(summary: summary, commit: change.commit, stat: stat)
                if task.isIntegrator, let review, review.taskID == task.id, review.commit == change.commit,
                   attempt.map({ $0.number == review.attempt }) ?? current,
                   !review.logTruncated, let log = review.checkLog, case .passed = TestOutcome.parse(log) {
                    detail.testsPassed = true
                }
                if !developerMode {
                    detail = ActivityDetail(summary: stat.map { "修改了 \($0.files) 个文件" } ?? "已整理文件改动",
                                            testsPassed: detail.testsPassed)
                }
                return detail
            case .dispatchPlan(let recorded):
                let published = current ? plan ?? recorded : recorded
                let badge = developerMode ? "已派发 \(published.tasks.count) 项" : "已安排 \(published.tasks.count) 项任务"
                return ActivityDetail(summary: Self.firstLine(published.summary), badge: badge)
            case .text, .none:
                if current, let plan {
                    let badge = developerMode ? "已派发 \(plan.tasks.count) 项" : "已安排 \(plan.tasks.count) 项任务"
                    return ActivityDetail(summary: Self.firstLine(plan.summary), badge: badge)
                }
                return ActivityDetail(summary: Self.firstLine(parsed.briefSummary))
            }
        case "review_requested":
            guard let feedback = feedbackByEvent[event.seq] else { return ActivityDetail() }
            return ActivityDetail(summary: Self.firstLine(feedback.feedback), badge: "第 \(feedback.attempt) 次尝试")
        case "review_ready":
            if !developerMode {
                let version = event.status.hasPrefix("r") ? Int64(event.status.dropFirst()) : nil
                return ActivityDetail(badge: FriendlyActivityCopy.reviewVersion(version))
            }
            let commit = review.flatMap { review in
                review.taskID == task.id && review.reviewRevision.map({ "r\($0)" }) == event.status ? review.commit : nil
            }
            return ActivityDetail(commit: commit, badge: event.status)
        case "review_approved":
            guard event.seq == latestApproval, let approval, approval.taskID == task.id else { return ActivityDetail() }
            if !developerMode {
                return ActivityDetail(badge: FriendlyActivityCopy.reviewVersion(approval.reviewRevision))
            }
            return ActivityDetail(summary: approval.targetBranch.map { "交付分支 \($0)" },
                                  commit: approval.deliveredCommit ?? approval.commit,
                                  badge: approval.reviewRevision.map { "r\($0)" })
        default:
            return ActivityDetail()
        }
    }

    private static func firstLine(_ raw: String?) -> String? {
        guard let raw, let line = raw.split(whereSeparator: \.isNewline).lazy
            .map({ $0.trimmingCharacters(in: .whitespaces) }).first(where: { !$0.isEmpty }) else { return nil }
        return NodeNaming.plain(line)
    }
}
