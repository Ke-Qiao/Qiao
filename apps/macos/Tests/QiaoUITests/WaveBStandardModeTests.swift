import AppKit
import SwiftUI
import Testing
import XCTest
@testable import QiaoKit
@testable import QiaoUI

@Suite("Wave B standard mode")
struct WaveBStandardModeTests {
    @Test func deliveryChoicesUseTheSameBackendModes() {
        let choices = StandardModeCopy.DeliveryChoice.allCases
        #expect(choices.map(\.mode) == [.ffOnly, .branch])
        #expect(choices.map(\.title) == ["保存到原文件夹（推荐）", "保存为独立新版本（原文件不动）"])
        #expect(choices.map(\.subtitle) == [
            "把改好的文件安全更新到当前项目文件夹，并保留修改前的版本记录。",
            "单独保存一份新版本副本，原文件夹内容保持不变。"
        ])
        #expect(StandardModeCopy.applyAction == "应用到文件夹…")
        #expect(StandardModeCopy.readyMessage == "改动已准备好，确认后才会写入原文件夹")
        #expect(StandardModeCopy.workflowTemplate == "工作流模板")
    }

    @Test func deliveryWarningsExplainWhichFolderNeedsAttention() {
        func warnings(clean: Bool, diverged: Bool, canFastForward: Bool) -> [String] {
            StandardModeCopy.warnings(for: DeliveryStatusWire(headDiverged: diverged, currentHead: "abcdef0",
                behindCommits: 0, canFastForward: canFastForward, worktreeClean: clean))
        }
        let dirty = StandardModeCopy.dirtyFolderWarning
        let diverged = StandardModeCopy.divergedFolderWarning
        #expect(dirty.contains("原文件夹") && dirty.contains("手动改动"))
        #expect(diverged.contains("原文件夹") && diverged.contains("新变化"))
        #expect(warnings(clean: true, diverged: false, canFastForward: true).isEmpty)
        #expect(warnings(clean: false, diverged: false, canFastForward: true) == [dirty])
        #expect(warnings(clean: true, diverged: true, canFastForward: false) == [diverged])
        #expect(Set(warnings(clean: false, diverged: true, canFastForward: false)) == Set([dirty, diverged]))
        #expect(warnings(clean: true, diverged: true, canFastForward: true).isEmpty)
    }

    @Test func footerShowsOnlyTheActionableStatus() {
        for developerMode in [true, false] {
            for ready in [true, false] {
                let stopped = BackendFooterStatus.visible(ready: ready, halted: true, developerMode: developerMode)
                #expect(stopped?.rawValue == "执行器已停止")
            }
            #expect(BackendFooterStatus.visible(ready: false, halted: false, developerMode: developerMode)?.rawValue == "未找到 qiao")
        }
        #expect(BackendFooterStatus.visible(ready: true, halted: false, developerMode: false) == nil)
        #expect(BackendFooterStatus.visible(ready: true, halted: false, developerMode: true)?.rawValue == "后端就绪")
    }

    @Test func usageDoesNotCountQueuedWorkOrAddCacheTokensTwice() {
        let tokens = TokenUsageWire(inputTokens: 2_000, outputTokens: 1_000, cacheReadTokens: 1_000)
        let reported = AgentUsageWire(agent: "codex", attempts: 1, reportedAttempts: 1, tokens: tokens)
        let queued = AgentUsageWire(agent: "claude", attempts: 1, reportedAttempts: 0, tokens: .init())
        #expect(RunUsageWire(agents: [reported]).standardSummary == "本次共调用 1 次 AI 助手 · 约 3K tokens")
        #expect(RunUsageWire(agents: [reported, queued]).standardSummary.contains("已有 1 次 AI 助手调用上报用量"))
        #expect(RunUsageWire(agents: [queued]).standardSummary == "AI 助手用量尚未上报")
    }

    @Test @MainActor func progressWaitsForARealDeliveryCandidate() throws {
        let store = DemoData.makeStore(.review)
        var snapshot = try #require(store.snapshot)
        #expect(snapshot.standardStatusLabel(events: store.events) == "待确认应用")
        snapshot.reviewGatePassed = false
        #expect(snapshot.standardStatusLabel(events: store.events) == "审查未通过")
        snapshot.activeReviewRevision = nil
        snapshot.reviewGatePassed = nil
        #expect(snapshot.standardStatusLabel(events: []) == "已完成")
        let approved = SnapshotWire(project: snapshot.project, tasks: snapshot.tasks, edges: snapshot.edges,
                                    status: "completed", cursor: 2, approval: .init(taskID: 4, commit: "abc", mode: "ff-only"))
        #expect(approved.standardStatusLabel(events: []) == "已应用")
    }

    @Test @MainActor func standardModeKeepsScratchNotesOutOfTheReadOnlyTranscript() throws {
        let store = DemoData.makeStore(.welcome)
        let ui = UIState()
        DemoData.prepareExternalSessionDemo(store: store, ui: ui)
        let session = try #require(ui.selectedExternalSession)
        let view = ExternalSessionDetailView(store: store, ui: ui, session: session)
        let note = try #require(view.localNotes.first)
        #expect(!view.showsReadOnlyFooter && view.messages.contains(note))
        store.developerMode = false
        #expect(view.showsReadOnlyFooter)
        #expect(ExternalSessionDetailView.readOnlyNotice == "此会话当前为只读浏览，继续对话请回到原软件")
        #expect(view.messages.contains { $0.role == .origin })
        #expect(!view.messages.contains(note) && view.localNotes == [note])
    }

    @Test @MainActor func standardModeHidesClaimRecoveryAndTakeover() {
        let store = WorkbenchStore(preview: true, persistsIndex: false)
        let task = TaskWire(id: 4, agent: "codex", instruction: "edit", status: "claimed", token: nil, result: nil, role: "code")
        let snapshot = SnapshotWire(project: nil, tasks: [task], edges: [], status: "running", cursor: 0, approval: nil)
        let attempt = AttemptWire(number: 1, status: "claimed", worktree: "/fixture/kept")
        store.selectedRunID = UUID()
        store.selectedTaskID = task.id
        store.snapshot = snapshot
        store.taskAttempts[task.id] = [attempt]
        let ui = UIState()
        let inspector = TaskInspector(store: store, ui: ui, task: task, snapshot: snapshot)
        let steering = SteeringTakeoverView(store: store, ui: ui, task: task, snapshot: snapshot, attempt: attempt,
                                           persistentGuidance: .constant(""), scrollToGuidance: {})
        for developerMode in [false, true] {
            store.developerMode = developerMode
            #expect(inspector.showsClaimRecovery == developerMode)
            #expect(steering.showsTakeover == developerMode)
        }
    }

    private func withWorktree(_ run: (URL) throws -> Void) throws {
        let fm = FileManager.default
        let sandbox = fm.temporaryDirectory.resolvingSymlinksInPath().appendingPathComponent(UUID().uuidString)
        let tree = sandbox.appendingPathComponent("site", isDirectory: true)
        try fm.createDirectory(at: tree, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: sandbox) }
        try run(tree)
    }

    @Test func previewPrefersAChangedPageThenFallsBackToTheRootIndex() throws {
        try withWorktree { tree in
            let pages = tree.appendingPathComponent("pages")
            try FileManager.default.createDirectory(at: pages, withIntermediateDirectories: true)
            let home = tree.appendingPathComponent("index.html")
            let page = pages.appendingPathComponent("About us.HTM")
            let index = pages.appendingPathComponent("index.html")
            for file in [home, page, index] { try Data("<p>page</p>".utf8).write(to: file) }
            #expect(WebPreviewLocator.locate(worktree: tree, changedPaths: ["removed.html", "style.css"]) == home)
            #expect(WebPreviewLocator.locate(worktree: tree, changedPaths: ["pages/About us.HTM"]) == page)
            let best = WebPreviewLocator.locate(worktree: tree, changedPaths: ["pages/About us.HTM", "pages/index.html"])
            #expect(best == index && best?.isFileURL == true)
            try FileManager.default.removeItem(at: home)
            #expect(WebPreviewLocator.locate(worktree: tree, changedPaths: []) == nil)
        }
    }

    @Test func previewRejectsSymlinksTraversalAndNonFiles() throws {
        try withWorktree { tree in
            let fm = FileManager.default
            let other = tree.deletingLastPathComponent().appendingPathComponent("site-copy")
            try fm.createDirectory(at: other, withIntermediateDirectories: true)
            let page = other.appendingPathComponent("private.html")
            try Data().write(to: page)
            try fm.createSymbolicLink(at: tree.appendingPathComponent("index.html"), withDestinationURL: page)
            try fm.createSymbolicLink(at: tree.appendingPathComponent("linked"), withDestinationURL: other)
            try fm.createDirectory(at: tree.appendingPathComponent("directory.html"), withIntermediateDirectories: true)
            for path in ["index.html", "linked/private.html", "../site-copy/private.html", page.path, "directory.html"] {
                #expect(WebPreviewLocator.locate(worktree: tree, changedPaths: [path]) == nil)
            }
            let alias = tree.deletingLastPathComponent().appendingPathComponent("alias")
            try fm.createSymbolicLink(at: alias, withDestinationURL: other)
            #expect(WebPreviewLocator.locate(worktree: alias, changedPaths: ["private.html"]) == nil)
        }
    }

    @Test @MainActor func completedTaskPreviewUsesItsOwnAttemptAndReviewedPaths() async throws {
        let tree = FileManager.default.temporaryDirectory.resolvingSymlinksInPath().appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: tree, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tree) }
        let index = tree.appendingPathComponent("index.html")
        let about = tree.appendingPathComponent("about.html")
        try Data().write(to: index)
        try Data().write(to: about)
        let store = WorkbenchStore(preview: true, persistsIndex: false)
        let task = TaskWire(id: 1, agent: "codex", instruction: "edit", status: "completed", token: nil, result: nil, role: "code")
        store.selectedRunID = UUID()
        store.snapshot = SnapshotWire(project: nil, tasks: [task], edges: [], status: "completed", cursor: 1, approval: nil)
        store.taskAttempts[task.id] = [AttemptWire(number: 2, status: "completed", worktree: tree.path)]
        let beforeReview = try #require(WebPreviewSource(store: store, task: task))
        #expect(await beforeReview.locate() == index)
        let diff = "diff --git a/about.html b/about.html\n--- a/about.html\n+++ b/about.html\n@@ -1 +1 @@\n-old\n+new"
        store.taskReviews[task.id] = .init(taskID: task.id, attempt: 2, commit: "abc", reviewRevision: nil,
                                           diff: diff, diffTruncated: false, checkLog: nil, logTruncated: false)
        let reviewed = try #require(WebPreviewSource(store: store, task: task))
        #expect(await reviewed.locate() == about)
        store.taskAttempts[task.id] = [AttemptWire(number: 3, status: "claimed", worktree: tree.path)]
        #expect(WebPreviewSource(store: store, task: task) == nil)
    }
}

