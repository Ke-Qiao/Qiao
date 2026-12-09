import Foundation
import QiaoKit
import SwiftUI

/// Fixture runs used by the snapshot tool. Every value is decoded through the same
/// wire models the live client uses, so fixtures cannot drift from the protocol.
@MainActor
public enum DemoData {
    public enum Scenario: String, CaseIterable, Sendable {
        case review
        case delivered
        case running
        case dispatch
        case welcome
    }

    static let root = "/Users/ke-qiao/Developer/qiao-service"
    static let base = "6328d4ca0b4c5610c98119597af97661ee4afdc6"
    static let integrationCommit = "39c05770fdfbff310c20bc5fc51e369e692476ce"
    static let request = "为服务添加 /ready 就绪探针，并在状态页实时展示服务是否就绪"
    static let runDir = "/Users/ke-qiao/Library/Application Support/Qiao/Runs/2026-11-21T23-02-11-a3f9c1"
    static let fixedNow = Date(timeIntervalSince1970: 1_795_336_800)

    public static func makeStore(_ scenario: Scenario) -> WorkbenchStore {
        let store = WorkbenchStore(preview: true)
        store.developerMode = true
        store.resolvedExecutableURL = URL(fileURLWithPath: "/usr/local/bin/qiao")
        let now = fixedNow
        let fypRoot = "/Users/ke-qiao/Developer/FYP"
        let aliaRoot = "/Users/ke-qiao/Developer/project-alia"
        store.externalAgentProjects = demoExternalAgentProjects(now: now, fypRoot: fypRoot, aliaRoot: aliaRoot)
        guard scenario != .welcome else { return store }

        let mainID = UUID()
        let mainTitle = scenario == .dispatch ? "修复探针冷启动时返回 500" : "为服务添加 /ready 就绪探针"
        let mainStatus: String
        switch scenario {
        case .review, .delivered: mainStatus = "completed"
        case .running: mainStatus = "running"
        default: mainStatus = "pending"
        }

        store.runs = [
            RunRecord(id: mainID, title: mainTitle, databasePath: "\(runDir)/run.sqlite",
                      workDirPath: "\(runDir)/worktrees", projectPath: root,
                      checkCommand: ["cargo", "test", "--offline"],
                      createdAt: now.addingTimeInterval(-1_900), lastKnownStatus: mainStatus,
                      isApproved: scenario == .delivered),
            RunRecord(title: "整理健康检查的错误码", databasePath: "/tmp/c.sqlite", workDirPath: "/tmp/c",
                      projectPath: root, checkCommand: ["cargo", "test"],
                      createdAt: now.addingTimeInterval(-86_400), lastKnownStatus: "completed", isApproved: true),
            RunRecord(title: "实施闭环架构四阶段", databasePath: "/tmp/fyp1.sqlite", workDirPath: "/tmp/fyp1",
                      projectPath: fypRoot, checkCommand: ["cargo", "test"],
                      createdAt: now.addingTimeInterval(-3_600), lastKnownStatus: "running", isPinned: true),
            RunRecord(title: "按构建计划检查重构进度", databasePath: "/tmp/fyp2.sqlite", workDirPath: "/tmp/fyp2",
                      projectPath: fypRoot, checkCommand: ["cargo", "test"],
                      createdAt: now.addingTimeInterval(-9_200), lastKnownStatus: "completed", isApproved: true, isUnread: true),
            RunRecord(title: "录音转录校订与摘要对齐", databasePath: "/tmp/fyp3.sqlite", workDirPath: "/tmp/fyp3",
                      projectPath: fypRoot, checkCommand: ["cargo", "test"],
                      createdAt: now.addingTimeInterval(-18_000), lastKnownStatus: "completed", isApproved: true),
            RunRecord(title: "修复并发领取锁超时边界", databasePath: "/tmp/fyp4.sqlite", workDirPath: "/tmp/fyp4",
                      projectPath: fypRoot, checkCommand: ["cargo", "test"],
                      createdAt: now.addingTimeInterval(-32_000), lastKnownStatus: "failed"),
            RunRecord(title: "补齐集成工作树权限校验", databasePath: "/tmp/fyp5.sqlite", workDirPath: "/tmp/fyp5",
                      projectPath: fypRoot, checkCommand: ["cargo", "test"],
                      createdAt: now.addingTimeInterval(-48_000), lastKnownStatus: "completed", isApproved: true),
            RunRecord(title: "清理旧版状态表迁移脚本", databasePath: "/tmp/fyp6.sqlite", workDirPath: "/tmp/fyp6",
                      projectPath: fypRoot, checkCommand: ["cargo", "test"],
                      createdAt: now.addingTimeInterval(-72_000), lastKnownStatus: "cancelled"),
            RunRecord(title: "统一错误响应结构与日志追踪", databasePath: "/tmp/fyp7.sqlite", workDirPath: "/tmp/fyp7",
                      projectPath: fypRoot, checkCommand: ["cargo", "test"],
                      createdAt: now.addingTimeInterval(-95_000), lastKnownStatus: "completed", isApproved: true),
            RunRecord(title: "按计划书优先用 Rust 重构", databasePath: "/tmp/alia1.sqlite", workDirPath: "/tmp/alia1",
                      projectPath: aliaRoot, checkCommand: ["cargo", "test"],
                      createdAt: now.addingTimeInterval(-2 * 86_400), lastKnownStatus: "completed", isApproved: true),
            RunRecord(title: "研究自然全双工交互方案", databasePath: "/tmp/alia2.sqlite", workDirPath: "/tmp/alia2",
                      projectPath: aliaRoot, checkCommand: ["cargo", "test"],
                      createdAt: now.addingTimeInterval(-3 * 86_400), lastKnownStatus: "completed", isApproved: true),
            RunRecord(title: "重构旧版调度原型归档对照", databasePath: "/tmp/arch1.sqlite", workDirPath: "/tmp/arch1",
                      projectPath: aliaRoot, checkCommand: ["cargo", "test"],
                      createdAt: now.addingTimeInterval(-6 * 86_400), lastKnownStatus: "completed", isApproved: true, isArchived: true)
        ]
        store.selectedRunID = mainID
        store.discoveredProjectRuns[(fypRoot as NSString).standardizingPath] = [
            DiscoveredProjectRun(
                canonicalDatabasePath: "/Users/ke-qiao/Library/Application Support/Qiao/Runs/cli-fyp-01/tasks.db",
                projectPath: fypRoot,
                base: "9edd9d0f4a1c82b3e5d70192837465ab12cd34ef",
                branch: "refs/heads/feat/cli-sync",
                status: "completed",
                taskCounts: ["completed": 5]
            )
        ]

        switch scenario {
        case .review, .delivered: fillReview(store, now: now, delivered: scenario == .delivered)
        case .running: fillRunning(store, now: now)
        case .dispatch: fillDispatch(store, now: now)
        case .welcome: break
        }
        return store
    }

