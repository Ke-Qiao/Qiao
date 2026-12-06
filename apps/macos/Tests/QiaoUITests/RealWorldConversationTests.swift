import AppKit
import SwiftUI
import Testing
@testable import QiaoKit
@testable import QiaoUI

@MainActor
@Suite("Real world standalone conversation")
struct RealWorldConversationTests {
    private let run = RunRecord(title: "设计协作流程", databasePath: "/fixture/run.sqlite", workDirPath: "/fixture/work",
                                projectPath: nil, checkCommand: [])

    private func turn(_ id: Int64, _ prompt: String, result: String? = "第一份方案", role: String? = "plan",
                      agent: String = "agy-cli", status: String = "completed") -> TaskWire {
        TaskWire(id: id, agent: agent, instruction: "Task [auto]\n编写方案。\n\nUser request\n" + prompt,
                 status: status, token: nil, result: result, role: role)
    }

    private func fixture(_ tasks: [TaskWire], canContinue: Bool? = true) -> (WorkbenchStore, SnapshotWire) {
        let store = WorkbenchStore(preview: true, persistsIndex: false)
        store.developerMode = false
        store.runs = [run]
        store.selectedRunID = run.id
        var snapshot = SnapshotWire(project: nil, tasks: tasks, edges: [], status: "completed", cursor: 3, approval: nil)
        snapshot.canContinueConversation = canContinue
        store.snapshot = snapshot
        return (store, snapshot)
    }

