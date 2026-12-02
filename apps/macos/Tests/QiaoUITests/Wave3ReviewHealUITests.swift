import PDFKit
import SwiftUI
import Testing
@testable import QiaoKit
@testable import QiaoUI

@Suite("Wave 3 review and auto-heal UI")
@MainActor
struct Wave3ReviewHealUITests {
    private func decode<T: Decodable>(_ type: T.Type, _ json: String) throws -> T {
        try JSONDecoder().decode(type, from: Data(json.utf8))
    }

    /// Read the text actually drawn by SwiftUI, including nested cards and repeated timeline rows.
    private func renderedText(_ view: some View) throws -> String {
        let renderer = ImageRenderer(content: view.environment(\.locale, Locale(identifier: "zh_CN"))
            .frame(width: 360).fixedSize(horizontal: false, vertical: true))
        let data = NSMutableData()
        let consumer = try #require(CGDataConsumer(data: data))
        renderer.render { size, draw in
            var box = CGRect(origin: .zero, size: size)
            guard let context = CGContext(consumer: consumer, mediaBox: &box, nil) else { return }
            context.beginPDFPage(nil)
            draw(context)
            context.endPDFPage()
            context.closePDF()
        }
        let text = try #require(PDFDocument(data: data as Data)?.string)
        // PDFKit can emit a Kangxi radical for the same displayed Chinese glyph.
        return text.precomposedStringWithCompatibilityMapping.filter { !$0.isWhitespace }
    }