    /// Keep the original 34 visual references on their published copy and settings groups.
    /// WorkbenchEditorTests exercise the current folder flow through the app's actual launch path.
    public static func composer(_ store: WorkbenchStore) -> some View {
        ComposerSheet(store: store, projectLabels: .init(section: "仓库", title: "选择一个 Git 仓库",
                                                        hint: "拖入仓库文件夹以启用隔离工作树和集成测试"))
    }

    public static func generalSettingsBaseline(_ store: WorkbenchStore) -> some View {
        var view = QiaoSettingsView(store: store, initialCategory: .general)
        view.includesDeveloperMode = false
        return view
    }

    /// Uses the completed review run's event clock, including its two backend attempts.
    public static func replay() -> some View {
        let store = makeStore(.delivered)
        let ui = UIState()
        ui.mode = .flight
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        func stamp(_ secondsAgo: Int) -> String {
            formatter.string(from: fixedNow.addingTimeInterval(-Double(secondsAgo)))
        }
        func span(_ id: Int, _ node: String, _ agent: String, attempt: Int = 1,
                  queued: Int, started: Int, ended: Int, input: Int? = nil, output: Int? = nil) -> [String: Any] {
            var row: [String: Any] = [
                "task_id": id, "node_slug": node, "agent": agent, "attempt": attempt, "status": "completed",
                "queued_at": stamp(queued), "started_at": stamp(started), "ended_at": stamp(ended),
                "wait_ms": (queued - started) * 1000, "active_ms": (started - ended) * 1000, "activity_count": 0
            ]
            row["input_tokens"] = input
            row["output_tokens"] = output
            return row
        }
        let start = 1880
        let end = 400
        let timeline: TimelineWire = decode([
            "run_started_at": stamp(start), "run_ended_at": stamp(end), "total_duration_ms": (start - end) * 1000,
            "critical_path_task_ids": [1, 3, 4, 5], "bottleneck_task_id": 3,
            "spans": [
                span(1, "plan", "agy", queued: start, started: 1850, ended: 1760),
                span(2, "frontend", "claude", queued: start, started: 1755, ended: 1540, input: 24_600, output: 2180),
                span(3, "backend", "codex", queued: start, started: 1755, ended: 1480, input: 11_400, output: 1320),
                span(3, "backend", "codex", attempt: 2, queued: 1200, started: 1180, ended: 900, output: 2170),
                span(4, "test", "integrator", queued: start, started: 880, ended: 640),
                span(5, "report", "agy", queued: start, started: 635, ended: 410)
            ]
        ])!
        return QiaoRootView(store: store, ui: ui).environment(\.previewFlightTimeline, timeline)
    }

    /// Home store with the first discovered AGY session open in the detail column and one local draft.
    public static func prepareExternalSessionDemo(store: WorkbenchStore, ui: UIState) {
        guard let session = store.externalAgentProjects.first?.sessions.first else { return }
        ui.selectExternalSession(session, in: store)
        ui.externalSessionDrafts[session.listID] = [
            ExternalSessionMessage(
                role: .user,
                text: "合入闸口那一列在窄窗口下会被裁掉，能否在检查器打开时切换为紧凑节点？",
                date: session.updatedAt.addingTimeInterval(120),
                delivery: .draft
            )
        ]
    }

    public static let externalSessionsExpandedKey = "io.qiao.sidebar.externalSessionsExpanded"