@MainActor
final class WaveBPresentationTests: XCTestCase {
    private func visibleButtons(in content: some View, scheme: ColorScheme) -> [String] {
        let view = NSHostingView(rootView: content.environment(\.colorScheme, scheme)
            .environment(\.accessibilityEnabled, true).frame(width: 680, height: 540))
        view.setFrameSize(NSSize(width: 680, height: 540))
        view.layoutSubtreeIfNeeded()
        func labels(in element: AnyObject) -> [String] {
            var result: [String] = []
            if element.accessibilityRole?() == .button {
                if let label = element.accessibilityLabel?() { result.append(label) }
                if let title = element.accessibilityTitle?() { result.append(title) }
            }
            for child in element.accessibilityChildren?() ?? [] {
                result.append(contentsOf: labels(in: child as AnyObject))
            }
            return result
        }
        return labels(in: view)
    }

    func testStandardDeliveryAndReadOnlyActionsInBothAppearances() throws {
        let store = DemoData.makeStore(.review)
        let candidate = try XCTUnwrap(ReviewCandidate(store: store, review: store.taskReviews[4]))
        store.developerMode = false
        let ui = UIState()
        let session = try XCTUnwrap(store.externalAgentProjects.first?.sessions.first)
        for scheme in [ColorScheme.light, .dark] {
            let sheet = visibleButtons(in: ApprovalDeliverySheet(store: store, target: candidate), scheme: scheme)
            XCTAssertTrue(sheet.contains("确认保存"))
            for choice in StandardModeCopy.DeliveryChoice.allCases {
                XCTAssertTrue(sheet.contains { $0.contains(choice.title) })
            }
            XCTAssertFalse(sheet.contains("证据链 PR 预览…"))
            let footer = visibleButtons(in: ExternalSessionDetailView(store: store, ui: ui, session: session), scheme: scheme)
            XCTAssertTrue(footer.contains("在原软件继续聊") && footer.contains("交给团队开工"))
            XCTAssertFalse(footer.contains("保存备忘"))
        }
    }
}
