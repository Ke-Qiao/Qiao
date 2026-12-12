import Foundation
import QiaoKit

struct RetryWait: Equatable {
    let date: Date
    let errorClass: String?
    let reason: String?
    let count: String?

    init?(task: TaskWire, now: Date) {
        guard task.status == "queued", let due = task.retryAfterMs else { return nil }
        date = Date(timeIntervalSince1970: Double(due) / 1000)
        guard date > now else { return nil }
        errorClass = task.retryErrorClass
        reason = task.retryReason
        if let used = task.autoRetriesUsed, used > 0, let max = task.autoRetriesMax {
            count = "第 \(used)/\(max) 次自动重试"
        } else {
            count = nil
        }
    }

    var label: String {
        let time = TimeFormat.minute(date)
        return errorClass == "rate_limit" ? "限流等待重试 · \(time)" : "将在 \(time) 自动重试"
    }

    var details: String {
        let cause: String = switch errorClass {
        case "rate_limit": "供应商用量限制"
        case "transient_network": "临时网络错误"
        default: errorClass ?? "临时错误"
        }
        return [cause, reason, count, "计划重试时间 \(TimeFormat.clock(date))"].compactMap { $0 }.joined(separator: "\n")
    }
}

enum QueuedLocalState: Equatable {
    case cooldown(RetryWait), upstream, halted, ready

    init?(task: TaskWire, waitingOnDependencies: Set<Int64>, driverHalted: Bool, now: Date = .now) {
        guard task.status == "queued", task.isLocalAgent || task.isIntegrator else { return nil }
        if let wait = RetryWait(task: task, now: now) {
            self = .cooldown(wait)
        } else if waitingOnDependencies.contains(task.id) {
            self = .upstream
        } else {
            self = driverHalted ? .halted : .ready
        }
    }

    var label: String {
        switch self {
        case .cooldown(let wait): wait.label
        case .upstream: "等待上游"
        case .halted: "执行器已停止"
        case .ready: "排队等待执行"
        }
    }
}

extension DriverStatusWire {
    var failureSummary: String? {
        let lines = error?.components(separatedBy: .newlines)
            .map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty } ?? []
        let diagnostics = lines.filter { !$0.localizedCaseInsensitiveContains("inspect retained worktree") }
        let reset = ["try again", "retry-after", "resets at"]
        let causes = ["usage limit", "hit your limit", "rate limit", "at capacity", "workspace routing discovery failed"]
        let context = ["worker_proxy", "codex reported", "claude reported", "antigravity reported", "rate_limit"]
        for phrases in [reset, causes, context] {
            if let line = diagnostics.first(where: { line in phrases.contains { line.localizedCaseInsensitiveContains($0) } }) {
                return line
            }
        }
        guard let first = lines.first else { return nil }
        return first.localizedCaseInsensitiveContains("inspect retained worktree") ? lines.last : first
    }

    func retryBanner(for snapshot: SnapshotWire, now: Date = .now) -> String? {
        guard ["running", "starting"].contains(state), snapshot.approval == nil,
              !["cancelled", "completed"].contains(snapshot.status) else { return nil }
        let nowMs = Int64(now.timeIntervalSince1970 * 1000)
        let futureCooldown = snapshot.agentCooldowns.filter { $0.readyAtMs > nowMs }.min { $0.readyAtMs < $1.readyAtMs }
        guard let due = snapshot.nextRetryAtMs.flatMap({ $0 > nowMs ? $0 : nil }) ?? futureCooldown?.readyAtMs else { return nil }
        let task = snapshot.tasks.first { $0.status == "queued" && $0.retryAfterMs == due }
        let cooldown = futureCooldown.flatMap { $0.readyAtMs == due ? $0 : nil }
        let agent = task?.agent ?? cooldown?.agent
        let reason = (task?.retryErrorClass ?? cooldown?.errorClass) == "rate_limit" ? "触发用量限制" : "等待重试"
        let prefix = agent.map { "\(RoleStyle.name($0)) \(reason)，" } ?? ""
        return "\(prefix)后台执行器将在 \(TimeFormat.minute(Date(timeIntervalSince1970: Double(due) / 1000))) 自动重试"
    }
}

extension SnapshotWire {
    var hasResumableLocalQueue: Bool {
        let local = tasks.filter { $0.isLocalAgent || $0.isIntegrator }
        guard local.contains(where: { $0.status == "queued" }) else { return false }
        if readyTasks.contains(where: { $0.isLocalAgent || $0.isIntegrator }) { return true }
        // A stopped claim with only downstream work still needs inspection.
        return !tasks.contains(where: { $0.status == "failed" }) && !local.contains(where: { $0.status == "claimed" })
    }
}