    private static func demoExternalAgentProjects(
        now: Date,
        fypRoot: String,
        aliaRoot: String
    ) -> [ExternalAgentProject] {
        [
            ExternalAgentProject(
                projectPath: root,
                projectName: "qiao-service",
                agents: ["agy", "codex"],
                latestBranch: "main",
                lastActiveAt: now.addingTimeInterval(-240),
                sessions: [
                    ExternalAgentSession(
                        id: "agy:qiao-1",
                        agent: "agy",
                        title: "重构管线拓扑为左至右横向画布并接入自主编排",
                        projectPath: root,
                        branch: "main",
                        model: "claude-opus-4-6",
                        isRunning: true,
                        updatedAt: now.addingTimeInterval(-240),
                        summaryPreview: "把流程视图从纵向改成左到右的横向画布：基线在最左，合入闸口在最右，同一阶段的并行任务上下排列。改完后接入自主编排，让规划节点直接派发编码任务。"
                    ),
                    ExternalAgentSession(
                        id: "codex:qiao-2",
                        agent: "codex",
                        title: "补齐 review_revision 校验与跨平台执行器状态同步",
                        projectPath: root,
                        branch: "main",
                        model: "gpt-5.3-codex",
                        isRunning: false,
                        updatedAt: now.addingTimeInterval(-920)
                    )
                ],
                localQiaoDatabasePath: "\(runDir)/run.sqlite"
            ),
            ExternalAgentProject(
                projectPath: fypRoot,
                projectName: "FYP",
                agents: ["codex", "claude"],
                latestBranch: "feat/v2-closed-loop",
                lastActiveAt: now.addingTimeInterval(-2_400),
                sessions: [
                    ExternalAgentSession(
                        id: "codex:fyp-1",
                        agent: "codex",
                        title: "实施闭环架构四阶段与回归基准测试",
                        projectPath: fypRoot,
                        branch: "feat/v2-closed-loop",
                        model: "gpt-5.3-codex",
                        isRunning: false,
                        updatedAt: now.addingTimeInterval(-2_400)
                    ),
                    ExternalAgentSession(
                        id: "claude:fyp-2",
                        agent: "claude",
                        title: "整理实验对照图表与状态机可视化交互",
                        projectPath: fypRoot,
                        branch: "feat/v2-closed-loop",
                        model: "claude-sonnet-4-5",
                        isRunning: false,
                        updatedAt: now.addingTimeInterval(-5_100)
                    )
                ],
                localQiaoDatabasePath: nil
            ),
            ExternalAgentProject(
                projectPath: aliaRoot,
                projectName: "project-alia",
                agents: ["codex"],
                latestBranch: "feat/duplex-rust",
                lastActiveAt: now.addingTimeInterval(-14_400),
                sessions: [
                    ExternalAgentSession(
                        id: "codex:alia-1",
                        agent: "codex",
                        title: "研究自然全双工交互方案并优先用 Rust 重构核心链路",
                        projectPath: aliaRoot,
                        branch: "feat/duplex-rust",
                        model: "gpt-5.3-codex",
                        isRunning: false,
                        updatedAt: now.addingTimeInterval(-14_400)
                    )
                ],
                localQiaoDatabasePath: nil
            )
        ]
    }

    public static func makePinnedSplitStore() -> WorkbenchStore {
        let store = makeStore(.running)
        let fypReq = "实施闭环架构四阶段：拆分编排器、持久化状态机与端到端回归校验"
        let fypTasks: [[String: Any]] = [
            task(1, "agy", slug: "plan", "梳理四阶段接口契约与迁移顺序。", "completed", planText, request: fypReq),
            task(2, "claude", slug: "frontend", "适配状态机面板与实时工作树视图。", "completed", frontendChange, request: fypReq),
            task(3, "codex", slug: "backend", "实现四阶段状态迁移与原子持久化。", "claimed", nil, request: fypReq),
            task(4, "integrator", slug: "test", "合并候选提交并运行全套集成校验。", "queued", nil, request: fypReq),
            task(5, "agy", slug: "report", "输出闭环验收摘要与风险提示。", "queued", nil, request: fypReq)
        ]
        store.snapshot = decode([
            "project": ["root": "/Users/ke-qiao/Developer/FYP", "base": "9edd9d0f4a1c82b3e5d70192837465ab12cd34ef", "branch": "refs/heads/feat/v2-closed-loop"],
            "tasks": fypTasks,
            "edges": [(1, 2), (1, 3), (2, 4), (3, 4), (4, 5)].map { ["from": $0.0, "to": $0.1] },
            "status": "running",
            "cursor": 10,
            "approval": NSNull()
        ])
        return store
    }

    public static func makeDriverFailedStore() -> WorkbenchStore {
        let store = makeStore(.running)
        store.driverStatus = decode([
            "state": "failed",
            "mode": "background",
            "pid": NSNull(),
            "started_at": 1_795_280_000_000,
            "ended_at": 1_795_280_420_000,
            "error": "git worktree add failed: disk quota exceeded while materializing /worktrees/3-codex-1\nfatal: could not checkout working tree",
            "log": "\(runDir)/run.sqlite.driver/driver.log"
        ])
        store.setPreviewDriverLogTail(
            DriverLogTail(
                path: "\(runDir)/run.sqlite.driver/driver.log",
                content: """
                [17:01:12] driver initialized pid=48291 mode=background
                [17:01:14] claimed task #2 (claude -> 2-claude-1)
                [17:01:49] completed task #2 commit=8a41f02
                [17:01:50] claiming task #3 (codex -> 3-codex-1)
                [17:01:52] ERROR: git worktree add failed: disk quota exceeded while materializing /worktrees/3-codex-1
                [17:01:52] driver exiting with status=failed
                """,
                isTruncated: false,
                updatedAt: fixedNow.addingTimeInterval(-108)
            )
        )
        return store
    }

    public static func makeMultiFileLiveDiffStore() -> WorkbenchStore {
        let store = makeStore(.running)
        store.liveTaskWork[3] = LiveTaskWorkSnapshot(
            taskID: 3,
            attempt: 1,
            worktreePath: "\(runDir)/worktrees/3-codex-1",
            worktreeExists: true,
            touchedFiles: [
                LiveTouchedFile(path: "src/ready.rs", kind: .modified),
                LiveTouchedFile(path: "src/main.rs", kind: .modified),
                LiveTouchedFile(path: "web/src/ReadyBadge.tsx", kind: .added),
                LiveTouchedFile(path: "web/src/StatusPage.tsx", kind: .modified)
            ],
            liveDiff: integrationDiff
        )
        return store
    }

