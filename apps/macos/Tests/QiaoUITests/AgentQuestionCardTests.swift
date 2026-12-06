import AppKit
import SwiftUI
import Testing
@testable import QiaoKit
@testable import QiaoUI

@MainActor
@Suite("Agent question cards", .serialized)
struct AgentQuestionCardTests {
    let storage = QuestionItemWire(id: "storage", question: "使用哪种数据库？", multiSelect: false, options: [
        .init(label: "SQLite", description: "保存在本机", recommended: true), .init(label: "PostgreSQL")
    ])
    let targets = QuestionItemWire(id: "targets", question: "覆盖哪些平台？", multiSelect: true, options: [
        .init(label: "Mac", recommended: true), .init(label: "iPad"), .init(label: "iPhone", recommended: true)
    ])

    @Test func singleAndMultiSelectionsAreIndependent() {
        var draft = QuestionDraftState()
        draft.toggleOption("SQLite", for: storage)
        draft.toggleOption("PostgreSQL", for: storage)
        draft.toggleOption("Mac", for: targets)
        draft.toggleOption("iPad", for: targets)
        draft.toggleOption("Mac", for: targets)
        #expect(draft.selectedLabels[storage.id] == ["PostgreSQL"])
        #expect(draft.selectedLabels[targets.id] == ["iPad"])
        #expect(draft.answeredCount(for: [storage, targets]) == 2)
    }

