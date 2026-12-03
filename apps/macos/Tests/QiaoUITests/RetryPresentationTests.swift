import Foundation
import Testing
@testable import QiaoKit
@testable import QiaoUI

@MainActor
struct RetryPresentationTests {
    private func task(_ id: Int64, _ status: String = "queued", agent: String = "codex") -> TaskWire {
        TaskWire(id: id, agent: agent, instruction: "test", status: status, token: nil, result: nil)
    }

    private func snapshot(_ tasks: [TaskWire], _ edges: [EdgeWire] = []) -> SnapshotWire {
        SnapshotWire(project: nil, tasks: tasks, edges: edges, status: "running", cursor: 1, approval: nil)
    }

    private func driver(_ state: String, error: String? = nil) -> DriverStatusWire {
        DriverStatusWire(state: state, mode: nil, pid: nil, startedAt: nil, endedAt: nil, error: error, log: "")
    }

    @Test func queuedLabelAndInspectorShowTheActualWait() throws {
        let child = task(2, agent: "integrator")
        let edge = EdgeWire(from: 1, to: 2)
        let waiting = snapshot([task(1, "claimed"), child], [edge]).tasksWaitingOnDependencies
        let ready = snapshot([task(1, "completed"), child], [edge]).tasksWaitingOnDependencies
        #expect(QueuedLocalState(task: child, waitingOnDependencies: waiting, driverHalted: true)?.label == "等待上游")
        #expect(QueuedLocalState(task: child, waitingOnDependencies: ready, driverHalted: true)?.label == "执行器已停止")
        #expect(QueuedLocalState(task: child, waitingOnDependencies: ready, driverHalted: false)?.label == "排队等待执行")
        var root = task(1)
        #expect(QueuedLocalState(task: root, waitingOnDependencies: waiting, driverHalted: false)?.label == "排队等待执行")
        let now = Date(timeIntervalSince1970: 0), due = Date(timeIntervalSince1970: 61)
        root.retryAfterMs = 61_000
        root.retryReason = "Try again in one minute"
        root.retryErrorClass = "rate_limit"
        root.autoRetriesUsed = 1
        root.autoRetriesMax = 5
        let state = QueuedLocalState(task: root, waitingOnDependencies: [], driverHalted: true, now: now)
        guard case .cooldown(let wait) = state else { Issue.record("Missing retry callout"); return }
        #expect(wait.label == "限流等待重试 · \(TimeFormat.minute(due))")
        #expect(wait.details.contains("供应商用量限制\nTry again in one minute\n第 1/5 次自动重试\n"))
        #expect(wait.details.hasSuffix(TimeFormat.clock(due)))
        root.retryErrorClass = "transient_network"
        root.autoRetriesUsed = 0
        #expect(RetryWait(task: root, now: now)?.label == "将在 \(TimeFormat.minute(due)) 自动重试")
        #expect(RetryWait(task: root, now: now)?.count == nil)
        #expect(QueuedLocalState(task: root, waitingOnDependencies: [], driverHalted: false, now: due) == .ready)
    }

    @Test func runningBannerUsesTheNextEffectiveWakeAndExpires() {
        let now = Date(timeIntervalSince1970: 0)
        var snap = snapshot([task(1)])
        snap.agentCooldowns = [.init(agent: "codex", readyAtMs: 60_000, errorClass: "rate_limit", reason: "Try again")]
        let message = "Codex 触发用量限制，后台执行器将在 \(TimeFormat.minute(Date(timeIntervalSince1970: 60))) 自动重试"
        #expect(driver("running").retryBanner(for: snap, now: now) == message)
        #expect(driver("starting").retryBanner(for: snap, now: now) == message)
        #expect(driver("failed").retryBanner(for: snap, now: now) == nil)
        snap.nextRetryAtMs = 60_000
        #expect(driver("running").retryBanner(for: snap, now: Date(timeIntervalSince1970: 60)) == nil)
        snap.agentCooldowns = []
        #expect(driver("running").retryBanner(for: snap, now: now)?.contains("自动重试") == true)
    }

    @Test func headerPrefersProviderCauseAndOffersRecoveryOnlyWithResumableWork() throws {
        let store = DemoData.makeDriverFailedStore()
        let ui = UIState()
        let run = try #require(store.selectedRun)
        func alert() throws -> Attention {
            let snap = try #require(store.snapshot)
            return try #require(RunHeader(store: store, ui: ui, run: run, snapshot: snap).attentions.first { $0.id == "driver" })
        }
        #expect(try alert().actionTitle == "查看日志")
        #expect(try alert().text.contains("disk quota exceeded"))
        let cause = "You’ve hit your usage limit. Try again at 9:07 PM."
        let preamble = "task 1 (codex) failed: inspect retained worktree /long: rate_limit: agent CLI exited with exit status: 1; check worker_proxy"
        store.driverStatus = driver("failed", error: "\(preamble)\nCodex reported a failed turn\n\(cause)")
        store.snapshot = snapshot([task(1)])
        #expect(try alert().text == "后台执行器异常停止：\(cause)")
        #expect(try alert().actionTitle == "恢复")
        #expect(try alert().action != nil)
        store.snapshot = snapshot([task(1, "failed"), task(2)], [.init(from: 1, to: 2)])
        #expect(try alert().actionTitle == "查看日志")
        store.snapshot = snapshot([task(1, "failed"), task(2)])
        #expect(try alert().actionTitle == "恢复")
        store.savedRunConfig = nil
        #expect(try alert().actionTitle == "查看日志")
        #expect(driver("failed", error: "\(preamble)\nsubprocess failed\n disk quota exceeded\n").failureSummary == "disk quota exceeded")
        #expect(driver("failed", error: "\(preamble)\nCodex reported a failed turn\nworkspace routing discovery failed").failureSummary
                == "workspace routing discovery failed")
    }
}
