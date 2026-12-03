import Foundation
import Testing
@testable import QiaoKit
@testable import QiaoUI

@MainActor
@Suite("Activity event evidence")
struct Phase2ActivityTests {
    private func event(_ seq: Int64, _ kind: String, _ status: String, task: Int64 = 1) -> RunEventWire {
        RunEventWire(seq: seq, taskID: task, kind: kind, status: status, timestamp: "2026-12-03T12:00:00.000Z")
    }

    @Test func revisedTaskShowsItsOriginalAndRevisedCommitsAndFeedback() throws {
        let store = DemoData.makeStore(.review)
        let task = try #require(store.snapshot?.tasks.first { $0.id == 3 })
        let events = store.events.filter { $0.taskID == task.id }
        let completions = events.filter { $0.status == "completed" }
        let first = try #require(completions.first)
        let last = try #require(completions.last)
        let request = try #require(events.first { $0.kind == "review_requested" })
        let feedback = store.parsedInstruction(for: task).feedbacks
        let history = ActivityTaskHistory(task: task, events: events, attempts: store.taskAttempts[3] ?? [], feedbacks: feedback)
        #expect(history.needsAttemptHistory)
        #expect(history.detail(for: first).commit?.hasPrefix("b02e6d1") == true)
        #expect(history.detail(for: first).stat == DiffStat(files: 2, insertions: 16, deletions: 0))
        #expect(history.detail(for: first).summary == "新增 /api/ready 路由，未就绪时返回 500。")
        #expect(history.detail(for: last).commit?.hasPrefix("c419e8b") == true)
        #expect(history.detail(for: request).summary == feedback.first?.feedback)
        #expect(history.detail(for: request).badge == "第 1 次尝试")

        let uncached = ActivityTaskHistory(task: task, events: events, attempts: [], feedbacks: feedback)
        #expect(uncached.detail(for: first) == ActivityDetail())
        #expect(uncached.detail(for: last) == history.detail(for: last))
    }

    @Test func integratorCompletionUsesTheFileCountFromEachAttempt() throws {
        let original = GitChangeRecord(project: ProjectWire(root: "/repo", base: "base", branch: nil),
                                       worktree: "/first", commit: "first", summary: "Combined worker changes",
                                       diffstat: "", checkLog: nil)
        let firstResult = String(decoding: try JSONEncoder().encode(original), as: UTF8.self)
        let task = TaskWire(id: 1, agent: "integrator", instruction: "", status: "completed",
                            token: nil, result: DemoData.integrationChange)
        let first = event(1, "task_status", "completed"), last = event(3, "task_status", "completed")
        let attempts = [AttemptWire(number: 1, status: "completed", result: firstResult),
                        AttemptWire(number: 2, status: "completed", result: task.result)]
        let history = ActivityTaskHistory(task: task, events: [first, event(2, "task_status", "queued"), last],
                                          attempts: attempts, feedbacks: [])
        #expect(history.detail(for: first) == ActivityDetail(summary: "合并后的候选提交", commit: "first"))
        #expect(history.detail(for: last).summary == "合并后的候选提交，共修改 4 个文件")
    }

    @Test func passRequiresMatchingAttemptCommitAndCompleteCheckLog() throws {
        let result = DemoData.integrationChange
        let task = TaskWire(id: 1, agent: "integrator", instruction: "", status: "completed", token: nil, result: result)
        let first = event(1, "task_status", "completed"), last = event(3, "task_status", "completed")
        let attempts = [AttemptWire(number: 1, status: "completed", result: result),
                        AttemptWire(number: 2, status: "completed", result: result)]
        let history = ActivityTaskHistory(task: task, events: [first, event(2, "task_status", "queued"), last],
                                          attempts: attempts, feedbacks: [])
        let commit = try #require(history.detail(for: last).commit)
        func review(_ log: String, commit: String, truncated: Bool = false) -> ReviewWire {
            ReviewWire(taskID: 1, attempt: 2, commit: commit, reviewRevision: 1, diff: "", diffTruncated: false,
                       checkLog: log, logTruncated: truncated)
        }
        let passing = review("Exit exit status: 0", commit: commit)
        #expect(history.detail(for: last, review: passing).testsPassed)
        #expect(!history.detail(for: first, review: passing).testsPassed)
        #expect(!history.detail(for: last).testsPassed)
        #expect(!history.detail(for: last, review: review("Exit exit status: 1", commit: commit)).testsPassed)
        #expect(!history.detail(for: last, review: review("Exit exit status: 0", commit: commit, truncated: true)).testsPassed)
        #expect(!history.detail(for: last, review: review("Exit exit status: 0", commit: "another")).testsPassed)
    }

