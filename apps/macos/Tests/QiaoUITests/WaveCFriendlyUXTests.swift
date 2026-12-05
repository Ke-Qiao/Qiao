import AppKit
import SwiftUI
import Testing
@testable import QiaoKit
@testable import QiaoUI

@Suite("Wave C friendly diagnostics and activity")
struct WaveCFriendlyUXTests {
    @Test func recognizesFailuresAndGivesANextStep() {
        let examples: [(FriendlyDiagnostic.Category, [String])] = [
            (.diskFull, ["git worktree add failed: disk quota exceeded", "No space left on device", "ENOSPC"]),
            (.rateLimit, ["usage limit", "Hit your limit", "rate limit", "rate_limit", "at capacity",
                          "overloaded", "HTTP 429", "HTTP 529", "provider error: 429", "Try again at 9:07 PM"]),
            (.proxyBlocked, ["workspace routing discovery failed", "worker_proxy", "proxy connection failed",
                             "HTTP CONNECT failed", "direct IP access", "HTTP 407", "proxy authentication"]),
            (.authRequired, ["not logged in", "unauthorized", "authentication failed", "invalid API key",
                             "please run /login", "HTTP 401"]),
            (.billingQuota, ["insufficient credit", "429 insufficient_quota", "credit balance is too low",
                             "payment required", "HTTP 402"]),
            (.timeout, ["HTTP connection timed out", "idle limit", "wall-time limit", "deadline exceeded"]),
            (.mergeConflict, ["git merge conflict", "conflicted", "cannot fast-forward", "non-fast-forward"]),
            (.folderModifiedExternally, ["modified externally", "changed on disk", "uncommitted changes"]),
            (.missingTool, ["exit status: 127", "swift: command not found", "spawn codex: no such file or directory",
                            "spawn npm ENOENT", "running check /bin/widget: No such file or directory"]),
            (.cancelled, ["operation cancelled", "task canceled"]),
            (.unknown, ["unrecognized worker error", "could not open notes.txt: No such file or directory"])
        ]
        for (category, messages) in examples {
            for message in messages {
                let diagnostic = FriendlyDiagnostics.explain(message)
                #expect(diagnostic.category == category, "Unexpected category for \(message)")
                #expect(!diagnostic.title.isEmpty && !diagnostic.explanation.isEmpty && !diagnostic.suggestion.isEmpty)
                #expect(!diagnostic.title.contains("\n") && !diagnostic.explanation.contains("\n"))
            }
        }
    }

    @Test func stackFramesStayInDetailsAndResetTimeStaysVisible() {
        let trace = "goroutine 12 [running]:\ngoogle3/internal/main.go:429\nstack backtrace:\n  0: worker::launch"
        let raw = "Usage limit reached. Try again at 9:07 PM\n" + trace
        let limited = FriendlyDiagnostics.explain(raw)
        #expect(limited.category == .rateLimit)
        #expect(limited.explanation.contains("9:07 PM"))
        #expect(FriendlyDiagnostics.explain("Try again at 9:07 PM UTC+08:00").explanation.contains("9:07 PM UTC+08:00"))
        #expect(limited.technicalDetails.contains(trace))
        let unclassified = FriendlyDiagnostics.explain("panic: unexpected state\n" + trace)
        #expect(unclassified.category == .unknown)
        for diagnostic in [limited, unclassified] {
            let summary = diagnostic.title + diagnostic.explanation + diagnostic.suggestion
            for marker in ["panic:", "goroutine", "google3/", "backtrace", "worker::launch"] {
                #expect(!summary.contains(marker))
            }
        }
        let escaped = FriendlyDiagnostics.explain("\u{1b}[31mHTTP 401\u{1b}[0m\nAuthorization: Bearer example-private-value")
        #expect(escaped.category == .authRequired)
        #expect(!escaped.technicalDetails.contains("example-private-value") && !escaped.technicalDetails.contains("\u{1b}"))
    }

    private func event(_ seq: Int64, _ kind: String, _ tool: String? = nil, _ detail: String? = nil) -> AgentActivityEventWire {
        .init(seq: seq, kind: kind, timestamp: "2026-12-06T01:02:03Z", toolName: tool, detail: detail)
    }

