import Foundation
import Testing
@testable import QiaoKit
@testable import QiaoUI

@MainActor
@Suite("Phase 1 desktop interactions")
struct Phase1DesktopTests {
    private func record(_ title: String) -> RunRecord {
        RunRecord(title: title, databasePath: "/library/\(title)/run.sqlite", workDirPath: "/work", projectPath: nil, checkCommand: [])
    }

    private func snapshot(_ tasks: [TaskWire]) -> SnapshotWire {
        SnapshotWire(project: nil, tasks: tasks, edges: [], status: "running", cursor: 1, approval: nil)
    }

    private func task(_ id: Int64, _ role: String, _ status: String = "queued") -> TaskWire {
        TaskWire(id: id, agent: role, instruction: "Task \(id)", status: status, token: nil, result: nil)
    }

    @Test func notificationsWaitForTargetSnapshotAndRespectLaterNavigation() throws {
        let store = WorkbenchStore(preview: true)
        let ui = UIState(), a = record("A"), b = record("B")
        store.runs = [a, b]
        store.selectedRunID = a.id
        ui.navigate(to: .init(runID: b.id, taskID: 2), in: store)
        ui.resolvePendingNotification(in: store)
        #expect(store.selectedRunID == b.id && store.selectedTaskID == nil && !ui.isShowingInspector)
        #expect(ui.pendingNotificationTarget?.taskID == 2)
        store.snapshot = snapshot([task(2, "agy")])
        ui.resolvePendingNotification(in: store)
        #expect(store.selectedTaskID == 2 && ui.isShowingInspector && ui.pendingNotificationTarget == nil)
        // A late response from a different run must never open an inspector there.
        store.snapshot = nil
        ui.navigate(to: .init(runID: a.id, taskID: 2), in: store)
        store.selectedRunID = b.id
        store.selectedTaskID = nil
        ui.isShowingInspector = false
        store.snapshot = snapshot([task(2, "agy")])
        ui.resolvePendingNotification(in: store)
        #expect(store.selectedTaskID == nil && !ui.isShowingInspector && ui.pendingNotificationTarget == nil)
    }

    @Test func toolbarAndNotificationUseTheVisibleSplit() throws {
        let primary = WorkbenchStore(preview: true)
        let ui = UIState(), a = record("A"), b = record("B")
        primary.runs = [a, b]
        primary.selectedRunID = a.id
        ui.openSplit(run: b, side: .leading, in: primary)
        let pane = try #require(ui.splitPane)
        pane.store.snapshot = snapshot([task(9, "agy")])
        let target = ui.activeWorkspace(primaryStore: primary)
        #expect(target.store === pane.store && target.ui === pane.ui)
        target.ui.appendingTo = target.store.selectedRun
        #expect(ui.appendingTo == nil && pane.ui.appendingTo?.id == b.id)
        ui.activePane = .primary
        ui.navigate(to: .init(runID: b.id, taskID: 9), in: primary)
        ui.resolvePendingNotification(in: primary)
        #expect(primary.selectedRunID == a.id && primary.selectedTaskID == nil)
        #expect(ui.activePane == .split && pane.store.selectedTaskID == 9 && pane.ui.isShowingInspector)
        primary.selectedRunID = nil
        #expect(ui.activeWorkspace(primaryStore: primary).store === primary)
        ui.navigate(to: .init(runID: b.id, taskID: nil), in: primary)
        #expect(primary.selectedRunID == b.id && ui.activePane == .primary && ui.splitPane == nil)
    }

    @Test func alertsKeepIndividualActionsAndOnboardingUsesTheFirstClaimableRole() throws {
        let store = WorkbenchStore(preview: true)
        let ui = UIState(), run = record("R")
        let snap = snapshot([task(1, "codex"), task(2, "agy"), task(3, "claude", "failed")])
        store.runs = [run]
        store.selectedRunID = run.id
        store.snapshot = snap
        let flow = RunView(store: store, ui: ui, run: run, snapshot: snap)
        #expect(flow.onboardingTask == nil)
        store.modelPolicy = ModelPolicyWire(requireChoice: true, awaiting: [.init(taskID: 1, agent: "codex", attempt: 1)])
        store.driverStatus = DriverStatusWire(state: "interrupted", mode: nil, pid: nil, startedAt: nil, endedAt: nil, error: nil, log: "")
        #expect(flow.onboardingTask?.id == 2)
        let header = RunHeader(store: store, ui: ui, run: run, snapshot: snap)
        #expect(Set(header.attentions.map(\.id)) == ["model-1", "mcp-2", "failed-3", "driver"])
        header.attentions.first { $0.id == "failed-3" }?.action?()
        #expect(store.selectedTaskID == 3 && ui.isShowingInspector)
        store.sessions = [MCPSessionWire(sessionID: "test", agent: "agy", clientName: "fixture", source: "mcp-stdio",
                                         connectedAtMs: 0, lastSeenMs: 1)]
        #expect(!header.attentions.contains { $0.id == "mcp-2" })
        #expect(header.attentions.count == 3)
    }

    @Test func filterAndBadgeAgreeForAllNewAttentionReasons() {
        var run = record("R")
        for status in ["awaiting_model", "interrupted", "waiting_mcp"] {
            run.lastKnownStatus = status
            #expect(SidebarRunFilter.needsAttention.matches(run))
            #expect(RunAttentionTracker.pendingAttentionBadgeCount(for: [run]) == 1)
        }
        run.lastKnownStatus = "running"
        run.sidebarStatus.awaitingModel = true
        run.sidebarStatus.waitingMCP = true
        run.sidebarStatus.driverState = "interrupted"
        #expect(run.attentionReasons.count == 3 && SidebarRunFilter.needsAttention.matches(run))
        #expect(RunAttentionTracker.pendingAttentionBadgeCount(for: [run]) == 1)
    }

    @Test func settingsSearchMatchesControlsAndToolDetailsStayConcise() throws {
        #expect(QiaoSettingsCategory.allCases.count == 6)
        #expect(SettingsSearchTopic.launch.matches("last run"))
        #expect(SettingsSearchTopic.about.matches("后端版本"))
        #expect(SettingsSearchTopic.mcp.matches("MCP setup"))
        #expect(SettingsSearchTopic.discovery.matches("只读"))
        #expect(SettingsSearchTopic.notifications.matches("Dock badge"))
        #expect(!SettingsSearchTopic.allCases.contains { $0.matches("nonexistent-setting") })
        let event = try JSONDecoder().decode(AgentActivityEventWire.self, from: Data(
            #"{"seq":1,"kind":"tool_started","timestamp":"t","tool_name":"read","detail":"main.rs"}"#.utf8))
        #expect(AgentActivityTimeline.summary(for: event) == "调用工具 · read · main.rs")
        #expect(ComposerSheet(store: WorkbenchStore(preview: true)).submitDisabledReason == "请先填写任务目标。")
    }
}