    // MARK: Scenarios

    private static func fillReview(_ store: WorkbenchStore, now: Date, delivered: Bool) {
        let revisedBackendResult = backendChange
        let tasks: [[String: Any]] = [
            task(1, "agy", slug: "plan", "针对用户需求给出简明实现方案：共享接口、前端任务、后端任务与验收条件。", "completed", planText),
            task(2, "claude", slug: "frontend", "在当前独立工作目录中按共享接口实现前端任务，并说明修改的文件。", "completed", frontendChange),
            task(3, "codex", slug: "backend", "在当前独立工作目录中按共享接口实现后端任务，并说明修改的文件。", "completed", revisedBackendResult,
                 feedback: (1, "未就绪时请返回 503 而不是 500，并保持响应体为 JSON。")),
            task(4, "integrator", slug: "test", "合并两个编码分支的候选提交，并运行操作者指定的集成校验命令。", "completed", integrationChange),
            task(5, "agy", slug: "report", "总结本次集成的改动、测试命令与结果，以及合入前需要核对的要点。", "completed", reportText)
        ]
        var steps: [(Int, String, String, TimeInterval)] = [
            (1, "task_created", "queued", 1_880), (2, "task_created", "queued", 1_880), (3, "task_created", "queued", 1_880),
            (4, "task_created", "queued", 1_880), (5, "task_created", "queued", 1_880),
            (1, "task_status", "claimed", 1_850), (1, "task_status", "completed", 1_760),
            (2, "task_status", "claimed", 1_755), (3, "task_status", "claimed", 1_755),
            (2, "task_status", "completed", 1_540), (3, "task_status", "completed", 1_480),
            (3, "review_requested", "queued", 1_200), (3, "task_status", "completed", 900),
            (4, "task_status", "claimed", 880), (4, "task_status", "completed", 640),
            (5, "task_status", "completed", 410)
        ]
        let receipt: [String: Any]? = delivered ? [
            "task_id": 4, "review_revision": 1, "commit": integrationCommit, "delivered_commit": integrationCommit,
            "mode": "ff-only", "target_branch": "main"
        ] : nil
        if delivered { steps.append((4, "review_approved", "approved", 400)) }
        store.events = events(now: now, steps: steps)
        store.snapshot = snapshot(tasks, edges: [(1, 2), (1, 3), (2, 4), (3, 4), (4, 5)],
                                  status: "completed", cursor: steps.count, approval: receipt)
        store.snapshot?.activeReviewRevision = 1
        store.driverStatus = decode(["state": "completed", "mode": "background", "pid": 48291, "log": "\(runDir)/run.sqlite.driver/driver.log"])
        store.savedRunConfig = decode(["project": root, "work_dir": "\(runDir)/worktrees", "check": ["cargo", "test", "--offline"]])
        store.sessions = [session(now: now)]
        store.inventory = inventory(now: now, online: true)
        store.modelPolicy = decode(["require_choice": false, "awaiting": [Any]()])
        store.taskReviews[4] = decode([
            "task_id": 4, "attempt": 1, "commit": integrationCommit, "review_revision": 1,
            "diff": integrationDiff, "diff_truncated": false, "check_log": checkLog, "log_truncated": false
        ])
        store.taskReviews[3] = decode([
            "task_id": 3, "attempt": 2, "commit": "c419e8b27d5a0f6e3b1c9d84a2e7f05b6d3c1a98",
            "diff": backendDiff, "diff_truncated": false, "log_truncated": false
        ])
        store.taskAttempts[3] = decode([
            [
                "number": 1, "status": "completed", "result": backendChangeV1,
                "requested_model": NSNull(), "model_selected": false,
                "usage": ["input_tokens": 11_400, "output_tokens": 1_320, "cache_read_tokens": 8_200, "cache_write_tokens": NSNull()]
            ],
            [
                "number": 2, "status": "completed", "result": revisedBackendResult,
                "requested_model": "gpt-5.3-codex", "model_selected": true,
                "usage": ["input_tokens": NSNull(), "output_tokens": 2_170, "cache_read_tokens": NSNull(), "cache_write_tokens": NSNull()]
            ]
        ])
        store.runUsage = RunUsageWire(agents: [
            AgentUsageWire(
                agent: "claude",
                attempts: 1,
                reportedAttempts: 1,
                tokens: TokenUsageWire(inputTokens: 24_600, outputTokens: 2_180, cacheReadTokens: 18_400, cacheWriteTokens: 3_100),
                fieldAttempts: FieldAttemptsWire(inputTokens: 1, outputTokens: 1, cacheReadTokens: 1, cacheWriteTokens: 1)
            ),
            AgentUsageWire(
                agent: "codex",
                attempts: 2,
                reportedAttempts: 2,
                tokens: TokenUsageWire(inputTokens: 11_400, outputTokens: 3_490, cacheReadTokens: 8_200, cacheWriteTokens: nil),
                fieldAttempts: FieldAttemptsWire(inputTokens: 1, outputTokens: 2, cacheReadTokens: 1, cacheWriteTokens: 0)
            )
        ])
        store.modelCatalogs["codex"] = decode(["agent": "codex", "source": "codex_cli", "models": ["gpt-5.3-codex", "gpt-5.3-codex-mini"]])
        store.agentEnvironment = demoAgentEnvironment(now: now)
    }

