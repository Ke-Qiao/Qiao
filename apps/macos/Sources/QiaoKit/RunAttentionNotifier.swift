import AppKit
import Foundation
import Observation
import UserNotifications

// MARK: - Attention Event & Edge-Triggered Deduplication State Machine

public struct RunAttentionEvent: Sendable, Equatable, Identifiable {
    public let dedupKey: String
    public let runID: UUID
    public let taskID: Int64?
    public let title: String
    public let body: String

    public var id: String { dedupKey }

    public init(dedupKey: String, runID: UUID, taskID: Int64?, title: String, body: String) {
        self.dedupKey = dedupKey
        self.runID = runID
        self.taskID = taskID
        self.title = title
        self.body = body
    }
}

public struct RunAttentionTracker: Sendable {
    public static let mcpGracePeriodSeconds: TimeInterval = 60

    public private(set) var seenKeys: Set<String> = []
    private var mcpReadySince: [String: Date] = [:]
    private let now: @Sendable () -> Date

    public init(now: @escaping @Sendable () -> Date = { Date() }) {
        self.now = now
    }

    /// Evaluates current run state, records edge keys (applying a 60s grace period to `awaiting_mcp`),
    /// and returns newly triggered attention events only when the operator is not actively focused on this run.
    public mutating func evaluate(
        run: RunRecord,
        snapshot: SnapshotWire,
        driverStatus: DriverStatusWire?,
        modelPolicy: ModelPolicyWire?,
        sessions: [MCPSessionWire]?,
        events: [RunEventWire] = [],
        attemptNumbers: [Int64: UInt32] = [:],
        isFocusedByOperator: Bool
    ) -> [RunAttentionEvent] {
        let currentTime = now()
        let activeEvents = detectActiveEventsWithGrace(
            at: currentTime,
            run: run,
            snapshot: snapshot,
            driverStatus: driverStatus,
            modelPolicy: modelPolicy,
            sessions: sessions,
            events: events,
            attemptNumbers: attemptNumbers
        )

        return record(activeEvents, focused: isFocusedByOperator)
    }

    /// The background monitor and the active window can observe the same card as focus moves.
    mutating func record(_ activeEvents: [RunAttentionEvent], focused: Bool) -> [RunAttentionEvent] {
        var newlyTriggered: [RunAttentionEvent] = []
        for item in activeEvents {
            let isNew = seenKeys.insert(item.dedupKey).inserted
            if isNew && !focused {
                newlyTriggered.append(item)
            }
        }
        return newlyTriggered
    }

