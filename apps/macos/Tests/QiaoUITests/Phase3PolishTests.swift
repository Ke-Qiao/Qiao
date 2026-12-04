import AppKit
import SwiftUI
import Testing
import XCTest
@testable import QiaoKit
@testable import QiaoUI

@MainActor
@Suite("Phase 3 composer, editor, sidebar and settings")
struct Phase3PolishTests {
    @Test func editorLabelsKeepTranslatedTitlesAndCustomIDsReadable() {
        let nodes = [
            ("plan", "agy-cli", "规划", "plan · AGY CLI"),
            ("frontend", "claude", "前端", "frontend · Claude"),
            ("backend", "codex", "后端", "backend · Codex"),
            ("test", "integrator", "集成测试", "test · 集成器"),
            ("report", "agy-cli", "汇报", "report · AGY CLI"),
            ("verify-assets", "codex", "verify-assets", "Codex"),
            ("", "claude", "未命名", "Claude")
        ]
        for (id, agent, title, subtitle) in nodes {
            let labels = NodeNaming.editorLabels(nodeID: id, agent: agent)
            #expect(labels.title == title)
            #expect(labels.subtitle == subtitle)
        }
    }

    @Test func inlineRunStrategyReflectsImportedAndEditedSettings() {
        var draft = PipelineEditorModel(pipeline: PipelinePresets.teamPipeline)
        #expect(!draft.hasCustomRunStrategy)
        #expect(draft.runStrategySummary == "本机 · 关闭重试")
        draft.workerPool = .localOnly
        #expect(!draft.hasCustomRunStrategy)

        draft.workerPool = .auto
        #expect(draft.hasCustomRunStrategy && draft.runStrategySummary == "自动分配 · 关闭重试")
        draft.setAutoHealEnabled(true)
        draft.autoHeal?.maxRevisions = 3
        let imported = PipelineEditorModel(pipeline: draft.toPipelineWire())
        #expect(imported.hasCustomRunStrategy)
        #expect(imported.runStrategySummary == "自动分配 · 最多重试 3 次")

        draft.workerPool = nil
        #expect(draft.hasCustomRunStrategy && draft.runStrategySummary == "本机 · 最多重试 3 次")
        draft.setAutoHealEnabled(false)
        #expect(!draft.hasCustomRunStrategy)
    }

    @Test func keyboardNavigationFollowsTheVisibleSidebar() {
        let store = WorkbenchStore(preview: true, persistsIndex: false)
        let ui = UIState()
        var runs = (0..<9).map { index in
            RunRecord(title: "Check \(index)", databasePath: "/fixture/\(index)", workDirPath: "",
                      projectPath: "/fixture", checkCommand: [])
        }
        runs[1].isPinned = true
        runs[3].isArchived = true
        store.runs = runs
        let sidebar = SidebarView(store: store, ui: ui)
        let visible = [1, 0, 2, 4, 5, 6].map { runs[$0].id }
        #expect(sidebar.visibleRunIDs == visible)
        #expect(SidebarRunDirection.next.target(from: nil, in: visible) == runs[1].id)
        #expect(SidebarRunDirection.previous.target(from: runs[3].id, in: visible) == runs[6].id)
        #expect(SidebarRunDirection.previous.target(from: visible.first, in: visible) == nil)
        #expect(SidebarRunDirection.next.target(from: visible.last, in: visible) == nil)
        #expect(SidebarRunDirection.next.target(from: runs[2].id, in: visible) == runs[4].id)

        store.selectedRunID = runs[8].id
        #expect(sidebar.visibleRunIDs == visible + [runs[8].id])
        ui.sidebarSearchQuery = "Check 3"
        #expect(sidebar.visibleRunIDs == [runs[3].id])
        ui.sidebarFilter = .unread
        #expect(sidebar.visibleRunIDs.isEmpty)
    }

    @Test func selectingARunClosesSessionDetailAndKeepsItsLocalDraft() throws {
        let store = DemoData.makeStore(.review)
        let ui = UIState()
        DemoData.prepareExternalSessionDemo(store: store, ui: ui)
        let session = try #require(ui.selectedExternalSession)
        let drafts = ui.externalSessionDrafts[session.listID]
        let unread = try #require(store.runs.first { $0.isUnread })
        ui.selectSidebarRun(unread.id, in: store)
        #expect(ui.selectedExternalSession == nil && store.selectedRunID == unread.id)
        #expect(store.selectedRun?.isUnread == false)
        #expect(ui.externalSessionDrafts[session.listID] == drafts)
    }

    @Test func settingsSearchOmitsTheRemovedTopologyControl() {
        #expect(!SettingsSearchTopic.allCases.contains { $0.matches("拓扑") })
        #expect(SettingsSearchTopic.models.matches("推理深度"))
    }
}

// AppKit hosting installs process-wide font and appearance state. Keep the window
// measurements in the XCTest runner, separate from the concurrent Swift Testing suites.
@MainActor
final class Phase3LayoutTests: XCTestCase {
    private func descendants<T: NSView>(of view: NSView, matching type: T.Type) -> [T] {
        view.subviews.compactMap { $0 as? T } + view.subviews.flatMap { descendants(of: $0, matching: type) }
    }

