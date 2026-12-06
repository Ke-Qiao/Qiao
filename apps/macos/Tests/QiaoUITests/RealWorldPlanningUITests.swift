import AppKit
import SwiftUI
import XCTest
@testable import QiaoKit
@testable import QiaoUI

@MainActor
final class RealWorldPlanningUITests: XCTestCase {
    private func labels(in view: some View) -> String {
        let host = NSHostingView(rootView: view.environment(\.accessibilityEnabled, true).frame(width: 900, height: 780))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 780),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        func read(_ element: AnyObject) -> [String] {
            let object = element as? NSObject
            let value = object?.responds(to: NSSelectorFromString("accessibilityValue")) == true
                ? object?.value(forKey: "accessibilityValue") as? String : nil
            return [element.accessibilityLabel?(), element.accessibilityTitle?(), value].compactMap { $0 }
                + (element.accessibilityChildren?() ?? []).flatMap { read($0 as AnyObject) }
        }
        return read(host).joined(separator: "\n")
    }

    func testHomeAndComposerDistinguishPlanningFromProjectWork() {
        let store = WorkbenchStore(preview: true, persistsIndex: false)
        for developer in [false, true] {
            store.developerMode = developer
            let dashboard = HomeDashboardView(store: store, ui: UIState())
            let home = labels(in: VStack {
                dashboard.planningGuidance
                dashboard.launchActions
            })
            XCTAssertEqual(home.contains("开始规划对话"), !developer, home)
            XCTAssertEqual(home.contains("搭工作流"), !developer)
            XCTAssertEqual(home.contains("未选择文件夹："), !developer)
            let sheet = ComposerSheet(store: store, initialRequest: "想设计一套工作流")
            let composer = labels(in: sheet)
            let preview = labels(in: sheet.autoDesignPreviewCard)
            XCTAssertTrue(composer.contains(developer ? "自主编排并运行" : "开始规划对话"))
            XCTAssertEqual(preview.contains("自由规划对话（支持多轮追问，可随时转交文件夹落地）"), !developer)
            XCTAssertEqual(preview.contains("继续追问或转交落地"), !developer, preview)
        }
    }

    func testInspectorNamesActionsAndReader() {
        let store = WorkbenchStore(preview: true, persistsIndex: false)
        let ui = UIState()
        let first = TaskWire(id: 1, agent: "agy-cli", instruction: "Task [auto]\nPlan", status: "completed", token: nil,
                             result: "## 第一版", role: "plan", nodeKey: "auto")
        let reply = TaskWire(id: 2, agent: "agy-cli", instruction: "Task [reply-2]\nPlan", status: "completed", token: nil,
                             result: "## 第二版", role: "plan", nodeKey: "reply-2")
        var snapshot = SnapshotWire(project: nil, tasks: [first, reply], edges: [.init(from: 1, to: 2)],
                                    status: "completed", cursor: 5, approval: nil)
        snapshot.canContinueConversation = true
        store.snapshot = snapshot
        XCTAssertEqual(NodeNaming.title(for: first), "自主规划")
        XCTAssertEqual(NodeNaming.title(for: reply), "第 2 轮追问")
        let inspector = TaskInspector(store: store, ui: ui, task: reply, snapshot: snapshot)
        store.developerMode = false
        XCTAssertEqual(inspector.headerSubtitle, "AGY 助手 · 方案规划")
        let overview = labels(in: VStack { inspector.completedWorkView; inspector.followUp })
        for action in ["展开阅读", "复制", "给 Gemini 解读", "继续追问", "发送继续"] {
            XCTAssertTrue(overview.contains(action), action + "\n" + overview)
        }
        store.developerMode = true
        XCTAssertEqual(inspector.headerSubtitle, "AGY CLI · 本机 CLI · #2")
        let reader = labels(in: MarkdownReaderSheet(title: "完成的工作内容", markdown: "## 第二版", ui: ui, close: {}))
        for label in ["第二版", "复制", "给 Gemini 解读", "完成"] { XCTAssertTrue(reader.contains(label), label) }
    }

    func testExpandOpensAResizableReader() async throws {
        let header = MarkdownResultHeader(title: "完成的工作内容", markdown: "## 第二版", ui: UIState())
        let controller = NSHostingController(rootView: header.environment(\.accessibilityEnabled, true).frame(width: 380))
        let host = controller.view
        let window = NSWindow(contentRect: .init(x: 0, y: 0, width: 400, height: 200),
                              styleMask: [.titled, .resizable], backing: .buffered, defer: false)
        window.contentViewController = controller
        window.setFrameOrigin(.init(x: -30_000, y: -30_000))
        window.makeKeyAndOrderFront(nil)
        defer { window.orderOut(nil) }
        host.layoutSubtreeIfNeeded()
        func press(_ title: String, in element: AnyObject) -> Bool {
            if element.accessibilityRole?() == .button,
               element.accessibilityLabel?() == title || element.accessibilityTitle?() == title {
                return element.accessibilityPerformPress?() == true
            }
            return (element.accessibilityChildren?() ?? []).contains { press(title, in: $0 as AnyObject) }
        }
        XCTAssertTrue(press("展开阅读", in: host))
        func visibleReader() -> NSWindow? {
            NSApp.windows.first { $0.isVisible && $0.title == "完成的工作内容" }
        }
        let deadline = Date.now.addingTimeInterval(2)
        while visibleReader() == nil && Date.now < deadline { try await Task.sleep(for: .milliseconds(20)) }
        let sheet = try XCTUnwrap(visibleReader())
        XCTAssertTrue(sheet.styleMask.contains(.resizable))
        let openedWidth = sheet.frame.width
        XCTAssertGreaterThan(openedWidth, 700)
        XCTAssertGreaterThan(sheet.contentMaxSize.width, openedWidth)
        sheet.setContentSize(.init(width: 640, height: 420))
        XCTAssertLessThan(sheet.frame.width, openedWidth)
        XCTAssertGreaterThanOrEqual(sheet.frame.width, sheet.contentMinSize.width)
        XCTAssertTrue(press("完成", in: try XCTUnwrap(sheet.contentView)))
        let dismissDeadline = Date.now.addingTimeInterval(2)
        while sheet.isVisible && Date.now < dismissDeadline { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertFalse(sheet.isVisible)
    }
}
