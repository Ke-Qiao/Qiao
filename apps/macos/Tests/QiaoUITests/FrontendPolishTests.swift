import Foundation
import Testing
@testable import QiaoKit
@testable import QiaoUI

@MainActor
@Suite("Frontend polish: honest state, calm sidebar, external sessions")
struct FrontendPolishTests {
    private func record(_ title: String, status: String = "pending") -> RunRecord {
        var run = RunRecord(title: title, databasePath: "/library/\(title)/run.sqlite", workDirPath: "/work", projectPath: nil, checkCommand: [])
        run.lastKnownStatus = status
        return run
    }

    private func driver(_ state: String) -> DriverStatusWire {
        DriverStatusWire(state: state, mode: nil, pid: nil, startedAt: nil, endedAt: nil, error: nil, log: "")
    }

    @Test func haltedDriverStopsClaimedNativeWorkButNotMCPWork() {
        let store = WorkbenchStore(preview: true)
        let run = record("R", status: "running")
        let native = TaskWire(id: 1, agent: "codex", instruction: "Task 1", status: "claimed", token: nil, result: nil)
        let mcp = TaskWire(id: 2, agent: "agy", instruction: "Task 2", status: "claimed", token: nil, result: nil)
        store.runs = [run]
        store.selectedRunID = run.id
        store.snapshot = SnapshotWire(project: nil, tasks: [native, mcp], edges: [], status: "running", cursor: 1, approval: nil)

        store.driverStatus = driver("running")
        #expect(!store.isDriverHalted && !store.isStalledByDriver(native))

        store.driverStatus = driver("failed")
        #expect(store.isDriverHalted)
        #expect(store.isStalledByDriver(native))
        #expect(!store.isStalledByDriver(mcp))
        #expect(store.liveAttention(for: run) == [.failed])
        #expect(RunIndicator.of(run, extra: store.liveAttention(for: run)).kind == .failed)

        store.driverStatus = driver("interrupted")
        #expect(store.liveAttention(for: run) == [.interrupted])
        #expect(store.liveAttention(for: record("other", status: "running")).isEmpty)
    }

    @Test func sidebarIndicatorReservesColourForAttention() {
        #expect(RunIndicator.of(record("A", status: "running")).kind == .running)
        #expect(RunIndicator.of(record("A", status: "running")).label == nil)
        #expect(RunIndicator.of(record("B", status: "failed")).label == "执行失败")
        #expect(RunIndicator.of(record("C", status: "cancelled")).kind == .idle)
        var approved = record("D", status: "completed")
        approved.isApproved = true
        #expect(RunIndicator.of(approved).kind == .done && RunIndicator.of(approved).label == nil)
        let awaiting = RunIndicator.of(record("E", status: "awaiting_model"), extra: [.interrupted])
        #expect(awaiting.kind == .attention && awaiting.label == "已中断 +1")
    }

    @Test func environmentBannerOnlyReportsMissingRequiredTools() {
        typealias Item = HomeDashboardView.EnvironmentStatusItem
        let items = [
            Item(id: "qiao", name: "qiao", status: "可用", ready: true, category: .general),
            Item(id: "claude", name: "Claude", status: "未找到", ready: false, category: .agents),
            Item(id: "codex", name: "Codex", status: "待检测", ready: false, category: .agents),
            Item(id: "mcp", name: "外部 MCP", status: "待连接", ready: false, category: .agents)
        ]
        #expect(HomeDashboardView.environmentProblems(in: items).map(\.id) == ["claude"])
        #expect(HomeDashboardView.environmentProblems(in: Array(items.prefix(1))).isEmpty)
    }

    @Test func homeShowsThePipelineOnlyBeforeTheFirstRunOrDiscoveredProject() throws {
        let store = WorkbenchStore(preview: true)
        let home = HomeDashboardView(store: store, ui: UIState())
        #expect(home.showsPipelineEmblem)

        let project = try #require(DemoData.makeStore(.welcome).externalAgentProjects.first)
        store.externalAgentProjects = [project]
        #expect(!home.showsPipelineEmblem)
        store.runs = [record("R")]
        #expect(!home.showsPipelineEmblem)
        store.externalAgentProjects = []
        #expect(!home.showsPipelineEmblem)
    }

    @Test func activityCanReadAttemptHistoryWithTheInspectorClosed() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let client = QiaoIPCClient(executableURL: try #require(BackendLocator.resolve()),
                                   databaseURL: root.appendingPathComponent("run.sqlite"))
        let task = try await client.enqueue(agent: "agy", instruction: "Activity history fixture")
        let store = WorkbenchStore(preview: true)
        store.activeClient = client
        store.snapshot = try await client.snapshot()
        await store.loadActivityAttempts(taskID: task.id)
        #expect(store.taskAttempts[task.id]?.map(\.number) == [1])
        #expect(store.selectedTaskID == nil)
        await client.close()
    }

    @Test func selectingAnExternalSessionLeavesTheRunAndKeepsDraftsPerSession() {
        let store = DemoData.makeStore(.welcome)
        let ui = UIState()
        let run = record("R")
        store.runs.append(run)
        store.selectedRunID = run.id
        guard let session = store.externalAgentProjects.first?.sessions.first else {
            Issue.record("demo store has no external sessions")
            return
        }
        ui.selectExternalSession(session, in: store)
        #expect(store.selectedRunID == nil)
        #expect(ui.selectedExternalSession?.listID == session.listID)

        ui.externalSessionDrafts[session.listID, default: []].append(
            ExternalSessionMessage(role: .user, text: "hi", delivery: .draft))
        #expect(ui.externalSessionDrafts[session.listID]?.first?.delivery == .draft)

        ui.closeExternalSession()
        #expect(ui.selectedExternalSession == nil)
        #expect(ui.externalSessionDrafts[session.listID]?.count == 1)
    }

    @Test func unavailableChannelRefusesDelivery() async {
        let channel = UnavailableExternalSessionChannel()
        let session = ExternalAgentSession(id: "x", agent: "codex", title: "t", projectPath: "/p", updatedAt: Date())
        #expect(!channel.canDeliver(to: session))
        await #expect(throws: QiaoAPIError.self) { try await channel.send("hi", to: session) }
    }
}