    @Test func dispatchCountsAndPlainSummariesFollowTheCorrespondingResult() throws {
        let recorded = #"{"summary":"**共享接口**","tasks":[{"agent":"codex","instruction":"实现"}]}"#
        let published = try JSONDecoder().decode(DispatchPlanRecord.self, from: Data(
            #"{"summary":"最终计划","tasks":[{"agent":"codex","instruction":"实现"},{"agent":"agy","instruction":"汇报"}]}"#.utf8))
        let first = event(1, "task_status", "completed"), last = event(3, "task_status", "completed")
        let task = TaskWire(id: 1, agent: "agy", instruction: "", status: "completed", token: nil, result: recorded)
        let attempts = [AttemptWire(number: 1, status: "completed", result: recorded),
                        AttemptWire(number: 2, status: "completed", result: recorded)]
        let history = ActivityTaskHistory(task: task, events: [first, event(2, "task_status", "queued"), last],
                                          attempts: attempts, feedbacks: [])
        #expect(history.detail(for: first, plan: published) == ActivityDetail(summary: "共享接口", badge: "已派发 1 项"))
        #expect(history.detail(for: last, plan: published) == ActivityDetail(summary: "最终计划", badge: "已派发 2 项"))
    }

    @Test func oldFailureAndCurrentTextKeepTheirOwnFirstLine() {
        let task = TaskWire(id: 1, agent: "agy", instruction: "", status: "completed", token: nil, result: "**完成**\n详细结果")
        let failed = event(1, "task_status", "failed"), completed = event(3, "task_status", "completed")
        let attempts = [AttemptWire(number: 1, status: "failed", result: "\n  **编译失败**\n更多日志"),
                        AttemptWire(number: 2, status: "completed", result: task.result)]
        let history = ActivityTaskHistory(task: task, events: [failed, event(2, "task_status", "queued"), completed],
                                          attempts: attempts, feedbacks: [])
        #expect(history.detail(for: failed) == ActivityDetail(summary: "编译失败", isFailure: true))
        #expect(history.detail(for: completed) == ActivityDetail(summary: "完成"))
    }

    @Test func reviewRowsOnlyShowEvidenceForTheirCandidateOrDelivery() {
        let task = TaskWire(id: 1, agent: "integrator", instruction: "", status: "completed", token: nil, result: nil)
        let old = event(1, "review_ready", "r1"), current = event(2, "review_ready", "r2")
        let approved = event(3, "review_approved", "approved")
        let history = ActivityTaskHistory(task: task, events: [old, current, approved], attempts: [], feedbacks: [])
        let review = ReviewWire(taskID: 1, attempt: 2, commit: "candidate", reviewRevision: 2, diff: "",
                                diffTruncated: false, checkLog: nil, logTruncated: false)
        let receipt = ApprovalWire(taskID: 1, commit: "candidate", reviewRevision: 2,
                                   mode: "squash", targetBranch: "main", deliveredCommit: "delivery")
        #expect(history.detail(for: old, review: review) == ActivityDetail(badge: "r1"))
        #expect(history.detail(for: current, review: review) == ActivityDetail(commit: "candidate", badge: "r2"))
        #expect(history.detail(for: approved, approval: receipt) ==
                ActivityDetail(summary: "交付分支 main", commit: "delivery", badge: "r2"))
    }
}