    @Test func documentDefaultsApplyOnlyToStandaloneTextInStandardFlow() throws {
        let planning = turn(1, "设计一个协作流程")
        let (store, text) = fixture([planning])
        let ui = UIState()
        #expect(text.isStandaloneConversation)
        #expect(!fixture([]).1.isStandaloneConversation)
        #expect(!fixture([planning, turn(2, "implement", role: "code")]).1.isStandaloneConversation)
        #expect(!fixture([turn(1, "integrate", role: nil, agent: "integrator")]).1.isStandaloneConversation)
        let project = try JSONDecoder().decode(SnapshotWire.self, from: Data(#"""
            {"project":{"root":"/repository","base":"abc"},"tasks":[{"id":1,"instruction":"plan","status":"completed","agent":"codex","role":"plan"}],"edges":[],"status":"completed","cursor":1}
            """#.utf8))
        #expect(!project.isStandaloneConversation)
        #expect(ui.showsConversationDocument(runID: run.id, snapshot: text, developerMode: false))
        #expect(!ui.showsConversationDocument(runID: run.id, snapshot: text, developerMode: true))
        ui.setConversationDocument(false, for: run.id)
        #expect(!ui.showsConversationDocument(runID: run.id, snapshot: text, developerMode: false))
        #expect(ui.showsConversationDocument(runID: UUID(), snapshot: text, developerMode: false))
        ui.setConversationDocument(true, for: run.id)
        #expect(!ui.isShowingInspector)
        ui.toggleInspector(in: store)
        #expect(ui.isShowingInspector && store.selectedTaskID == 1)
        ui.setConversationDocument(false, for: run.id)
        #expect(ui.isShowingInspector)
        ui.toggleInspector(in: store)
        #expect(!ui.isShowingInspector)
        ui.mode = .activity
        ui.setConversationDocument(true, for: run.id)
        #expect(!ui.showsConversationDocument(runID: run.id, snapshot: text, developerMode: false))
    }

    @Test func folderHandoffKeepsTheFirstGoalLatestPlanAndRecentClarification() throws {
        let first = turn(1, "设计一个协作流程")
        let plan = "## 人工验收\n\n" + String(repeating: "    确认后再提交\n", count: 300)
        let second = turn(2, "加入人工验收", result: plan)
        let ui = UIState()
        ui.openPlanningHandoff(from: run, turns: [first, second], folder: URL(fileURLWithPath: "/fixture/team"))
        #expect(ui.isPresentingComposer && ui.prefilledOrchestrationMode == "auto")
        #expect(ui.prefilledProjectPath == "/fixture/team" && ui.prefilledRequest.contains("设计一个协作流程"))
        let capsule = try #require(ui.prefilledCapsule)
        #expect(capsule.sourceSessionID == run.id.uuidString && capsule.sourceTitle == run.title)
        #expect(["设计一个协作流程", "加入人工验收", "确认后再提交"].allSatisfy(capsule.distilledSummary.contains))
        #expect(capsule.distilledSummary.hasSuffix(plan))
        #expect(!capsule.distilledSummary.contains("Task ["))
    }

    @Test func longMultibyteHandoffFitsBackendCapsuleLimit() throws {
        let text = String(repeating: "流程\\\"\n", count: 12_000)
        let turns = (1...8).map { turn(Int64($0), text, result: text) }
        let ui = UIState()
        ui.openPlanningHandoff(from: run, turns: turns, folder: URL(fileURLWithPath: "/fixture/team"))
        let capsule = try #require(ui.prefilledCapsule)
        #expect(try JSONEncoder().encode(capsule).count <= 64 * 1024)
        #expect(!capsule.distilledSummary.contains("\u{FFFD}"))
        #expect(capsule.distilledSummary.utf8.count > 20_000)
        #expect(capsule.distilledSummary.contains("流程\\\"\n流程"))
    }

    private func labels(in element: AnyObject) -> String {
        let object = element as? NSObject
        let value = object?.responds(to: NSSelectorFromString("accessibilityValue")) == true
            ? object?.value(forKey: "accessibilityValue") as? String : nil
        var text = [element.accessibilityLabel?(), element.accessibilityTitle?(), value].compactMap { $0 }
        for child in element.accessibilityChildren?() ?? [] { text.append(labels(in: child as AnyObject)) }
        return text.joined(separator: "\n")
    }

    private func presentedLabels<V: View>(_ view: V) -> String {
        let hosted = NSHostingView(rootView: view.environment(\.accessibilityEnabled, true).frame(width: 1000, height: 800))
        hosted.setFrameSize(CGSize(width: 1000, height: 800))
        hosted.layoutSubtreeIfNeeded()
        return labels(in: hosted)
    }

    @Test func documentRendersBothTurnsInOrderAndOffersCopyReplyAndHandoff() throws {
        let (store, snapshot) = fixture([turn(5, "加入人工验收", result: "确认后再提交"), turn(3, "设计一个协作流程")])
        let text = presentedLabels(StandaloneConversationView(store: store, ui: UIState(), run: run, snapshot: snapshot))
        let first = try #require(text.range(of: "设计一个协作流程"))
        let second = try #require(text.range(of: "加入人工验收"))
        #expect(first.lowerBound < second.lowerBound)
        for label in ["第一份方案", "确认后再提交", "发送继续", "选文件夹交给团队落地"] {
            #expect(text.contains(label), "Missing \(label)")
        }
        #expect(!text.contains("Task [") && !text.contains("本机 CLI"))
    }

    @Test func replyCardExposesTheTurnNumberAndCopyActions() {
        let task = turn(5, "加入人工验收", result: "确认后再提交")
        let (store, _) = fixture([task])
        let text = presentedLabels(ConversationTurn(store: store, ui: UIState(), task: task, number: 2))
        for label in ["AGY 助手", "第 2 轮", "复制全文", "复制给 Gemini 解读"] {
            #expect(text.contains(label), "Missing \(label)")
        }
    }

    @Test func liveAndFailedTurnsShowCurrentActivityAndRecoveryActions() {
        let live = turn(1, "开始规划", result: nil, status: "claimed")
        let (store, _) = fixture([live], canContinue: false)
        let step = AgentActivityEventWire(seq: 1, kind: "tool_started", timestamp: "", toolName: "rg")
        store.taskActivityStreams[1] = .init(taskID: 1, attempt: 1, events: [step])
        let ui = UIState()
        let liveText = presentedLabels(ConversationTurn(store: store, ui: ui, task: live, number: 1))
        #expect(liveText.contains(FriendlyActivityCopy.summary(for: step)) && !liveText.contains("复制全文"))

        for (result, action) in [("command not found", "打开设置"), ("timed out", "重试任务")] {
            let failed = turn(1, "开始规划", result: result, status: "failed")
            let text = presentedLabels(ConversationTurn(store: store, ui: ui, task: failed, number: 1))
            #expect(text.contains(action) && !text.contains(result))
        }
    }

    @Test func breadcrumbAndGraphSwitchUseTheWindowMode() {
        let (store, snapshot) = fixture([turn(1, "设计一个协作流程")])
        let ui = UIState()
        let header = RunHeader(store: store, ui: ui, run: run, snapshot: snapshot)
        let standard = presentedLabels(header)
        #expect(standard.contains("自由规划") && standard.contains("文档视图") && standard.contains("流程图"))
        #expect(store.displayProjectName(for: run) == "自由规划")
        store.developerMode = true
        let developer = presentedLabels(header)
        #expect(developer.contains("独立收件箱") && !developer.contains("文档视图"))
        #expect(store.displayProjectName(for: run) == "独立收件箱")
    }
}