    public static func makeAgentSettingsStore() -> WorkbenchStore {
        let store = makeStore(.review)
        store.modelCatalogs["codex"] = decode(["agent": "codex", "source": "codex_cli", "models": ["gpt-6.2-astra", "gpt-5.3-codex", "gpt-5.3-codex-mini"]])
        store.modelCatalogs["claude"] = decode(["agent": "claude", "source": "claude_cli", "models": ["claude-opus-4-6", "claude-sonnet-4-5"]])
        store.modelCatalogs["agy-cli"] = decode(["agent": "agy-cli", "source": "agy_cli", "models": ["gemini-4-neon-high", "gemini-4-argon"]])
        return store
    }

    private static func demoAgentEnvironment(now: Date) -> AgentEnvironmentWire {
        let onlineSession = session(now: now)
        let runsPath = "/Users/ke-qiao/Library/Application Support/Qiao/Runs"
        return AgentEnvironmentWire(
            runs: RunsDiagnosticWire(path: runsPath, status: "ok", mode: "0700", expectedMode: "0700"),
            agents: [
                AgentEnvironmentItemWire(
                    id: "codex",
                    kind: "native",
                    executable: "/Users/ke-qiao/.local/bin/codex",
                    executableSource: "local_bin",
                    cliVersion: "0.173.0-alpha.4.1",
                    desktopApp: "/Applications/Codex.app",
                    desktopVersion: "26.1123.101703",
                    auth: "authenticated"
                ),
                AgentEnvironmentItemWire(
                    id: "claude",
                    kind: "native",
                    executable: "/Users/ke-qiao/Library/Application Support/Claude/claude-code/2.1.331/5cdc5c10ac5c/claude.app/Contents/MacOS/claude",
                    executableSource: "claude_desktop",
                    cliVersion: "2.1.331",
                    desktopApp: "/Applications/Claude.app",
                    desktopVersion: "7.37095.0",
                    auth: "authenticated"
                ),
                AgentEnvironmentItemWire(
                    id: "agy-cli",
                    kind: "native",
                    executable: "/Users/ke-qiao/.local/bin/agy",
                    executableSource: "local_bin",
                    cliVersion: "1.5.23",
                    desktopApp: "/Applications/Antigravity.app",
                    desktopVersion: "2.38.0",
                    auth: "host_managed",
                    minVersion: "1.5.18",
                    versionSupported: true
                ),
                AgentEnvironmentItemWire(
                    id: "agy",
                    kind: "mcp_host",
                    executable: "/Users/ke-qiao/.local/bin/agy",
                    executableSource: "local_bin",
                    cliVersion: "1.5.23",
                    desktopApp: "/Applications/Antigravity.app",
                    desktopVersion: "2.38.0",
                    auth: "host_managed",
                    mcpHost: "agy",
                    mcpSetup: MCPHostSetupStatusWire(
                        host: "agy",
                        defaultRole: "agy",
                        configPath: "/Users/ke-qiao/.gemini/config/mcp_config.json",
                        configExists: true,
                        configured: true,
                        configuredRole: "agy",
                        configuredLibrary: runsPath,
                        configuredBinary: "/usr/local/bin/qiao",
                        libraryMatches: true
                    ),
                    sessions: [onlineSession]
                ),
                AgentEnvironmentItemWire(
                    id: "cursor",
                    kind: "mcp_host",
                    executable: "/Applications/Cursor.app/Contents/Resources/app/bin/cursor",
                    executableSource: "app_bundle",
                    cliVersion: "3.23.12",
                    desktopApp: "/Applications/Cursor.app",
                    desktopVersion: "3.23.12",
                    auth: "not_applicable",
                    mcpHost: "cursor",
                    mcpSetup: MCPHostSetupStatusWire(
                        host: "cursor",
                        defaultRole: "cursor",
                        configPath: "/Users/ke-qiao/.cursor/mcp.json",
                        configExists: false,
                        configured: false
                    )
                ),
                AgentEnvironmentItemWire(
                    id: "claude-desktop",
                    kind: "mcp_host",
                    desktopApp: "/Applications/Claude.app",
                    desktopVersion: "7.37095.0",
                    auth: "not_applicable",
                    mcpHost: "claude-desktop",
                    mcpSetup: MCPHostSetupStatusWire(
                        host: "claude-desktop",
                        defaultRole: "claude-desktop",
                        configPath: "/Users/ke-qiao/Library/Application Support/Claude/claude_desktop_config.json",
                        configExists: true,
                        configured: false
                    )
                ),
                AgentEnvironmentItemWire(
                    id: "codex-mcp",
                    kind: "mcp_host",
                    executable: "/Users/ke-qiao/.local/bin/codex",
                    executableSource: "local_bin",
                    cliVersion: "0.173.0-alpha.4.1",
                    desktopApp: "/Applications/Codex.app",
                    desktopVersion: "26.1123.101703",
                    auth: "not_applicable",
                    mcpHost: "codex",
                    mcpSetup: MCPHostSetupStatusWire(
                        host: "codex",
                        defaultRole: "codex-mcp",
                        configPath: "/Users/ke-qiao/.codex/config.toml",
                        configExists: true,
                        configured: false
                    )
                ),
                AgentEnvironmentItemWire(
                    id: "deepseek-harness",
                    kind: "discovery_only",
                    desktopApp: "/Applications/DeepSeek Harness.app",
                    desktopVersion: "0.2.0-rc.2"
                ),
                AgentEnvironmentItemWire(
                    id: "hermes",
                    kind: "discovery_only",
                    executable: "/Users/ke-qiao/.local/bin/hermes",
                    executableSource: "local_bin"
                ),
                AgentEnvironmentItemWire(
                    id: "grok",
                    kind: "discovery_only",
                    executable: "/Users/ke-qiao/.local/bin/grok",
                    executableSource: "local_bin",
                    cliVersion: "1.0.92"
                ),
                AgentEnvironmentItemWire(id: "aider", kind: "discovery_only"),
                AgentEnvironmentItemWire(id: "gemini-cli", kind: "discovery_only"),
                AgentEnvironmentItemWire(id: "opencode", kind: "discovery_only"),
                AgentEnvironmentItemWire(id: "cursor-cli", kind: "discovery_only"),
                AgentEnvironmentItemWire(id: "pi", kind: "discovery_only"),
                AgentEnvironmentItemWire(id: "deveco-code", kind: "discovery_only")
            ]
        )
    }