    private mutating func detectActiveEventsWithGrace(
        at currentTime: Date,
        run: RunRecord,
        snapshot: SnapshotWire,
        driverStatus: DriverStatusWire?,
        modelPolicy: ModelPolicyWire?,
        sessions: [MCPSessionWire]?,
        events: [RunEventWire],
        attemptNumbers: [Int64: UInt32]
    ) -> [RunAttentionEvent] {
        let runPrefix = "\(run.id.uuidString):"
        guard snapshot.status != "cancelled", snapshot.approval == nil else {
            mcpReadySince = mcpReadySince.filter { !$0.key.hasPrefix(runPrefix) }
            return []
        }

        var result = snapshot.activePendingQuestions.map { card in
            RunAttentionEvent(
                dedupKey: "awaiting_question:\(run.id.uuidString):\(card.id)",
                runID: run.id, taskID: card.taskID, title: "AI 助手正在等你确认",
                body: "「\(run.title)」：\(card.title)"
            )
        }

        // 1. Awaiting manual model selection
        if let awaitingList = modelPolicy?.awaiting {
            for item in awaitingList {
                let key = "awaiting_model:\(run.id.uuidString):\(item.taskID):\(item.attempt)"
                result.append(
                    RunAttentionEvent(
                        dedupKey: key,
                        runID: run.id,
                        taskID: item.taskID,
                        title: "等待选择编码模型",
                        body: "「\(run.title)」的任务 #\(item.taskID)（\(item.agent)）正在等你指定模型。"
                    )
                )
            }
        }

        // 2. Ready external MCP task with no connected session (60s grace period — D6)
        var currentWaitingMCPKeys: Set<String> = []
        for task in snapshot.readyExternalTasks {
            let hasOnlineSession = sessions?.contains { $0.agent == task.agent }
            if task.isAGYCodingRole || hasOnlineSession == false {
                let graceKey = "\(run.id.uuidString):\(task.id)"
                currentWaitingMCPKeys.insert(graceKey)
                let firstObserved = mcpReadySince[graceKey] ?? currentTime
                mcpReadySince[graceKey] = firstObserved
                if currentTime.timeIntervalSince(firstObserved) >= Self.mcpGracePeriodSeconds {
                    let dedupKey = "awaiting_mcp:\(run.id.uuidString):\(task.id)"
                    result.append(
                        RunAttentionEvent(
                            dedupKey: dedupKey,
                            runID: run.id,
                            taskID: task.id,
                            title: task.isAGYCodingRole ? "AGY 编码任务已就绪" : "等待外部代理连接",
                            body: task.isAGYCodingRole
                                ? "打开「\(run.title)」的任务 #\(task.id)，复制本次提示给 AGY。"
                                : "「\(run.title)」已等待超过 1 分钟，请连接 \(task.agent) 领取任务 #\(task.id)。"
                        )
                    )
                }
            }
        }
        // Clear grace timers for tasks of this run that are no longer waiting without a session
        mcpReadySince = mcpReadySince.filter { key, _ in
            !key.hasPrefix(runPrefix) || currentWaitingMCPKeys.contains(key)
        }

        // 3. Task failure
        for task in snapshot.tasks where task.status == "failed" {
            let inferredAttempt: UInt32
            if let explicit = attemptNumbers[task.id] {
                inferredAttempt = max(1, explicit)
            } else {
                let failedEventsCount = events.filter {
                    $0.taskID == task.id && $0.kind == "task_status" && $0.status == "failed"
                }.count
                inferredAttempt = UInt32(max(1, failedEventsCount))
            }
            let key = "task_failed:\(run.id.uuidString):\(task.id):\(inferredAttempt)"
            result.append(
                RunAttentionEvent(
                    dedupKey: key,
                    runID: run.id,
                    taskID: task.id,
                    title: "任务执行失败",
                    body: "「\(run.title)」的任务 #\(task.id)（第 \(inferredAttempt) 次尝试）失败，后续任务已暂停。"
                )
            )
        }

        // 4. Driver interrupted
        if driverStatus?.state == "interrupted" {
            let stamp = driverStatus?.startedAt ?? 0
            let key = "driver_interrupted:\(run.id.uuidString):\(stamp)"
            result.append(
                RunAttentionEvent(
                    dedupKey: key,
                    runID: run.id,
                    taskID: nil,
                    title: "后台执行器意外中断",
                    body: "「\(run.title)」的后台执行器已中断，可打开窗口一键恢复。"
                )
            )
        }

        // 5. Ready to approve & fast-forward merge
        if let integrator = snapshot.approvalTask(events: events), let revision = snapshot.activeReviewRevision {
            let key = "ready_to_approve:\(run.id.uuidString):\(revision)"
            result.append(
                RunAttentionEvent(
                    dedupKey: key,
                    runID: run.id,
                    taskID: integrator.id,
                    title: "测试已通过，可以合入",
                    body: "「\(run.title)」已完成集成测试，等待你审查并合入目标分支。"
                )
            )
        }

        return result
    }

    public static func pendingAttentionBadgeCount(for runs: [RunRecord]) -> Int {
        runs.filter(\.needsAttention).count
    }
}

// MARK: - macOS System Notification & Dock Badge Bridge (D5: Foreground-Only Auth)

public struct RunNotificationTarget: Identifiable, Equatable, Sendable {
    public let id = UUID()
    public let runID: UUID
    public let taskID: Int64?

    public init(runID: UUID, taskID: Int64?) {
        self.runID = runID
        self.taskID = taskID
    }
}

@Observable
@MainActor
public final class RunAttentionNotifier: NSObject {
    public static let shared = RunAttentionNotifier()

    public static let notificationsEnabledKey = "io.qiao.attentionNotificationsEnabled"
    public static let dockBadgeEnabledKey = "io.qiao.dockBadgeEnabled"

    public var pendingNotificationTarget: RunNotificationTarget?
    public private(set) var authorizationStatus: UNAuthorizationStatus = .notDetermined

    private var tracker = RunAttentionTracker()

    public static var isAppBundleEnvironment: Bool {
        guard let bundleID = Bundle.main.bundleIdentifier, !bundleID.isEmpty else { return false }
        return Bundle.main.bundleURL.pathExtension == "app"
    }

    public static var isApplicationActive: Bool {
        isAppBundleEnvironment ? NSApplication.shared.isActive : false
    }

    public static var notificationsEnabled: Bool {
        if UserDefaults.standard.object(forKey: notificationsEnabledKey) == nil {
            return true
        }
        return UserDefaults.standard.bool(forKey: notificationsEnabledKey)
    }

