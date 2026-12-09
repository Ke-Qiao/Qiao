import AppKit
import SwiftUI
import Testing
import XCTest
@testable import QiaoKit
@testable import QiaoUI

@Suite("Phase 4 replay labels", .serialized)
@MainActor
struct Phase4PolishTests {
    @Test func replayTranslatesKnownNodesAndKeepsCustomNamesOnLaterAttempts() throws {
        let data = Data(#"""
        [
          {"task_id":2,"agent":"claude","node_slug":"frontend","attempt":1,"status":"completed",
           "wait_ms":0,"active_ms":50,"activity_count":0},
          {"task_id":3,"agent":"codex","node_slug":"audit-assets","attempt":2,"status":"completed",
           "wait_ms":0,"active_ms":70,"activity_count":0}
        ]
        """#.utf8)
        let spans = try JSONDecoder().decode([TimelineSpanWire].self, from: data)
        #expect(spans.map(\.attemptLabel) == ["前端 · 第 1 次", "audit-assets · 第 2 次"])
    }
}

@MainActor
final class Phase4LayoutTests: XCTestCase {
    private func accessibilityText(of element: AnyObject) -> [String] {
        let value = (element as? NSObject).flatMap { object in
            object.responds(to: NSSelectorFromString("accessibilityValue"))
                ? object.value(forKey: "accessibilityValue") as? String : nil
        }
        return [element.accessibilityLabel?(), element.accessibilityTitle?(), value].compactMap { $0 }
    }

    func testCollapsedDispatchShowsTheCurrentPolicyInOneCompactRow() {
        let policies: [(DispatchWire, String)] = [
            (.autoDefaults, "Codex、Claude、AGY CLI · 最多 3 项"),
            (.init(agents: ["claude", "codex"], maxTasks: 4), "Claude、Codex · 最多 4 项"),
            (.init(agents: [], maxTasks: 4), "请至少选择一个编码助手")
        ]
        func labels(in element: AnyObject) -> [String] {
            accessibilityText(of: element) + (element.accessibilityChildren?() ?? []).flatMap { labels(in: $0 as AnyObject) }
        }
        for (policy, expected) in policies {
            let view = NSHostingView(rootView: AutoDispatchSettings(dispatch: .constant(policy))
                .environment(\.accessibilityEnabled, true).frame(width: 440).fixedSize(horizontal: false, vertical: true))
            view.setFrameSize(view.fittingSize)
            view.layoutSubtreeIfNeeded()
            XCTAssertLessThan(view.bounds.height, 42, expected)
            XCTAssertTrue(labels(in: view).contains { $0.contains(expected) }, expected)
        }
    }

    private func host(_ content: some View, width: CGFloat, height: CGFloat) -> NSWindow {
        let size = CGSize(width: width, height: height)
        let view = NSHostingView(rootView: content.environment(\.accessibilityEnabled, true)
            .frame(width: width, height: height))
        let window = NSWindow(contentRect: CGRect(origin: .zero, size: size), styleMask: .borderless,
                              backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = view
        window.setFrameOrigin(CGPoint(x: -30_000, y: -30_000))
        window.orderBack(nil)
        view.layoutSubtreeIfNeeded()
        return window
    }

    private func frame(of text: String, role: NSAccessibility.Role, in window: NSWindow,
                       file: StaticString = #filePath, line: UInt = #line) throws -> CGRect {
        var seen = Set<ObjectIdentifier>()
        var labels: [String] = []
        func find(_ element: AnyObject) -> CGRect? {
            guard seen.insert(ObjectIdentifier(element)).inserted else { return nil }
            if element.accessibilityRole?() == role {
                let names = accessibilityText(of: element)
                labels.append(contentsOf: names)
                if names.contains(where: { $0.contains(text) }) {
                    return element.accessibilityFrame?()
                }
            }
            for child in element.accessibilityChildren?() ?? [] {
                if let found = find(child as AnyObject) { return found }
            }
            return nil
        }
        let root = try XCTUnwrap(window.contentView, file: file, line: line)
        var match = find(root)
        // Native scroll areas can omit their rendered SwiftUI children from the accessibility tree.
        // Hit-test visible positions, including child labels inside buttons.
        if match == nil {
            let bounds = window.convertToScreen(root.convert(root.bounds, to: nil))
            search: for y in stride(from: bounds.minY + 2, to: bounds.maxY, by: 9) {
                for x in stride(from: bounds.minX + 4, to: bounds.maxX, by: 20) {
                    var hit = root.accessibilityHitTest(.init(x: x, y: y)) as AnyObject?
                    while let element = hit, !seen.contains(ObjectIdentifier(element)) {
                        if let rect = find(element) {
                            match = rect
                            break search
                        }
                        hit = element.accessibilityParent?() as AnyObject?
                    }
                }
            }
        }
        let rect = try XCTUnwrap(match, "Missing \(role.rawValue) containing \(text). Found \(labels)",
                                 file: file, line: line)
        XCTAssertFalse(rect.isEmpty, text, file: file, line: line)
        XCTAssertTrue(window.frame.insetBy(dx: -1, dy: -1).contains(rect),
                      "\(text) frame \(rect) lies outside \(window.frame)", file: file, line: line)
        return rect
    }

    // The timeline has an additional horizontal scroll view for its filter buttons.
    private func scrollToBottom(in window: NSWindow) async throws -> CGRect {
        func scrollViews(_ view: NSView) -> [NSScrollView] {
            if let scroll = view as? NSScrollView { return [scroll] }
            return view.subviews.flatMap { scrollViews($0) }
        }
        let root = try XCTUnwrap(window.contentView)
        let scrolling = try XCTUnwrap(scrollViews(root).first {
            ($0.documentView?.bounds.height ?? 0) > $0.contentView.bounds.height + 1
        })
        let doc = try XCTUnwrap(scrolling.documentView)
        // Lazy rows can change the measured height after the first scroll.
        for _ in 0..<2 {
            let end = doc.isFlipped ? doc.bounds.maxY - scrolling.documentVisibleRect.height : doc.bounds.minY
            scrolling.contentView.scroll(to: .init(x: 0, y: end))
            scrolling.reflectScrolledClipView(scrolling.contentView)
            try await Task.sleep(for: .milliseconds(30))
            root.layoutSubtreeIfNeeded()
        }
        return window.convertToScreen(scrolling.contentView.convert(scrolling.contentView.bounds, to: nil))
    }

    func testWorkflowActionsFitAndCaptionRemainsBelowBothButtons() async throws {
        for developer in [false, true] {
            let store = DemoData.makeStore(.review)
            store.developerMode = developer
            let run = try XCTUnwrap(store.selectedRun)
            for width: CGFloat in [280, 520] {
                let window = host(RunInspector(store: store, ui: UIState(), run: run), width: width, height: 340)
                defer { window.close() }
                let viewport = try await scrollToBottom(in: window)
                let start = try frame(of: "以此运行为起点新建…", role: .button, in: window)
                let save = try frame(of: developer ? "存为管线模板…" : "存为工作流模板…", role: .button, in: window)
                let caption = try frame(of: developer ? "将本次运行的任务图拓扑" : "保存这次运行的步骤",
                                        role: .staticText, in: window)
                XCTAssertTrue(viewport.contains(start) && viewport.contains(save) && viewport.contains(caption))
                if width == 280 {
                    XCTAssertGreaterThan(start.minY, save.maxY)
                    XCTAssertEqual(start.minX, save.minX, accuracy: 2)
                } else {
                    XCTAssertEqual(start.midY, save.midY, accuracy: 2)
                    XCTAssertLessThan(start.maxX, save.minX)
                }
                XCTAssertLessThan(caption.maxY, min(start.minY, save.minY))
            }
        }
    }

    func testExternalSessionHeaderKeepsFullActionWidthsWhenMetadataMovesAboveThem() throws {
        let store = DemoData.makeStore(.welcome)
        let session = try XCTUnwrap(store.externalAgentProjects.first?.sessions.first)
        let model = try XCTUnwrap(session.model)
        var wideActions: [CGRect] = []
        for width: CGFloat in [900, 340] {
            let window = host(ExternalSessionDetailView(store: store, ui: UIState(), session: session),
                              width: width, height: 650)
            defer { window.close() }
            let meta = try frame(of: model, role: .staticText, in: window)
            let handoff = try frame(of: "交给团队开工…", role: .button, in: window)
            let resume = try frame(of: session.openActionTitle, role: .button, in: window)
            XCTAssertFalse(handoff.intersects(resume))
            if width == 900 {
                wideActions = [handoff, resume]
                XCTAssertEqual(meta.midY, handoff.midY, accuracy: 4)
                XCTAssertEqual(handoff.midY, resume.midY, accuracy: 2)
            } else {
                XCTAssertGreaterThan(meta.minY, max(handoff.maxY, resume.maxY))
                for (narrow, wide) in zip([handoff, resume], wideActions) {
                    XCTAssertEqual(narrow.width, wide.width, accuracy: 1)
                    XCTAssertEqual(narrow.height, wide.height, accuracy: 1)
                }
            }
        }
    }

    func testLastActivityEntryScrollsFullyAboveApprovalAndExpandedQuestion() async throws {
        for hasQuestion in [false, true] {
            let store = DemoData.makeStore(.review)
            let run = try XCTUnwrap(store.selectedRun)
            var snapshot = try XCTUnwrap(store.snapshot)
            if hasQuestion {
                snapshot.pendingQuestions = [.init(id: 70, taskID: 3, attempt: 1, status: "pending", title: "选择目标",
                    allowSkip: true, questions: [.init(id: "target", question: "采用哪个目标？", multiSelect: false,
                    options: [.init(label: "本机"), .init(label: "服务器")])], askedAtMs: 100)]
                store.snapshot = snapshot
            }
            let latest = try XCTUnwrap(store.events.last)
            store.events += (1...40).map {
                RunEventWire(seq: latest.seq + Int64($0), taskID: nil, kind: "model_policy_changed",
                             status: "manual", timestamp: latest.timestamp)
            }
            let ui = UIState()
            ui.mode = .activity
            let window = host(RunView(store: store, ui: ui, run: run, snapshot: snapshot), width: 800, height: 720)
            defer { window.close() }
            let viewport = try await scrollToBottom(in: window)
            let last = try frame(of: "计划已建立，共 5 项任务", role: .staticText, in: window)
            let bar = try frame(of: hasQuestion ? "待回答" : "查看变更", role: .button, in: window)
            XCTAssertTrue(viewport.contains(last), "Final activity row \(last) is outside \(viewport)")
            XCTAssertGreaterThanOrEqual(viewport.minY, bar.maxY)
        }
    }
}