    private static func fillRunning(_ store: WorkbenchStore, now: Date) {
        let tasks: [[String: Any]] = [
            task(1, "agy", slug: "plan", "针对用户需求给出简明实现方案：共享接口、前端任务、后端任务与验收条件。", "completed", planText),
            task(2, "claude", slug: "frontend", "在当前独立工作目录中按共享接口实现前端任务，并说明修改的文件。", "completed", frontendChange),
            task(3, "codex", slug: "backend", "在当前独立工作目录中按共享接口实现后端任务，并说明修改的文件。", "claimed", nil),
            task(4, "integrator", slug: "test", "合并两个编码分支的候选提交，并运行操作者指定的集成校验命令。", "queued", nil),
            task(5, "agy", slug: "report", "总结本次集成的改动、测试命令与结果，以及合入前需要核对的要点。", "queued", nil)
        ]
        store.snapshot = snapshot(tasks, edges: [(1, 2), (1, 3), (2, 4), (3, 4), (4, 5)], status: "running", cursor: 10)
        store.events = events(now: now, steps: [
            (1, "task_created", "queued", 700), (2, "task_created", "queued", 700), (3, "task_created", "queued", 700),
            (4, "task_created", "queued", 700), (5, "task_created", "queued", 700),
            (1, "task_status", "claimed", 660), (1, "task_status", "completed", 540),
            (2, "task_status", "claimed", 535), (3, "task_status", "claimed", 535),
            (2, "task_status", "completed", 120)
        ])
        store.driverStatus = decode(["state": "running", "mode": "background", "pid": 48291, "log": "\(runDir)/driver.log"])
        store.savedRunConfig = decode(["project": root, "work_dir": "\(runDir)/worktrees", "check": ["cargo", "test", "--offline"]])
        store.sessions = [session(now: now)]
        store.inventory = inventory(now: now, online: true)
        store.modelPolicy = decode(["require_choice": false, "awaiting": [Any]()])
        let liveUsage = TokenUsageWire(inputTokens: 18_420, outputTokens: 1_260, cacheReadTokens: 14_200, cacheWriteTokens: 1_800)
        store.taskAttempts[3] = [
            AttemptWire(number: 1, status: "claimed", result: nil, requestedModel: "gpt-5.3-codex", modelSelected: true, usage: liveUsage)
        ]
        let iso = ISO8601DateFormatter()
        iso.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        store.taskActivityStreams[3] = TaskActivityStreamState(
            taskID: 3,
            attempt: 1,
            events: [
                AgentActivityEventWire(seq: 1, kind: "turn_started", timestamp: iso.string(from: now.addingTimeInterval(-310))),
                AgentActivityEventWire(seq: 2, kind: "tool_started", timestamp: iso.string(from: now.addingTimeInterval(-284))),
                AgentActivityEventWire(seq: 3, kind: "tool_completed", timestamp: iso.string(from: now.addingTimeInterval(-261))),
                AgentActivityEventWire(seq: 4, kind: "message", timestamp: iso.string(from: now.addingTimeInterval(-215))),
                AgentActivityEventWire(seq: 5, kind: "tool_started", timestamp: iso.string(from: now.addingTimeInterval(-168)))
            ],
            nextCursor: 5,
            truncated: false,
            usage: liveUsage
        )
        store.runUsage = RunUsageWire(agents: [
            AgentUsageWire(
                agent: "claude",
                attempts: 1,
                reportedAttempts: 1,
                tokens: TokenUsageWire(inputTokens: 24_600, outputTokens: 2_180, cacheReadTokens: 18_400, cacheWriteTokens: 3_100),
                fieldAttempts: FieldAttemptsWire(inputTokens: 1, outputTokens: 1, cacheReadTokens: 1, cacheWriteTokens: 1)
            ),
            AgentUsageWire(
                agent: "codex",
                attempts: 1,
                reportedAttempts: 1,
                tokens: liveUsage,
                fieldAttempts: FieldAttemptsWire(inputTokens: 1, outputTokens: 1, cacheReadTokens: 1, cacheWriteTokens: 1)
            )
        ])
        store.liveTaskWork[3] = LiveTaskWorkSnapshot(
            taskID: 3,
            attempt: 1,
            worktreePath: "\(runDir)/worktrees/3-codex-1",
            worktreeExists: true,
            touchedFiles: [
                LiveTouchedFile(path: "src/ready.rs", kind: .added),
                LiveTouchedFile(path: "src/main.rs", kind: .modified)
            ],
            liveDiff: backendDiff
        )
    }