    @Test func verdictCardDrawsEveryFindingAndBothPillStates() throws {
        let record = try decode(ReviewVerdictWire.self, """
        {"task_id":8,"attempt":2,"created_at":"now","verdict":"changes_requested","summary":"Check all inputs",
         "findings":[{"file":"src/array.rs","line":42,"severity":"critical","target_node":"backend","comment":"Bounds check"},
                     {"file":"ui.swift","line":13,"severity":"major","target_node":"frontend","comment":"Label required"},
                     {"file":"example.md","line":1,"severity":"minor","comment":"Update example"}]}
        """)
        #expect(ReviewVerdictPill(record: record).title == "↺ 请求修改 (3)")
        let text = try renderedText(ReviewVerdictView(record: record))
        for visible in ["请求修改(3)", "第2次审查", "Checkallinputs", "严重", "主要", "次要",
                        "src/array.rs:42", "ui.swift:13", "example.md:1", "backend", "frontend",
                        "Boundscheck", "Labelrequired", "Updateexample"] {
            #expect(text.contains(visible))
        }
        let approval = try decode(ReviewVerdictWire.self,
            #"{"task_id":8,"attempt":3,"created_at":"later","verdict":"approve","summary":"Verified","findings":[]}"#)
        #expect(ReviewVerdictPill(record: approval).title == "✓ 审查通过")
        #expect(try renderedText(ReviewVerdictView(record: approval)).contains("Verified"))
    }

    @Test func timelineGroupsTargetsAndExplainsTheBackendStopReason() throws {
        let status = try decode(HealStatusWire.self, """
        {"policy":{"max_revisions":3,"max_tokens":1000},"rounds_used":2,"tokens_used":87,
         "usage_complete":false,"budget_exhausted":true,"exhausted_reason":"usage_unknown","ledger":[
         {"round":1,"trigger_task_id":6,"trigger_attempt":1,"trigger_kind":"check_failure","target_task_id":2,
          "revised_attempt":2,"tokens_used_snapshot":45,"feedback_summary":"Fix bounds","created_at":"then"},
         {"round":1,"trigger_task_id":6,"trigger_attempt":1,"trigger_kind":"check_failure","target_task_id":3,
          "revised_attempt":3,"tokens_used_snapshot":45,"feedback_summary":"Fix label","created_at":"then"},
         {"round":2,"trigger_task_id":7,"trigger_attempt":2,"trigger_kind":"review_reject","target_task_id":2,
          "revised_attempt":3,"tokens_used_snapshot":86,"feedback_summary":"Retest","created_at":"later"}]}
        """)
        let tasks = try decode([TaskWire].self, """
        [{"id":2,"agent":"codex","instruction":"Code","node_key":"api","status":"queued"},
         {"id":3,"agent":"claude","instruction":"Task [frontend]\\nCode","status":"queued"}]
        """)
        #expect(status.isVisible)
        let text = try renderedText(AutoHealStatusView(status: status, tasks: tasks))
        for visible in ["自动重试2/3", "重试次数已用完", "用量上报不完整", "第1轮", "第2轮", "测试失败", "审查打回",
                        "#6", "#7", "api#2", "frontend#3", "第3次尝试", "启动时Token45", "启动时Token86",
                        "Fixbounds", "Fixlabel", "Retest"] {
            #expect(text.contains(visible))
        }
        #expect(text.components(separatedBy: "第1轮").count == 2)
        let lastRound = try decode(HealStatusWire.self, """
        {"policy":{"max_revisions":1},"rounds_used":1,"tokens_used":9,"usage_complete":true,"budget_exhausted":false,"ledger":[]}
        """)
        let badge = try renderedText(AutoHealCapsule(status: lastRound))
        #expect(badge.contains("自动重试1/1") && !badge.contains("已用完"))
        let disabled = try decode(HealStatusWire.self, """
        {"policy":null,"rounds_used":0,"tokens_used":0,"usage_complete":true,"budget_exhausted":false,"ledger":[]}
        """)
        #expect(!disabled.isVisible)
    }

    @Test func editorPreservesBoundsWhenToggledAndAssignsReviewToMCPAndNativeNodes() throws {
        var model = PipelineEditorModel(pipeline: PipelinePresets.dynamicDispatchPipeline())
        #expect(model.toPipelineWire().autoHeal == nil)
        model.setAutoHealEnabled(true)
        #expect(model.autoHeal?.maxRevisions == 1)
        model.autoHeal?.maxRevisions = 5
        model.tokenLimitText = String(UInt64.max)
        model.tokenLimitText += "0"
        #expect(model.invalidTokenLimit != nil && model.autoHeal?.maxTokens == UInt64.max)
        model.tokenLimitText = ""
        #expect(model.invalidTokenLimit == nil && model.autoHeal?.maxTokens == nil)
        model.tokenLimitText = "120000"
        model.autoHeal?.minSeverity = .critical
        model.autoHeal?.onCheckFailure = false
        let policy = try #require(model.autoHeal)
        model.setAutoHealEnabled(false)
        #expect(model.toPipelineWire().autoHeal == nil)
        model.setAutoHealEnabled(true)
        #expect(model.toPipelineWire().autoHeal == policy)
        model.setRole(at: 0, to: "review")
        for agent in ["claude", "agy", "custom-host", "chatgpt-web", "codex"] {
            model.setAgent(at: 0, to: agent)
            let node = model.toPipelineWire().nodes[0]
            #expect(node.agent == agent && node.role == "review" && node.dispatch == nil)
        }
        model.setAgent(at: 0, to: "integrator")
        #expect(model.toPipelineWire().nodes[0].role == nil)
        #expect(PipelineEditorModel(pipeline: model.toPipelineWire()).autoHeal == policy)
    }

    @Test func flowHeaderShowsTheBudgetBeforeTheFirstRoundAndAfterHistoricalRounds() throws {
        let store = WorkbenchStore(preview: true)
        let run = RunRecord(title: "Fixture", databasePath: "/fixture", workDirPath: "/work", projectPath: nil, checkCommand: [])
        let snapshot = try decode(SnapshotWire.self, #"{"tasks":[],"edges":[],"status":"pending","cursor":0}"#)
        let header = RunHeader(store: store, ui: UIState(), run: run, snapshot: snapshot)
        func status(policy: String, rounds: Int) throws -> HealStatusWire {
            try decode(HealStatusWire.self, """
            {"policy":\(policy),"rounds_used":\(rounds),"tokens_used":0,"usage_complete":true,"budget_exhausted":false,"ledger":[]}
            """)
        }
        store.healStatus = try status(policy: #"{"max_revisions":5,"on_check_failure":true}"#, rounds: 0)
        #expect(try renderedText(header).contains("自动重试0/5"))
        store.healStatus = try status(policy: "null", rounds: 2)
        #expect(try renderedText(header).contains("自动重试2/—"))
        store.healStatus = try status(policy: "null", rounds: 0)
        #expect(try !renderedText(header).contains("自动重试"))
    }

    @Test func currentAttemptAndBackendGateControlReviewAndDelivery() throws {
        let store = WorkbenchStore(preview: true)
        var snapshot = try decode(SnapshotWire.self, """
        {"tasks":[{"id":2,"agent":"integrator","instruction":"Test","status":"completed"},
                  {"id":3,"agent":"agy","role":"review","instruction":"Read","status":"completed"}],
         "edges":[],"status":"completed","cursor":4,"active_review_revision":1,"active_review_task_id":2,"review_gate_passed":false}
        """)
        let task = try #require(snapshot.tasks.last)
        store.reviewVerdicts = try decode([ReviewVerdictWire].self, """
        [{"verdict":"approve","summary":"Previous revision","findings":[],"task_id":3,"attempt":1,"created_at":"now"}]
        """)
        store.taskAttempts[3] = [.init(number: 2, status: "completed")]
        #expect(store.currentVerdict(for: task) == nil)
        #expect(snapshot.approvalTask(events: []) == nil)
        snapshot.reviewGatePassed = true
        #expect(snapshot.approvalTask(events: [])?.id == 2)
        snapshot.reviewGatePassed = nil
        #expect(snapshot.approvalTask(events: [])?.id == 2)
    }
}