    @Test func toolNamesAndNativeCommandWrappersHaveReadableSteps() {
        let groups = [
            ("搜索项目文件", ["rg", "grep", "glob", "find", "search"]),
            ("查看项目文件", ["cat", "read", "read_file", "view_file", "head", "tail", "sed", "ls"]),
            ("修改文件内容", ["edit", "write", "write_file", "apply_patch", "replace"]),
            ("运行自动检查与验证", ["cargo", "swift", "npm", "pnpm", "yarn", "pytest", "python", "go", "gradle", "make"]),
            ("核对文件改动记录", ["git"]),
            ("使用工具协助处理", ["new_unknown_tool"])
        ]
        for (label, tools) in groups {
            for tool in tools {
                #expect(FriendlyActivityCopy.summary(for: event(1, "tool_completed", tool)) == label)
            }
        }
        for (kind, expected) in [("turn_started", "开始新一轮思考与分析"), ("message", "整理阶段说明"),
                                 ("turn_completed", "完成本轮处理"), ("turn_failed", "本轮执行受阻，等待恢复或重试")] {
            #expect(FriendlyActivityCopy.summary(for: event(1, kind)) == expected)
        }
        #expect(FriendlyActivityCopy.summary(for: event(1, "tool_started", "command_execution", "rg")) == "正在搜索项目文件")
        #expect(FriendlyActivityCopy.summary(for: event(1, "tool_completed", "Bash", "cargo")) == "运行自动检查与验证")
        let secretPath = "/Users/fixture/Library/Application Support/Qiao/worktrees/1-codex/项目说明.md"
        for (tool, label) in [("Read", "查看项目文件"), ("file_change", "修改文件内容")] {
            let line = FriendlyActivityCopy.summary(for: event(2, "tool_completed", tool, secretPath))
            #expect(line.contains(label) && line.contains("项目说明.md"))
            #expect(!line.contains("/") && !line.contains("fixture") && !line.contains("worktrees"))
        }
    }

    @Test func onlyAdjacentMatchingToolStepsCollapse() {
        let start = event(1, "tool_started", "Read", "src/main.swift")
        let done = event(2, "tool_completed", "Read", "src/main.swift")
        let inFlight = event(3, "tool_started", "Bash", "rg")
        #expect(FriendlyActivityCopy.condenseForStandardMode([start, done, inFlight]) == [done, inFlight])
        for other in [event(2, "tool_completed", "Edit", "src/main.swift"),
                      event(2, "tool_completed", "Read", "other/main.swift"),
                      event(3, "tool_completed", "Read", "src/main.swift")] {
            #expect(FriendlyActivityCopy.condenseForStandardMode([start, other]) == [start, other])
        }
        let interrupted = [start, event(2, "message"), event(3, "tool_completed", "Read", "src/main.swift")]
        #expect(FriendlyActivityCopy.condenseForStandardMode(interrupted) == interrupted)
        let ambiguous = [start, event(2, "tool_started", "Read", "src/other.swift"), event(3, "tool_completed", "Read")]
        #expect(FriendlyActivityCopy.condenseForStandardMode(ambiguous) == ambiguous)
        let unidentified = [event(1, "tool_started"), event(2, "tool_completed")]
        #expect(FriendlyActivityCopy.condenseForStandardMode(unidentified) == unidentified)
        let missingDetail = FriendlyActivityCopy.condenseForStandardMode([start, event(2, "tool_completed", "Read")])
        #expect(missingDetail.count == 1 && missingDetail.first?.seq == 2)
        #expect(missingDetail.first?.detail == start.detail)
    }

    @Test func runEventsDistinguishProgressReviewAndApproval() {
        let cases = [("task_created", "queued"), ("task_status", "claimed"), ("task_status", "failed"),
                     ("review_requested", "queued"), ("review_approved", "approved")]
        let labels = cases.map { kind, status in
            FriendlyActivityCopy.summary(for: RunEventWire(seq: 1, taskID: 1, kind: kind, status: status, timestamp: ""))
        }
        #expect(Set(labels).count == cases.count)
        #expect(labels.allSatisfy { !$0.isEmpty && !$0.contains("_") })
    }