    @Test func recommendationsIncludeFallbackAndKeepWrittenContext() {
        let fallback = QuestionItemWire(id: "env", question: "首选环境？", multiSelect: false,
                                       options: [.init(label: "测试环境"), .init(label: "演示环境")])
        let items = [storage, targets, fallback]
        var draft = QuestionDraftState()
        draft.customText[targets.id] = "  包含离线操作。\n"
        draft.applyRecommendedDefaults(for: items)
        #expect(draft.isReadyToSubmit(for: items))
        #expect(draft.buildAnswers(for: items) == [
            .init(questionID: storage.id, selectedLabels: ["SQLite"]),
            .init(questionID: targets.id, selectedLabels: ["Mac", "iPhone"], customText: "包含离线操作。"),
            .init(questionID: fallback.id, selectedLabels: ["测试环境"])
        ])
    }

    @Test func customTextAloneCountsAfterTrimming() {
        var draft = QuestionDraftState()
        draft.customText[storage.id] = " \n "
        #expect(!draft.isReadyToSubmit(for: [storage]))
        draft.customText[storage.id] = "  DuckDB\n"
        #expect(draft.answeredCount(for: [storage, targets]) == 1)
        #expect(!draft.isReadyToSubmit(for: [storage, targets]))
        #expect(draft.isReadyToSubmit(for: [storage]))
        #expect(draft.buildAnswers(for: [storage]) == [.init(questionID: "storage", customText: "DuckDB")])
    }

    private func card(_ id: Int64, task: Int64, title: String, status: String = "pending",
                      allowSkip: Bool = true) -> TaskQuestionCardWire {
        let answers: [QuestionAnswerWire]? = status == "answered"
            ? [.init(questionID: "storage", selectedLabels: ["SQLite"], customText: "需要离线使用")]
            : (status == "skipped" ? [] : nil)
        return .init(id: id, taskID: task, attempt: 1, status: status, title: title, allowSkip: allowSkip,
                     questions: [storage], answers: answers, askedAtMs: 100, answeredAtMs: status == "pending" ? nil : 200)
    }

    private func fixture(standalone: Bool = false) -> (WorkbenchStore, UIState, RunRecord, SnapshotWire) {
        let store = WorkbenchStore(preview: true, persistsIndex: false)
        let run = RunRecord(title: "规划测试", databasePath: "/fixture/run.sqlite", workDirPath: "/fixture/work",
                            projectPath: standalone ? nil : "/fixture/repo", checkCommand: [])
        func task(_ id: Int64, _ agent: String, _ instruction: String, _ role: String) -> TaskWire {
            .init(id: id, agent: agent, instruction: instruction, status: "claimed", token: nil, result: nil, role: role)
        }
        let tasks = standalone ? [task(1, "agy-cli", "规划离线工具", "plan")] :
            [task(2, "codex", "数据库迁移", "code"), task(3, "claude", "接口鉴权", "code")]
        let project = run.projectPath.map { ProjectWire(root: $0, base: "abcdef1", branch: "main") }
        var snap = SnapshotWire(project: project, tasks: tasks, edges: [], status: "running", cursor: 3, approval: nil)
        snap.pendingQuestions = standalone ? [card(4, task: 1, title: "选择本轮范围")] :
            [card(6, task: 2, title: "迁移前确认"), card(7, task: 3, title: "鉴权前确认", allowSkip: false)]
        store.developerMode = false
        store.runs = [run]
        store.selectedRunID = run.id
        store.snapshot = snap
        store.runQuestions = [card(1, task: tasks[0].id, title: "上轮选择", status: "answered")] + snap.activePendingQuestions
        return (store, UIState(), run, snap)
    }

    // Inspect controls after SwiftUI has laid them out, including AppKit-backed text fields.
    private func host(_ content: some View, dark: Bool, width: CGFloat) -> NSWindow {
        let controller = NSHostingController(rootView: content.environment(\.colorScheme, dark ? .dark : .light)
            .environment(\.accessibilityEnabled, true).frame(width: width, height: 950))
        let window = NSWindow(contentRect: .init(x: 0, y: 0, width: width, height: 950),
                              styleMask: [.titled, .resizable], backing: .buffered, defer: false)
        window.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        window.isReleasedWhenClosed = false
        window.contentViewController = controller
        window.setFrameOrigin(.init(x: -30_000, y: -30_000))
        window.makeKeyAndOrderFront(nil)
        controller.view.layoutSubtreeIfNeeded()
        window.displayIfNeeded()
        return window
    }

    private func elements(in window: NSWindow) -> [AnyObject] {
        guard let view = window.contentViewController?.view else { return [] }
        view.layoutSubtreeIfNeeded()
        var seen = Set<ObjectIdentifier>()
        var result: [AnyObject] = []
        func collect(_ element: AnyObject) {
            guard seen.insert(ObjectIdentifier(element)).inserted else { return }
            result.append(element)
            for child in element.accessibilityChildren?() ?? [] { collect(child as AnyObject) }
        }
        collect(view)
        // A native scroll area can expose only the AppKit fields as children. Its
        // rendered SwiftUI controls still participate in accessibility hit testing.
        for area in result where area.accessibilityRole?() == .scrollArea {
            guard let bounds = area.accessibilityFrame?() else { continue }
            for y in stride(from: bounds.minY + 2, to: bounds.maxY, by: 10) {
                for x in stride(from: bounds.minX + 4, to: bounds.maxX, by: 24) {
                    var hit = view.accessibilityHitTest(.init(x: x, y: y)) as AnyObject?
                    while let element = hit, !seen.contains(ObjectIdentifier(element)) {
                        collect(element)
                        hit = element.accessibilityParent?() as AnyObject?
                    }
                }
            }
        }
        return result
    }

    private func labels(_ element: AnyObject) -> String {
        let object = element as? NSObject
        let values = ["accessibilityValue", "accessibilityPlaceholderValue"].compactMap { key -> String? in
            guard object?.responds(to: NSSelectorFromString(key)) == true else { return nil }
            return object?.value(forKey: key) as? String
        }
        return ([element.accessibilityLabel?(), element.accessibilityTitle?()].compactMap { $0 } + values)
            .joined(separator: " ")
    }

    private func text(_ window: NSWindow) -> String {
        elements(in: window).map { labels($0) }.joined(separator: "\n")
    }

    private func press(_ fragment: String, in window: NSWindow) throws {
        let button = try #require(elements(in: window).first {
            [.button, .disclosureTriangle].contains($0.accessibilityRole?()) && labels($0).contains(fragment)
        }, "Missing \(fragment) in \(text(window))")
        #expect(button.accessibilityPerformPress?() == true)
        window.contentView?.layoutSubtreeIfNeeded()
    }

    @Test(arguments: [false, true], [CGFloat(340), 800])
    func pendingAndAnsweredCardsRender(dark: Bool, width: CGFloat) throws {
        let (store, ui, _, snap) = fixture()
        let pending = snap.activePendingQuestions[0]
        let view = host(AgentQuestionCard(store: store, card: pending, agent: "codex",
                                          presentation: ui.questionPresentation), dark: dark, width: width)
        defer { view.close() }
        let before = text(view)
        for label in ["Codex", pending.title, "使用哪种数据库", "SQLite", "保存在本机", "单选", "采用推荐项", "提交并继续运行", "跳过，按默认继续"] {
            #expect(before.contains(label), "Missing \(label) in \(before)")
        }
        try press("采用推荐项", in: view)
        #expect(text(view).contains("1/1"))

        let history = host(AnsweredQuestionSummaryCard(card: store.runQuestions[0]), dark: dark, width: width)
        defer { history.close() }
        #expect(text(history).contains("已确认") && !text(history).contains("需要离线使用"))
        try press("上轮选择", in: history)
        #expect(text(history).contains("SQLite") && text(history).contains("需要离线使用"))
        #expect(!text(history).contains("提交并继续运行"))
        let skipped = host(AnsweredQuestionSummaryCard(card: card(2, task: 2, title: "跳过示例", status: "skipped")),
                           dark: dark, width: width)
        defer { skipped.close() }
        #expect(text(skipped).contains("已跳过，按默认继续"))
    }

    @Test(arguments: [false, true], [CGFloat(340), 800])
    func concurrentTabsKeepDraftAndCollapse(dark: Bool, width: CGFloat) throws {
        let (store, ui, _, snap) = fixture()
        let view = host(FloatingQuestionBar(store: store, cards: snap.activePendingQuestions, presentation: ui.questionPresentation),
                        dark: dark, width: width)
        defer { view.close() }
        #expect(text(view).contains("迁移前确认"))
        try press("采用推荐项", in: view)
        try press("Claude", in: view)
        #expect(text(view).contains("鉴权前确认") && text(view).contains("0/1"))
        #expect(!text(view).contains("跳过，按默认继续"))
        try press("Codex", in: view)
        #expect(text(view).contains("1/1"))
        try press("收起", in: view)
        #expect(!text(view).contains("提交并继续运行"))
        try press("展开", in: view)
        #expect(text(view).contains("提交并继续运行"))
    }

    @Test(arguments: [false, true])
    func failedSubmitOrSkipKeepsTheCardAndShowsTheError(skipped: Bool) async throws {
        let (store, ui, run, snap) = fixture()
        let pending = snap.activePendingQuestions[0]
        let view = host(AgentQuestionCard(store: store, card: pending, agent: "codex",
                                          presentation: ui.questionPresentation), dark: false, width: 420)
        defer { view.close() }
        let submit = try #require(elements(in: view).first { labels($0).contains("提交并继续运行") })
        #expect(submit.isAccessibilityEnabled?() == false)
        if !skipped { try press("采用推荐项", in: view) }
        try press(skipped ? "跳过，按默认继续" : "提交并继续运行", in: view)
        let deadline = ContinuousClock.now.advanced(by: .seconds(2))
        while ui.questionPresentation.error(for: pending.id, runID: run.id) == nil && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(10))
        }
        #expect(text(view).contains("请先连接运行"))
        #expect(store.snapshot?.activePendingQuestions.contains(pending) == true)
        let draft = ui.questionPresentation.draft(for: pending.id, runID: run.id)
        #expect(draft.answeredCount(for: pending.questions) == (skipped ? 0 : 1))
    }

    @Test(arguments: [false, true], [CGFloat(380), 900])
    func planningFlowAndInspectorPresentMatchingCards(dark: Bool, width: CGFloat) {
        let (planning, ui, run, turn) = fixture(standalone: true)
        let conversation = host(StandaloneConversationView(store: planning, ui: ui, run: run, snapshot: turn),
                                dark: dark, width: width)
        defer { conversation.close() }
        let document = text(conversation)
        for label in ["选择本轮范围", "上轮选择", "提交并继续运行", "请先回答上方确认卡"] {
            #expect(document.contains(label), "Missing \(label) in \(document)")
        }
        let (store, projectUI, _, snap) = fixture()
        let flow = host(FlowView(store: store, ui: projectUI, snapshot: snap), dark: dark, width: width)
        defer { flow.close() }
        #expect(text(flow).contains("等你回答"))
        let inspector = host(TaskInspector(store: store, ui: projectUI, task: snap.tasks[0], snapshot: snap),
                             dark: dark, width: width)
        defer { inspector.close() }
        let overview = text(inspector)
        for label in ["迁移前确认", "上轮选择", "提交并继续运行"] {
            #expect(overview.contains(label), "Missing \(label) in \(overview)")
        }
        #expect(!overview.contains("鉴权前确认"))
        projectUI.inspectorTab = .history
        #expect(text(inspector).contains("上轮选择") && !text(inspector).contains("提交并继续运行"))
    }

    @Test func sidebarAndMenuTargetPendingQuestionsEvenWithOtherAlerts() {
        let (_, _, original, snap) = fixture()
        var run = original
        run.updateStatus(snapshot: snap, driver: nil, models: nil, sessions: [])
        run.sidebarStatus.awaitingModel = true
        #expect(SidebarRunFilter.needsAttention.matches(run))
        #expect(RunIndicator.of(run).label?.hasPrefix("待回答") == true)
        let actions = MenuBarRunSummary(runs: [run]).attention.filter { $0.item.kind == .question }
        #expect(actions.map(\.target.taskID) == [2, 3])
        #expect(actions.allSatisfy { $0.target.runID == run.id })
    }
}