    private func host(_ content: some View, width: CGFloat, height: CGFloat) -> NSView {
        let view = NSHostingView(rootView: content.environment(\.accessibilityEnabled, true).frame(width: width, height: height))
        view.setFrameSize(CGSize(width: width, height: height))
        view.layoutSubtreeIfNeeded()
        return view
    }

    // SwiftUI draws these buttons itself, so inspect the enabled state exposed to VoiceOver.
    private func buttonEnabled(_ title: String, in element: AnyObject) -> Bool? {
        if element.accessibilityRole?() == .button,
           element.accessibilityLabel?() == title || element.accessibilityTitle?() == title {
            return element.isAccessibilityEnabled?()
        }
        for child in element.accessibilityChildren?() ?? [] {
            if let enabled = buttonEnabled(title, in: child as AnyObject) { return enabled }
        }
        return nil
    }

    func testAllModelPreferencesFitTheDefaultSettingsWindow() throws {
        let view = host(QiaoSettingsView(store: DemoData.makeStore(.review), initialCategory: .models),
                        width: 820, height: 600)
        let scroll = try XCTUnwrap(descendants(of: view, matching: NSScrollView.self).first)
        let viewport = scroll.contentView.convert(scroll.contentView.bounds, to: view)
        let menus = descendants(of: view, matching: NSPopUpButton.self)
            .filter { $0.title == "CLI 默认" }
        let frames = menus.map { $0.convert($0.bounds, to: view) }
        XCTAssertEqual(frames.count, TaskWire.nativeAgents.count * 2)
        XCTAssertEqual(Set(frames.map(\.midY)).count, TaskWire.nativeAgents.count)
        XCTAssertTrue(frames.allSatisfy { !$0.isEmpty && viewport.contains($0) })
    }

    func testImmediateStartUsesAutoAndKeepsScriptFieldsCollapsed() throws {
        let store = DemoData.makeStore(.running)
        store.developerMode = false
        // Use the product composer with its normal labels and no prior check or pipeline configuration.
        let sheet = ComposerSheet(store: store, initialProjectPath: "/project", initialRequest: "Summarize changes.")
        let view = host(sheet, width: 880, height: 760)
        let choices = descendants(of: view, matching: NSPopUpButton.self)
        let verification = try XCTUnwrap(choices.first { $0.title == CheckMode.auto.title })
        XCTAssertTrue(verification.isEnabled)
        XCTAssertEqual(Set(verification.itemTitles), Set(CheckMode.allCases.map(\.title)))
        XCTAssertTrue(try XCTUnwrap(buttonEnabled("自主编排并运行", in: view)))
        let blank = host(ComposerSheet(store: store, initialProjectPath: "/project", initialRequest: " "),
                         width: 880, height: 760)
        XCTAssertFalse(try XCTUnwrap(buttonEnabled("自主编排并运行", in: blank)))
        let fields = descendants(of: view, matching: NSTextField.self)
        XCTAssertFalse(fields.contains { ($0.placeholderString?.contains("自定义命令") == true) && !$0.isHiddenOrHasHiddenAncestor })
    }

    func testStartDriverEnablesAutoAndAIWithAnEmptyCheckOnAnIntegratorRun() throws {
        let store = WorkbenchStore(preview: true)
        store.snapshot = try JSONDecoder().decode(SnapshotWire.self, from: Data(#"""
        {"cursor":1,"status":"pending","project":{"root":"/fixture/project","base":"baseline","workspace_kind":"folder"},
         "edges":[],"tasks":[{"id":1,"agent":"integrator","status":"queued","instruction":"Verify"}]}
        """#.utf8))
        XCTAssertTrue(store.snapshot?.tasks.first?.isIntegrator == true)
        XCTAssertTrue(store.checkSuggestion(forProjectPath: "/fixture/project").command.isEmpty)
        for mode in [CheckMode.auto, .aiReviewOnly, .custom] {
            let run = RunRecord(title: "Check files", databasePath: "/fixture/run.sqlite", workDirPath: "/fixture/work",
                                projectPath: "/fixture/project", checkCommand: [], checkMode: mode)
            store.runs = [run]
            store.selectedRunID = run.id
            let view = host(StartDriverSheet(store: store, run: run), width: 500, height: 550)
            let picker = try XCTUnwrap(descendants(of: view, matching: NSPopUpButton.self).first { $0.title == mode.title })
            XCTAssertTrue(picker.isEnabled)
            XCTAssertEqual(try XCTUnwrap(buttonEnabled("启动", in: view)), mode != .custom, mode.title)
        }
    }

    func testOptionalTitleIsShownWhenPrefilled() {
        for title in ["", "保留的运行标题"] {
            let sheet = ComposerSheet(store: DemoData.makeStore(.welcome), initialTitle: title)
            let view = host(sheet, width: 880, height: 760)
            let fields = descendants(of: view, matching: NSTextField.self)
            let titleField = fields.first { $0.placeholderString == "默认使用任务目标" && !$0.isHiddenOrHasHiddenAncestor }
            XCTAssertEqual(titleField?.stringValue, title.isEmpty ? nil : title)
        }
    }
}

