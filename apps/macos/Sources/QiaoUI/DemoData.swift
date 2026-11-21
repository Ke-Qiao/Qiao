import Foundation
import QiaoKit
import SwiftUI

/// Fixture runs used by the snapshot tool. Every value is decoded through the same
/// wire models the live client uses, so fixtures cannot drift from the protocol.
@MainActor
public enum DemoData {
    public enum Scenario: String, CaseIterable, Sendable {
        case review
        case running
        case dispatch
        case welcome
    }

    static let root = "/Users/ke-qiao/Developer/qiao-service"
    static let base = "6328d4ca0b4c5610c98119597af97661ee4afdc6"
    static let request = "为服务添加 /ready 就绪探针，并在状态页实时展示服务是否就绪"
    static let runDir = "/Users/ke-qiao/Library/Application Support/Qiao/Runs/2026-11-21T23-02-11-a3f9c1"

    public static func makeStore(_ scenario: Scenario) -> WorkbenchStore {
        let store = WorkbenchStore(preview: true)
        store.resolvedExecutableURL = URL(fileURLWithPath: "/usr/local/bin/qiao")
        guard scenario != .welcome else { return store }

        let now = Date()
        let mainID = UUID()
        let mainTitle = scenario == .dispatch ? "修复探针冷启动时返回 500" : "为服务添加 /ready 就绪探针"
        let mainStatus: String
        switch scenario {
        case .review: mainStatus = "completed"
        case .running: mainStatus = "running"
        default: mainStatus = "pending"
        }

        let fypRoot = "/Users/ke-qiao/Developer/FYP"
        let aliaRoot = "/Users/ke-qiao/Developer/project-alia"

        store.runs = [
            RunRecord(id: mainID, title: mainTitle, databasePath: "\(runDir)/run.sqlite",
                      workDirPath: "\(runDir)/worktrees", projectPath: root,
                      checkCommand: ["cargo", "test", "--offline"],
                      createdAt: now.addingTimeInterval(-1_900), lastKnownStatus: mainStatus),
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
            RunRecord(title: "旧版调度原型归档对照", databasePath: "/tmp/arch1.sqlite", workDirPath: "/tmp/arch1",
                      projectPath: aliaRoot, checkCommand: ["cargo", "test"],
                      createdAt: now.addingTimeInterval(-6 * 86_400), lastKnownStatus: "completed", isApproved: true, isArchived: true)
        ]
        store.selectedRunID = mainID

        switch scenario {
        case .review: fillReview(store, now: now)
        case .running: fillRunning(store, now: now)
        case .dispatch: fillDispatch(store, now: now)
        case .welcome: break
        }
        return store
    }

    public static func composer(_ store: WorkbenchStore) -> some View {
        ComposerSheet(store: store)
    }

    // MARK: Scenarios

    private static func fillReview(_ store: WorkbenchStore, now: Date) {
        let tasks: [[String: Any]] = [
            task(1, "agy", slug: "plan", "针对用户需求给出简明实现方案：共享接口、前端任务、后端任务与验收条件。", "completed", planText),
            task(2, "claude", slug: "frontend", "在当前独立工作目录中按共享接口实现前端任务，并说明修改的文件。", "completed", frontendChange),
            task(3, "codex", slug: "backend", "在当前独立工作目录中按共享接口实现后端任务，并说明修改的文件。", "completed", backendChange,
                 feedback: (1, "未就绪时请返回 503 而不是 500，并保持响应体为 JSON。")),
            task(4, "integrator", slug: "test", "合并两个编码分支的候选提交，并运行操作者指定的集成校验命令。", "completed", integrationChange),
            task(5, "agy", slug: "report", "总结本次集成的改动、测试命令与结果，以及合入前需要核对的要点。", "completed", reportText)
        ]
        store.snapshot = snapshot(tasks, edges: [(1, 2), (1, 3), (2, 4), (3, 4), (4, 5)], status: "completed", cursor: 16)
        store.events = events(now: now, steps: [
            (1, "task_created", "queued", 1_880), (2, "task_created", "queued", 1_880), (3, "task_created", "queued", 1_880),
            (4, "task_created", "queued", 1_880), (5, "task_created", "queued", 1_880),
            (1, "task_status", "claimed", 1_850), (1, "task_status", "completed", 1_760),
            (2, "task_status", "claimed", 1_755), (3, "task_status", "claimed", 1_755),
            (2, "task_status", "completed", 1_540), (3, "task_status", "completed", 1_480),
            (3, "review_requested", "queued", 1_200), (3, "task_status", "completed", 900),
            (4, "task_status", "claimed", 880), (4, "task_status", "completed", 640),
            (5, "task_status", "completed", 410)
        ])
        store.driverStatus = decode(["state": "completed", "mode": "background", "pid": 48291, "log": "\(runDir)/run.sqlite.driver/driver.log"])
        store.savedRunConfig = decode(["project": root, "work_dir": "\(runDir)/worktrees", "check": ["cargo", "test", "--offline"]])
        store.sessions = [session(now: now)]
        store.inventory = inventory(now: now, online: true)
        store.modelPolicy = decode(["require_choice": false, "awaiting": [Any]()])
        store.taskReviews[4] = decode([
            "task_id": 4, "attempt": 1, "commit": "39c05770fdfbff310c20bc5fc51e369e692476ce",
            "diff": integrationDiff, "diff_truncated": false, "check_log": checkLog, "log_truncated": false
        ])
        store.taskReviews[3] = decode([
            "task_id": 3, "attempt": 2, "commit": "c419e8b27d5a0f6e3b1c9d84a2e7f05b6d3c1a98",
            "diff": backendDiff, "diff_truncated": false, "log_truncated": false
        ])
        store.taskAttempts[3] = decode([
            ["number": 1, "status": "completed", "result": backendChangeV1, "requested_model": NSNull(), "model_selected": false],
            ["number": 2, "status": "completed", "result": backendChange, "requested_model": "gpt-5.3-codex", "model_selected": true]
        ])
        store.modelCatalogs["codex"] = decode(["agent": "codex", "source": "codex_cli", "models": ["gpt-5.3-codex", "gpt-5.3-codex-mini"]])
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
        store.taskAttempts[3] = decode([
            ["number": 1, "status": "claimed", "result": NSNull(), "requested_model": "gpt-5.3-codex", "model_selected": true]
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

    private static func snapshot(_ tasks: [[String: Any]], edges: [(Int, Int)], status: String, cursor: Int) -> SnapshotWire? {
        decode([
            "project": ["root": root, "base": base, "branch": "refs/heads/main"],
            "tasks": tasks,
            "edges": edges.map { ["from": $0.0, "to": $0.1] },
            "status": status,
            "cursor": cursor,
            "approval": NSNull()
        ])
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
        change("4-integration-1", "39c05770fdfbff310c20bc5fc51e369e692476ce",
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
