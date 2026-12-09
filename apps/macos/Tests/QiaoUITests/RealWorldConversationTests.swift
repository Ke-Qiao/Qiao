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

    private func question(_ id: Int64, taskID: Int64, status: String = "pending") -> TaskQuestionCardWire {
        .init(id: id, taskID: taskID, attempt: 1, status: status, title: "确认范围 \(id)", allowSkip: true,
              questions: [.init(id: "scope", question: "选择哪个范围？", options: [.init(label: "本地"), .init(label: "全部")])],
              askedAtMs: 1)
    }

    @Test func documentAndFloatingBarHandOffPendingQuestionsAndShortcut() {
        let task = turn(1, "选择范围", result: nil, status: "claimed")
        let other = turn(2, "选择平台", result: nil, status: "claimed")
        let (store, original) = fixture([task, other], canContinue: false)
        var snap = original
        let first = question(10, taskID: task.id), second = question(11, taskID: other.id)
        snap.pendingQuestions = [first, second]
        store.snapshot = snap
        let ui = UIState()
        let surface = RunView(store: store, ui: ui, run: run, snapshot: snap)
        #expect(surface.floatingQuestions.isEmpty)
        #expect(ui.documentShortcutQuestion(in: snap, runID: run.id) == first.id)
        ui.questionPresentation.focus(questionID: second.id, runID: run.id)
        #expect(ui.documentShortcutQuestion(in: snap, runID: run.id) == second.id)
        ui.selectAgent(other.id, in: store)
        #expect(ui.inspectorHandlesQuestionShortcut(second, in: store))
        #expect(!ui.inspectorHandlesQuestionShortcut(first, in: store))

        ui.setConversationDocument(false, for: run.id)
        #expect(surface.floatingQuestions == [first, second])
        #expect(!ui.inspectorHandlesQuestionShortcut(second, in: store))
        ui.questionPresentation.toggleExpanded(in: run.id)
        #expect(ui.inspectorHandlesQuestionShortcut(second, in: store))
        ui.inspectorTab = .history
        #expect(!ui.inspectorHandlesQuestionShortcut(second, in: store))
    }

    @Test func questionAlertsOpenTheChosenCardInTheCurrentViewAndRun() throws {
        let live = turn(1, "澄清", result: nil, status: "claimed")
        let parallel = turn(2, "范围", result: nil, status: "claimed")
        let (store, original) = fixture([live, parallel])
        var snap = original
        snap.pendingQuestions = [question(10, taskID: live.id), question(11, taskID: parallel.id)]
        store.snapshot = snap
        let ui = UIState()
        ui.setConversationDocument(false, for: run.id)
        let header = RunHeader(store: store, ui: ui, run: run, snapshot: snap)
        let surface = RunView(store: store, ui: ui, run: run, snapshot: snap)
        #expect(header.attentions.allSatisfy { !$0.id.hasPrefix("question-") })
        for mode in [FlowMode.flow, .activity, .flight] {
            ui.mode = mode
            ui.questionPresentation.toggleExpanded(in: run.id)
            #expect(!ui.questionPresentation.isExpanded(in: run.id))
            let action = try #require(header.attentions.first { $0.id == "question-11" && $0.actionTitle == "去回答" })
            action.action?()
            #expect(ui.mode == mode && ui.questionPresentation.isExpanded(in: run.id))
            #expect(ui.questionPresentation.selectedID(in: run.id) == 11 && surface.floatingQuestions.count == 2)
        }
        let stale = try #require(header.attentions.first { $0.id == "question-10" })
        let differentRun = UUID()
        store.selectedRunID = differentRun
        stale.action?()
        #expect(ui.questionPresentation.selectedID(in: differentRun) == nil)
        #expect(ui.questionPresentation.selectedID(in: run.id) == 11)
    }

    @Test func pendingCardTakesPriorityOverApprovalAndHistoryOmitsCancelledQuestions() {
        let live = turn(1, "澄清", result: nil, status: "claimed")
        let integrator = turn(2, "合入", role: nil, agent: "integrator")
        let (store, original) = fixture([live, integrator])
        var snap = original
        snap.activeReviewRevision = 1
        snap.activeReviewTaskID = integrator.id
        let card = question(10, taskID: live.id)
        snap.pendingQuestions = [card]
        store.snapshot = snap
        let ui = UIState()
        let surface = RunView(store: store, ui: ui, run: run, snapshot: snap)
        #expect(surface.floatingQuestions == [card] && surface.readyIntegrator == nil)
        snap.pendingQuestions = []
        store.runQuestions = [question(7, taskID: live.id, status: "answered"), question(8, taskID: live.id, status: "skipped"),
                              question(9, taskID: live.id, status: "cancelled"), question(10, taskID: integrator.id, status: "answered")]
        #expect(store.answeredQuestions(for: live.id).map(\.id) == [7, 8])
        let resumed = RunView(store: store, ui: ui, run: run, snapshot: snap)
        #expect(resumed.floatingQuestions.isEmpty && resumed.readyIntegrator?.id == integrator.id)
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

    private func firstScrollView(in view: NSView) -> NSScrollView? {
        if let scroll = view as? NSScrollView { return scroll }
        for subview in view.subviews {
            if let found = firstScrollView(in: subview) { return found }
        }
        return nil
    }

    @Test func answeringTallQuestionAfterScrollingKeepsTurnVisibleWithoutBlankViewport() async throws {
        let live = turn(1, "给我设计一套工作流", result: nil, status: "claimed")
        let (store, _) = fixture([live], canContinue: false)
        let questions = (1...4).map { idx in
            QuestionItemWire(
                id: "q\(idx)",
                question: "第 \(idx) 个确认问题？",
                options: [
                    .init(label: "推荐方案 \(idx)", description: "补充描述 \(idx)", recommended: true),
                    .init(label: "备选方案 \(idx)", description: "另一套思路 \(idx)"),
                    .init(label: "自定义方案 \(idx)", description: "按需调整 \(idx)"),
                ]
            )
        }
        let pending = TaskQuestionCardWire(
            id: 42, taskID: live.id, attempt: 1, status: "pending", title: "明确工作流设计方向",
            allowSkip: true, questions: questions, askedAtMs: 1
        )
        let answered = TaskQuestionCardWire(
            id: 42, taskID: live.id, attempt: 1, status: "answered", title: "明确工作流设计方向",
            allowSkip: true, questions: questions,
            answers: questions.map { .init(questionID: $0.id, selectedLabels: ["推荐方案 \($0.id.dropFirst())"]) },
            askedAtMs: 1, answeredAtMs: 2
        )
        var pendingSnap = SnapshotWire(project: nil, tasks: [live], edges: [], status: "running", cursor: 3, approval: nil)
        pendingSnap.canContinueConversation = false
        pendingSnap.pendingQuestions = [pending]
        store.snapshot = pendingSnap
        store.taskActivityStreams[live.id] = .init(
            taskID: live.id, attempt: 1,
            events: [AgentActivityEventWire(seq: 1, kind: "message", timestamp: "")]
        )

        struct Harness: View {
            let store: WorkbenchStore
            let ui: UIState
            let run: RunRecord
            var body: some View {
                if let snap = store.snapshot {
                    StandaloneConversationView(store: store, ui: ui, run: run, snapshot: snap)
                }
            }
        }

        let ui = UIState()
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 520),
                              styleMask: [.titled], backing: .buffered, defer: false)
        let hosted = NSHostingView(rootView: Harness(store: store, ui: ui, run: run)
            .environment(\.accessibilityEnabled, true)
            .frame(width: 900, height: 520))
        hosted.frame = NSRect(x: 0, y: 0, width: 900, height: 520)
        window.contentView = hosted
        hosted.layoutSubtreeIfNeeded()
        try await Task.sleep(for: .milliseconds(50))
        hosted.layoutSubtreeIfNeeded()

        let scrollView = try #require(firstScrollView(in: hosted))
        if let doc = scrollView.documentView {
            let maxY = max(0, doc.bounds.height - scrollView.contentView.bounds.height)
            #expect(maxY > 100, "Tall 4-question card should overflow a 520pt viewport")
            scrollView.contentView.scroll(to: NSPoint(x: 0, y: maxY))
            scrollView.reflectScrolledClipView(scrollView.contentView)
        }

        // Simulate submitting the card: pending card collapses into compact answered summary.
        var afterSnap = pendingSnap
        afterSnap.pendingQuestions = []
        store.snapshot = afterSnap
        store.runQuestions = [answered]
        try await Task.sleep(for: .milliseconds(50))
        hosted.layoutSubtreeIfNeeded()
        try await Task.sleep(for: .milliseconds(50))
        hosted.layoutSubtreeIfNeeded()

        #expect(scrollView.documentVisibleRect.minY <= 1)
        let afterHeight = try #require(scrollView.documentView?.bounds.height)
        #expect(afterHeight >= 150 && afterHeight < 520)

        // Verify the rendered viewport actually paints the collapsed turn rather than a blank canvas.
        let rep = try #require(hosted.bitmapImageRepForCachingDisplay(in: hosted.bounds))
        hosted.cacheDisplay(in: hosted.bounds, to: rep)
        let bg = rep.colorAt(x: 4, y: 4)?.usingColorSpace(.sRGB)
        var paintedSamples = 0
        for y in stride(from: 30, to: 260, by: 8) {
            for x in stride(from: 80, to: 820, by: 16) {
                if let sample = rep.colorAt(x: x, y: y)?.usingColorSpace(.sRGB), let bg,
                   abs(sample.redComponent - bg.redComponent)
                    + abs(sample.greenComponent - bg.greenComponent)
                    + abs(sample.blueComponent - bg.blueComponent) > 0.04 {
                    paintedSamples += 1
                }
            }
        }
        #expect(paintedSamples > 50, "Viewport should paint the answered turn instead of a blank canvas")

        let turnText = presentedLabels(ConversationTurn(store: store, ui: ui, task: live, number: 1))
        for expected in ["给我设计一套工作流", "已确认：明确工作流设计方向", "整理阶段说明"] {
            #expect(turnText.contains(expected), "Missing \(expected) after collapsing question card")
        }
    }
}