    private static func fillDispatch(_ store: WorkbenchStore, now: Date) {
        let planInstruction = """
        将需求拆解为彼此独立的修改任务。后端修改交由 codex，界面修改交由 claude，仅派发本次需求实际需要的角色。

        User request
        修复探针在冷启动阶段返回 500 的问题

        Dispatch result contract
        Return one JSON object as the result string: {"summary":"shared context","tasks":[{"agent":"<role>","instruction":"specific assignment"}]}. Return 1–2 tasks. Choose each role from [codex, claude]. Workers receive the summary, the user request and their own assignment.
        """
        let tasks: [[String: Any]] = [
            ["id": 1, "agent": "agy", "instruction": "Task [plan]\n" + planInstruction, "status": "queued", "result": NSNull()],
            task(2, "integrator", slug: "test", "合并派出的全部候选提交并运行项目校验命令。", "queued", nil, request: "修复探针在冷启动阶段返回 500 的问题"),
            task(3, "agy", slug: "report", "根据真实集成结果，简明汇报代码差异、测试结论与候选提交号。", "queued", nil, request: "修复探针在冷启动阶段返回 500 的问题")
        ]
        store.snapshot = snapshot(tasks, edges: [(1, 2), (2, 3)], status: "pending", cursor: 3)
        store.events = events(now: now, steps: [
            (1, "task_created", "queued", 95), (2, "task_created", "queued", 95), (3, "task_created", "queued", 95)
        ])
        store.driverStatus = decode(["state": "running", "mode": "background", "pid": 48204, "log": "\(runDir)/driver.log"])
        store.savedRunConfig = decode(["project": root, "work_dir": "\(runDir)/worktrees", "check": ["cargo", "test", "--offline"]])
        store.sessions = []
        store.inventory = inventory(now: now, online: false)
        store.modelPolicy = decode(["require_choice": false, "awaiting": [Any]()])
    }

    // MARK: Builders

    private static func task(
        _ id: Int, _ agent: String, slug: String, _ body: String, _ status: String, _ result: String?,
        feedback: (Int, String)? = nil, request: String = DemoData.request
    ) -> [String: Any] {
        var instruction = "Task [\(slug)]\n\(body)\n\nUser request\n\(request)"
        if let feedback {
            instruction += "\n\nOperator feedback after attempt \(feedback.0)\n\(feedback.1)"
        }
        return ["id": id, "agent": agent, "instruction": instruction, "status": status, "result": result ?? NSNull()]
    }

    private static func snapshot(_ tasks: [[String: Any]], edges: [(Int, Int)], status: String, cursor: Int,
                                 approval: [String: Any]? = nil) -> SnapshotWire? {
        var document: [String: Any] = [
            "project": ["root": root, "base": base, "branch": "refs/heads/main"],
            "tasks": tasks,
            "edges": edges.map { ["from": $0.0, "to": $0.1] },
            "status": status,
            "cursor": cursor
        ]
        document["approval"] = approval
        return decode(document)
    }

    private static func events(now: Date, steps: [(Int, String, String, TimeInterval)]) -> [RunEventWire] {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        let raw: [[String: Any]] = steps.enumerated().map { index, step in
            ["seq": index + 1, "task_id": step.0, "kind": step.1, "status": step.2,
             "timestamp": formatter.string(from: now.addingTimeInterval(-step.3))]
        }
        return decode(raw) ?? []
    }

    private static func session(now: Date) -> MCPSessionWire {
        let ms = UInt64(now.timeIntervalSince1970 * 1000)
        return decode([
            "session_id": "9f3c2a7be14d4f0aa8c6d2e5b7f19a30", "agent": "agy", "client_name": "antigravity-cli",
            "source": "mcp-stdio", "connected_at_ms": ms - 2_400_000, "last_seen_ms": ms
        ])!
    }

    private static func inventory(now: Date, online: Bool) -> InventoryWire? {
        let sessions: [Any] = online ? [[
            "session_id": "9f3c2a7be14d4f0aa8c6d2e5b7f19a30", "agent": "agy", "client_name": "antigravity-cli",
            "source": "mcp-stdio", "connected_at_ms": 0, "last_seen_ms": 0
        ]] : []
        return decode([
            "project": ["root": root, "base": base, "branch": "refs/heads/main"],
            "driver": ["state": "running", "mode": "background", "pid": 48291],
            "agents": [
                ["id": "agy", "adapter": "mcp", "executable": "/Users/ke-qiao/.local/bin/agy", "desktop_app": "/Applications/Antigravity.app", "tasks": [Any](), "sessions": sessions],
                ["id": "aider", "adapter": "discovery_only", "executable": NSNull(), "desktop_app": NSNull(), "tasks": [Any](), "sessions": [Any]()],
                ["id": "claude", "adapter": "native", "executable": "/Users/ke-qiao/.local/bin/claude", "desktop_app": "/Applications/Claude.app", "tasks": [Any](), "sessions": [Any]()],
                ["id": "codex", "adapter": "native", "executable": "/opt/homebrew/bin/codex", "desktop_app": NSNull(), "tasks": [Any](), "sessions": [Any]()]
            ]
        ])
    }

    private static func change(_ worktree: String, _ commit: String, _ summary: String, _ diffstat: String, log: String? = nil) -> String {
        let object: [String: Any] = [
            "project": ["root": root, "base": base, "branch": "refs/heads/main"],
            "worktree": "\(runDir)/worktrees/\(worktree)",
            "commit": commit,
            "summary": summary,
            "diffstat": diffstat,
            "check_log": log ?? NSNull()
        ]
        let data = try! JSONSerialization.data(withJSONObject: object)
        return String(decoding: data, as: UTF8.self)
    }

    private static func decode<T: Decodable>(_ object: Any) -> T? {
        guard let data = try? JSONSerialization.data(withJSONObject: object) else { return nil }
        return try? JSONDecoder().decode(T.self, from: data)
    }

    // MARK: Content

    static let planText = """
    **共享接口**　`GET /api/ready` 就绪时返回 `200` 与 `{"ready":true}`，冷启动阶段返回 `503`。

    **前端**　在状态页顶部加入就绪徽标，每 5 秒轮询一次，失败时显示“启动中”。

    **后端**　新增 `ready()` 路由，并为两种状态各写一条单元测试。
    """