    public static var dockBadgeEnabled: Bool {
        if UserDefaults.standard.object(forKey: dockBadgeEnabledKey) == nil {
            return true
        }
        return UserDefaults.standard.bool(forKey: dockBadgeEnabledKey)
    }

    private override init() {
        super.init()
        if Self.isAppBundleEnvironment {
            UNUserNotificationCenter.current().delegate = self
            Task { await refreshAuthorizationStatus() }
        }
    }

    public func refreshAuthorizationStatus() async {
        guard Self.isAppBundleEnvironment else { return }
        let settings = await UNUserNotificationCenter.current().notificationSettings()
        authorizationStatus = settings.authorizationStatus
    }

    /// Requests system notification permission ONLY from an explicit foreground user action
    /// (enabling the toggle in Settings, or creating the first run). Never called from background polling.
    public func requestAuthorizationInForeground() async {
        guard Self.isAppBundleEnvironment, Self.notificationsEnabled else { return }
        await refreshAuthorizationStatus()
        guard authorizationStatus == .notDetermined else { return }
        _ = try? await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge])
        await refreshAuthorizationStatus()
    }

    public func openSystemNotificationSettings() {
        guard let url = URL(string: "x-apple.systempreferences:com.apple.Notifications-Settings.extension") else {
            return
        }
        NSWorkspace.shared.open(url)
    }

    public func observeRunState(
        run: RunRecord,
        snapshot: SnapshotWire,
        driverStatus: DriverStatusWire?,
        modelPolicy: ModelPolicyWire?,
        sessions: [MCPSessionWire]?,
        events: [RunEventWire],
        attemptNumbers: [Int64: UInt32],
        isRunFocusedInActiveApp: Bool
    ) {
        let triggered = tracker.evaluate(
            run: run,
            snapshot: snapshot,
            driverStatus: driverStatus,
            modelPolicy: modelPolicy,
            sessions: sessions,
            events: events,
            attemptNumbers: attemptNumbers,
            isFocusedByOperator: isRunFocusedInActiveApp
        )

        guard Self.notificationsEnabled, Self.isAppBundleEnvironment, !triggered.isEmpty else { return }
        postAuthorizedEvents(triggered)
    }

    public func deliverPreEvaluatedEvents(_ events: [RunAttentionEvent]) {
        let newEvents = tracker.record(events, focused: false)
        postAuthorizedEvents(newEvents)
    }

    private func postAuthorizedEvents(_ events: [RunAttentionEvent]) {
        guard Self.notificationsEnabled, Self.isAppBundleEnvironment, !events.isEmpty else { return }
        Task {
            await refreshAuthorizationStatus()
            guard authorizationStatus == .authorized || authorizationStatus == .provisional else { return }
            for item in events {
                postSystemNotification(item)
            }
        }
    }

    public func syncDockBadge(for runs: [RunRecord]) {
        guard Self.isAppBundleEnvironment else { return }
        if !Self.dockBadgeEnabled {
            NSApplication.shared.dockTile.badgeLabel = nil
            return
        }
        let count = RunAttentionTracker.pendingAttentionBadgeCount(for: runs)
        NSApplication.shared.dockTile.badgeLabel = count > 0 ? "\(count)" : nil
    }

    private func postSystemNotification(_ event: RunAttentionEvent) {
        let content = UNMutableNotificationContent()
        content.title = event.title
        content.body = event.body
        content.sound = .default
        var userInfo: [String: Any] = ["runID": event.runID.uuidString]
        if let taskID = event.taskID {
            userInfo["taskID"] = taskID
        }
        content.userInfo = userInfo

        let request = UNNotificationRequest(identifier: event.dedupKey, content: content, trigger: nil)
        UNUserNotificationCenter.current().add(request)
    }
}

extension RunAttentionNotifier: UNUserNotificationCenterDelegate {
    nonisolated public func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        [.banner, .sound]
    }

    nonisolated public func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse
    ) async {
        let userInfo = response.notification.request.content.userInfo
        let rawRunID = userInfo["runID"] as? String
        let taskID = (userInfo["taskID"] as? NSNumber)?.int64Value ?? (userInfo["taskID"] as? Int64)
        guard let rawRunID, let runID = UUID(uuidString: rawRunID) else { return }

        await MainActor.run {
            RunAttentionNotifier.shared.pendingNotificationTarget = RunNotificationTarget(runID: runID, taskID: taskID)
        }
    }
}