    @MainActor @Test func inspectorsSelectTheFriendlyCardOnlyInStandardMode() throws {
        let store = DemoData.makeDriverFailedStore()
        let run = try #require(store.selectedRun)
        let failed = TaskWire(id: 9, agent: "codex", instruction: "整理文件", status: "failed",
                              token: nil, result: "exit status: 127\nstack backtrace:\n  0: worker::launch")
        let snapshot = SnapshotWire(project: nil, tasks: [failed], edges: [], status: "failed", cursor: 1, approval: nil)
        let ui = UIState()
        let driver = RunInspector(store: store, ui: ui, run: run)
        let task = TaskInspector(store: store, ui: ui, task: failed, snapshot: snapshot)
        #expect(store.developerMode)
        #expect(driver.standardDriverDiagnostic == nil && task.standardFailureDiagnostic == nil)
        store.developerMode = false
        #expect(driver.standardDriverDiagnostic?.category == .diskFull)
        #expect(task.standardFailureDiagnostic?.category == .missingTool)
        store.savedRunConfig = nil
        #expect(!driver.canResumeDriver)
        store.savedRunConfig = RunConfigWire(project: nil, workDir: "/fixture", check: [])
        #expect(driver.canResumeDriver)
    }

    @MainActor @Test func conflictShowsTheAIOperationAboveManualInstructions() throws {
        let store = DemoData.makeStore(.running)
        let task = try JSONDecoder().decode(TaskWire.self, from: Data(#"""
        {"id":7,"agent":"integrator","instruction":"merge","status":"failed","conflict":{
        "worktree":"/fixture/conflict","conflicted_files":["notes.md"],"summary":"git merge conflict"}}
        """#.utf8))
        let conflict = try #require(ConflictPresentation(task: task, attempt: .init(number: 1, status: "failed"),
                                                        info: nil, reviewed: nil))
        for developerMode in [false, true] {
            store.developerMode = developerMode
            let resolver = ConflictResolverView(store: store, ui: UIState(), runID: try #require(store.selectedRunID),
                                               task: task, conflict: conflict, canResolve: true)
            let view = NSHostingView(rootView: resolver.environment(\.accessibilityEnabled, true).frame(width: 450))
            view.setFrameSize(view.fittingSize)
            view.layoutSubtreeIfNeeded()
            let text = accessibleText(in: view)
            #expect(text.contains("AI 调解冲突"))
            #expect(text.contains("手动处理（开发者）") == !developerMode)
            #expect(text.contains("多位助手改到了同一处内容") == !developerMode)
            #expect(text.contains("复制工作树路径") == developerMode)
        }
    }

    @MainActor private func accessibleText(in element: AnyObject) -> String {
        let object = element as? NSObject
        let value = object?.responds(to: NSSelectorFromString("accessibilityValue")) == true
            ? object?.value(forKey: "accessibilityValue") as? String : nil
        var labels = [element.accessibilityLabel?(), element.accessibilityTitle?(), value].compactMap { $0 }
        for child in element.accessibilityChildren?() ?? [] {
            labels.append(accessibleText(in: child as AnyObject))
        }
        return labels.joined(separator: "\n")
    }

    @MainActor @Test func cardDrawsAdviceAndKeepsRawDetailsCollapsedInBothAppearances() throws {
        let diagnostic = FriendlyDiagnostics.explain("disk quota exceeded\nstack backtrace:\n  0: worker::launch")
        for scheme in [ColorScheme.light, .dark] {
            let card = FriendlyErrorCard(diagnostic: diagnostic, action: {})
                .environment(\.colorScheme, scheme).environment(\.accessibilityEnabled, true)
                .frame(width: 400).fixedSize(horizontal: false, vertical: true)
            let view = NSHostingView(rootView: card)
            view.appearance = NSAppearance(named: scheme == .dark ? .darkAqua : .aqua)
            view.setFrameSize(view.fittingSize)
            view.layoutSubtreeIfNeeded()
            let bitmap = try #require(view.bitmapImageRepForCachingDisplay(in: view.bounds))
            view.cacheDisplay(in: view.bounds, to: bitmap)
            #expect(bitmap.pixelsWide >= 400 && bitmap.pixelsHigh > 40)

            let text = accessibleText(in: view)
            for visible in [diagnostic.title, diagnostic.explanation, diagnostic.suggestion,
                            diagnostic.recommendedAction.title, "查看技术详情"] {
                #expect(text.contains(visible))
            }
            #expect(!text.contains("quota") && !text.contains("worker::launch") && !text.contains("复制"))
        }
    }
}