    static let reportText = """
    已合并前后端改动，在集成工作树中运行 `cargo test --offline`，**12 项测试全部通过**。

    候选提交 `39c0577` 修改了 4 个文件。合入前建议重点看两处：`src/ready.rs` 中未就绪分支的状态码，以及 `ReadyBadge` 的轮询间隔是否符合预期。
    """

    static var frontendChange: String {
        change("2-claude-1", "8a41f02c9e1d7b3a5f60c2e4d8b19a7f3c5e2d10",
               "新增 ReadyBadge 组件，轮询 /api/ready 并在状态页顶部展示就绪状态。",
               " web/src/ReadyBadge.tsx | 31 +++++++++\n web/src/StatusPage.tsx |  6 +++---\n 2 files changed, 34 insertions(+), 3 deletions(-)")
    }

    static var backendChangeV1: String {
        change("3-codex-1", "b02e6d1f4a8c93e7d5b1f0a2c6e48d9b7a3f5c21",
               "新增 /api/ready 路由，未就绪时返回 500。",
               " src/ready.rs | 14 ++++++++++++++\n src/main.rs  |  2 ++\n 2 files changed, 16 insertions(+)")
    }

    static var backendChange: String {
        change("3-codex-2", "c419e8b27d5a0f6e3b1c9d84a2e7f05b6d3c1a98",
               "未就绪时改为返回 503，响应体保持 JSON；补充 `responds_200_when_ready` 与 `responds_503_when_starting` 两条测试。",
               " src/ready.rs | 18 ++++++++++++++----\n src/main.rs  |  4 ++++\n 2 files changed, 18 insertions(+), 4 deletions(-)")
    }

    static var integrationChange: String {
        change("4-integration-1", integrationCommit,
               "Combined worker changes passed the operator check",
               " src/main.rs            |  4 +\n src/ready.rs           | 18 +-\n web/src/ReadyBadge.tsx | 31 +\n web/src/StatusPage.tsx |  6 +-\n 4 files changed, 52 insertions(+), 7 deletions(-)",
               log: "\(runDir)/worktrees/.git/worktrees/4-integration-1/qiao-check.log")
    }

    static let backendDiff = """
    diff --git a/src/ready.rs b/src/ready.rs
    index 1b2c3d4..5e6f7a8 100644
    --- a/src/ready.rs
    +++ b/src/ready.rs
    @@ -1,14 +1,24 @@
     use axum::{http::StatusCode, Json};
     use serde_json::{json, Value};
    +use crate::state::AppState;

    -pub async fn handler() -> (StatusCode, Json<Value>) {
    -    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ready": false })))
    +pub async fn handler(state: AppState) -> (StatusCode, Json<Value>) {
    +    if state.is_ready() {
    +        (StatusCode::OK, Json(json!({ "ready": true })))
    +    } else {
    +        (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "ready": false })))
    +    }
     }
    diff --git a/src/main.rs b/src/main.rs
    index 3b18e51..a1f9c02 100644
    --- a/src/main.rs
    +++ b/src/main.rs
    @@ -12,6 +12,10 @@ async fn main() {
         let app = Router::new()
             .route("/api/status", get(status::handler))
    +        .route("/api/ready", get(ready::handler))
    +        .with_state(state);
    +
    +    tracing::info!("listening on {addr}");
         axum::serve(listener, app).await.unwrap();
     }
    """

    static let integrationDiff = backendDiff + "\n" + """
    diff --git a/web/src/ReadyBadge.tsx b/web/src/ReadyBadge.tsx
    new file mode 100644
    index 0000000..7c1d2e3
    --- /dev/null
    +++ b/web/src/ReadyBadge.tsx
    @@ -0,0 +1,18 @@
    +import { useEffect, useState } from "react";
    +
    +export function ReadyBadge() {
    +  const [ready, setReady] = useState<boolean | null>(null);
    +
    +  useEffect(() => {
    +    const tick = () =>
    +      fetch("/api/ready").then((r) => setReady(r.ok)).catch(() => setReady(false));
    +    tick();
    +    const id = setInterval(tick, 5000);
    +    return () => clearInterval(id);
    +  }, []);
    +
    +  if (ready === null) return null;
    +  return <span className={ready ? "badge ok" : "badge warn"}>{ready ? "就绪" : "启动中"}</span>;
    +}
    diff --git a/web/src/StatusPage.tsx b/web/src/StatusPage.tsx
    index 9a8b7c6..d5e4f3a 100644
    --- a/web/src/StatusPage.tsx
    +++ b/web/src/StatusPage.tsx
    @@ -1,9 +1,9 @@
    -import { Header } from "./Header";
    +import { Header } from "./Header";
    +import { ReadyBadge } from "./ReadyBadge";

     export function StatusPage() {
       return (
    -    <Header title="服务状态" />
    +    <Header title="服务状态" trailing={<ReadyBadge />} />
       );
     }
    """

    static let checkLog = """
    Command ["cargo","test","--offline"]
       Compiling qiao-service v0.4.2 (/worktrees/4-integration-1)
        Finished `test` profile [unoptimized + debuginfo] target(s) in 3.41s
         Running unittests src/main.rs (target/debug/deps/qiao_service-6f1e2d)

    running 12 tests
    test ready::responds_200_when_ready ... ok
    test ready::responds_503_when_starting ... ok
    test status::reports_version ... ok
    test status::reports_uptime ... ok
    test result: ok. 12 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s

    Exit exit status: 0
    """
}
