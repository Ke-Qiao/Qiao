# Wave A 验收记录

基准提交为 `6030d60`。普通文件夹交付、自动检查、报告解析及启动按钮的专项测试通过。完整测试在受限的 macOS 工作区内仍有失败。下面的日志链接指向本次机器上的 `apps/macos/.build/`，它们不会随 Git 提交分发。

## 接口和操作

- `submit`、`pipeline`、`submit-auto` 和 `run` 接受普通文件夹及尚无提交的 Git 项目。在私有副本内建立初始版本，已有 Git 历史的项目继续使用原仓库的隔离与批准流程。旧版项目省略 `workspace_kind` 时按 `git` 读取。普通文件夹记录 `workspace_kind: "folder"` 和 `shadow_repo`。[项目模型](../crates/core/src/pipeline.rs) · [创建副本](../crates/cli/src/git/folder.rs)
- `run`、`start`、`drive` 接受 `--check-mode auto|ai-review-only|custom`。JSON `start` 和 `run_config` 使用 `check_mode`，其中 AI 模式写作 `ai_review_only`。自动模式在合并结果中识别 Rust、Swift、npm、pytest 和 Go 测试。有脚本且失败会阻止集成。未发现脚本或选择仅 AI 审查时，日志说明实际完成的合并与文件完整性检查。[检查实现](../crates/cli/src/checks.rs) · [后端协议](backend-api.md)
- 普通文件夹默认 `approve` 等同 `--mode apply`。外部修改与候选涉及同一文件时拒绝写入。可用 `--mode export --target-dir <绝对路径>` 导出完整候选。JSON 使用 `mode`、`target_dir`，回执包含 `delivered_commit` 和交付路径。应用回执中的 `rollback_dir` 提供原件及恢复清单。采用备份路径交付，恢复由用户按清单完成。原地应用要求相同卷可暂存并支持硬链接。[交付与恢复说明](backend-api.md#交付普通文件夹) · [交付实现](../crates/cli/src/git/folder/delivery.rs)
- 标准模式缺省开启，可在「设置 → 常规 → 开发者模式」切换工程视图。默认动态模板使用原生 AGY 规划、可选执行器实现、集成器检查、AGY 汇报。「复制给 Gemini 解读」复制中文提问和完整技术正文，旧报告缺少稳定标题时保留全文。[动态模板](../examples/dispatch.json) · [偏好设置](../apps/macos/Sources/QiaoUI/SettingsAndCommands.swift) · [报告显示](../apps/macos/Sources/QiaoUI/ReportPresentation.swift)

## 实测结果

| 项目 | 本次结果 | 记录 |
| --- | --- | --- |
| Rust 构建 | 使用工作区 TMPDIR，`cargo build --locked` 成功生成 `target/debug/qiao`。未设置可写临时目录时 clang 链接失败。 | [成功构建](../apps/macos/.build/cargo-build-workspace-tmp.log) · [默认临时目录限制](../apps/macos/.build/cargo-build-final.log) |
| 请求的 `cargo test --locked` | 到 CLI 二进制单元测试为止，72 通过、2 失败，随后停止。这两个失败均报告 macOS 启动标识读取权限不足。 | [原始输出](../apps/macos/.build/cargo-requested-final.log) |
| CLI 全部测试目标 | 加 `--no-fail-fast` 后 148 通过、55 失败；相同沙箱中的原版为 136 通过、55 失败。逐个比对了全部失败名称，两组相同。 | [本次](../apps/macos/.build/cargo-final.log) · [原版](../apps/macos/.build/reference-cargo.log) |
| 核心库 | `cargo test --locked -p qiao-core --no-fail-fast` 共 120 通过、0 失败。 | [核心测试](../apps/macos/.build/core-final.log) |
| 文件夹 | 3 个单元测试和 3 个端到端测试均通过。覆盖隔离编辑、审阅、默认应用、备份、拒绝冲突、原件的路径保护、导出、重试及未提交过的仓库。另对一个真实普通只读目录执行提交，源文件和副本内容一致，副本权限为 0700，源目录没有生成 .git。 | [单元](../apps/macos/.build/folder-unit.log) · [端到端](../apps/macos/.build/folder-e2e.log) · [普通目录](../apps/macos/.build/ordinary-folder-smoke.log) |
| 检查模式 | 6 个专项测试均通过。包括从合并后的文件检测命令、运行并识别失败的 Cargo 测试、自定义 shell、静态目录免命令、仅 AI 审查，以及 GUI PATH 下实际启动准备和检查命令。以上专项 Rust 测试已计入 CLI 结果。 | [命令与模式](../apps/macos/.build/check-modes-unit.log) · [合并](../apps/macos/.build/check-modes-merge.log) · [PATH](../apps/macos/.build/check-modes-path.log) · [后台驱动](../apps/macos/.build/check-modes-api.log) |
| macOS | 指定的 Swift 默认构建系统链接测试时返回 `permissionDenied`。在相同环境中使用 SwiftPM 原生构建系统，针对新建的二进制，XCTest 4/4 通过，Swift Testing 207/209 通过。两个失败均为已有的恢复测试，在 `6030d60` 上重复运行也失败。 | [默认构建](../apps/macos/.build/swift-command-final.log) · [本次完整套件](../apps/macos/.build/swift-suite-final.log) · [原版恢复测试](../apps/macos/.build/reference-swift.log) |
| 界面 | AppKit 测试读取两个实际按钮，确认输入目标并保留自动检查即可启动。带集成节点时，启动页在命令留空且选择自定义模式时会禁用按钮。 | [4 个界面测试](../apps/macos/.build/mac-start-buttons.log) · [按钮测试源码](../apps/macos/Tests/QiaoUITests/Phase3PolishTests.swift) |
| 34 张界面快照 | 本次和原版在同一沙箱渲染的 34 对 PNG 逐字节相同。与仓库内 Retina 图比较，两版各有 34 个尺寸不符，均为 0/34。已核对仓库内的基准 PNG 无变动。演示数据使用独立的开发者模式夹具，实际应用使用标准模式。 | [同环境比较](../apps/macos/.build/final-snapshot-compare.log) · [本次与 Retina 基准](../apps/macos/.build/mac-snapshots.log) · [原版与 Retina 基准](../apps/macos/.build/reference-snapshots.log) · [演示数据](../apps/macos/Sources/QiaoUI/DemoData.swift) |

两个失败的 Swift 用例是 `Completed activity and integration logs reach their final page without a new run event` 和 `Deleting a cancelled local claim keeps its live child's worktree`。同沙箱内，原版也无法记录本机进程的启动标识。真实登录账号下的 AGY/Codex 往返、真实 Retina 桌面和外接文件系统的交付仍待验证。自动化端到端用例使用本地受控执行器。[恢复测试](../apps/macos/Tests/QiaoKitTests/RunStoreRecoveryTests.swift) · [交付测试夹具](../crates/cli/tests/folder_workspace.rs)

## 完整改动文件

共 75 个文件，包括本记录。Cargo 依赖清单、锁文件和快照基准均无改动。

### 后端与核心库（39）

- [crates/cli/src/analytics.rs](../crates/cli/src/analytics.rs)
- [crates/cli/src/api.rs](../crates/cli/src/api.rs)
- [crates/cli/src/backend.rs](../crates/cli/src/backend.rs)
- [crates/cli/src/backend/approval_tests.rs](../crates/cli/src/backend/approval_tests.rs)
- [crates/cli/src/background.rs](../crates/cli/src/background.rs)
- [crates/cli/src/checks.rs](../crates/cli/src/checks.rs)
- [crates/cli/src/coding_host.rs](../crates/cli/src/coding_host.rs)
- [crates/cli/src/collisions.rs](../crates/cli/src/collisions.rs)
- [crates/cli/src/config.rs](../crates/cli/src/config.rs)
- [crates/cli/src/conflict_resolver.rs](../crates/cli/src/conflict_resolver.rs)
- [crates/cli/src/delivery_ext.rs](../crates/cli/src/delivery_ext.rs)
- [crates/cli/src/diff_attribution.rs](../crates/cli/src/diff_attribution.rs)
- [crates/cli/src/gc.rs](../crates/cli/src/gc.rs)
- [crates/cli/src/git.rs](../crates/cli/src/git.rs)
- [crates/cli/src/git/folder.rs](../crates/cli/src/git/folder.rs)
- [crates/cli/src/git/folder/delivery.rs](../crates/cli/src/git/folder/delivery.rs)
- [crates/cli/src/git/folder/tests.rs](../crates/cli/src/git/folder/tests.rs)
- [crates/cli/src/inventory.rs](../crates/cli/src/inventory.rs)
- [crates/cli/src/main.rs](../crates/cli/src/main.rs)
- [crates/cli/src/playbook.rs](../crates/cli/src/playbook.rs)
- [crates/cli/src/project_runs.rs](../crates/cli/src/project_runs.rs)
- [crates/cli/src/qiaorun.rs](../crates/cli/src/qiaorun.rs)
- [crates/cli/src/runner.rs](../crates/cli/src/runner.rs)
- [crates/cli/src/steering.rs](../crates/cli/src/steering.rs)
- [crates/cli/src/templates.rs](../crates/cli/src/templates.rs)
- [crates/core/src/contract_gate.rs](../crates/core/src/contract_gate.rs)
- [crates/core/src/frozen_git.rs](../crates/core/src/frozen_git.rs)
- [crates/core/src/frozen_git/binding.rs](../crates/core/src/frozen_git/binding.rs)
- [crates/core/src/frozen_git/tests.rs](../crates/core/src/frozen_git/tests.rs)
- [crates/core/src/lib.rs](../crates/core/src/lib.rs)
- [crates/core/src/operator_steering/tests.rs](../crates/core/src/operator_steering/tests.rs)
- [crates/core/src/pipeline.rs](../crates/core/src/pipeline.rs)
- [crates/core/src/review.rs](../crates/core/src/review.rs)
- [crates/core/src/review_evidence.rs](../crates/core/src/review_evidence.rs)
- [crates/core/src/snapshot_read.rs](../crates/core/src/snapshot_read.rs)
- [crates/core/src/snapshot_read/artifact.rs](../crates/core/src/snapshot_read/artifact.rs)
- [crates/core/src/snapshot_read/check_log.rs](../crates/core/src/snapshot_read/check_log.rs)
- [crates/core/src/state_machine/f5_tests.rs](../crates/core/src/state_machine/f5_tests.rs)
- [crates/core/src/view.rs](../crates/core/src/view.rs)

### Rust 集成测试（4）

- [crates/cli/tests/folder_workspace.rs](../crates/cli/tests/folder_workspace.rs)
- [crates/cli/tests/mcp_stdio.rs](../crates/cli/tests/mcp_stdio.rs)
- [crates/cli/tests/service.rs](../crates/cli/tests/service.rs)
- [crates/core/tests/snapshot_exports.rs](../crates/core/tests/snapshot_exports.rs)

### macOS 应用（20）

- [apps/macos/Sources/QiaoKit/QiaoIPCClient.swift](../apps/macos/Sources/QiaoKit/QiaoIPCClient.swift)
- [apps/macos/Sources/QiaoKit/RunStore+Attachment.swift](../apps/macos/Sources/QiaoKit/RunStore+Attachment.swift)
- [apps/macos/Sources/QiaoKit/RunStore+Operations.swift](../apps/macos/Sources/QiaoKit/RunStore+Operations.swift)
- [apps/macos/Sources/QiaoKit/RunStore+Persistence.swift](../apps/macos/Sources/QiaoKit/RunStore+Persistence.swift)
- [apps/macos/Sources/QiaoKit/RunStore.swift](../apps/macos/Sources/QiaoKit/RunStore.swift)
- [apps/macos/Sources/QiaoKit/WireModels.swift](../apps/macos/Sources/QiaoKit/WireModels.swift)
- [apps/macos/Sources/QiaoSnapshots/main.swift](../apps/macos/Sources/QiaoSnapshots/main.swift)
- [apps/macos/Sources/QiaoUI/ApprovalBar.swift](../apps/macos/Sources/QiaoUI/ApprovalBar.swift)
- [apps/macos/Sources/QiaoUI/ComposerSheet.swift](../apps/macos/Sources/QiaoUI/ComposerSheet.swift)
- [apps/macos/Sources/QiaoUI/DemoData.swift](../apps/macos/Sources/QiaoUI/DemoData.swift)
- [apps/macos/Sources/QiaoUI/FlowView.swift](../apps/macos/Sources/QiaoUI/FlowView.swift)
- [apps/macos/Sources/QiaoUI/HomeDashboardView.swift](../apps/macos/Sources/QiaoUI/HomeDashboardView.swift)
- [apps/macos/Sources/QiaoUI/MenuBarCompanionView.swift](../apps/macos/Sources/QiaoUI/MenuBarCompanionView.swift)
- [apps/macos/Sources/QiaoUI/ReportPresentation.swift](../apps/macos/Sources/QiaoUI/ReportPresentation.swift)
- [apps/macos/Sources/QiaoUI/RootView.swift](../apps/macos/Sources/QiaoUI/RootView.swift)
- [apps/macos/Sources/QiaoUI/RunHeader.swift](../apps/macos/Sources/QiaoUI/RunHeader.swift)
- [apps/macos/Sources/QiaoUI/RunInspector.swift](../apps/macos/Sources/QiaoUI/RunInspector.swift)
- [apps/macos/Sources/QiaoUI/SettingsAndCommands.swift](../apps/macos/Sources/QiaoUI/SettingsAndCommands.swift)
- [apps/macos/Sources/QiaoUI/TaskInspector.swift](../apps/macos/Sources/QiaoUI/TaskInspector.swift)
- [apps/macos/Sources/QiaoUI/UIState.swift](../apps/macos/Sources/QiaoUI/UIState.swift)

### Swift 测试（8）

- [apps/macos/Tests/QiaoKitTests/Phase1DesktopWireTests.swift](../apps/macos/Tests/QiaoKitTests/Phase1DesktopWireTests.swift)
- [apps/macos/Tests/QiaoKitTests/PipelineCommandTests.swift](../apps/macos/Tests/QiaoKitTests/PipelineCommandTests.swift)
- [apps/macos/Tests/QiaoKitTests/RunStoreRecoveryTests.swift](../apps/macos/Tests/QiaoKitTests/RunStoreRecoveryTests.swift)
- [apps/macos/Tests/QiaoKitTests/Wave4ReviewDeliveryTests.swift](../apps/macos/Tests/QiaoKitTests/Wave4ReviewDeliveryTests.swift)
- [apps/macos/Tests/QiaoUITests/Phase3PolishTests.swift](../apps/macos/Tests/QiaoUITests/Phase3PolishTests.swift)
- [apps/macos/Tests/QiaoUITests/ReportPresentationTests.swift](../apps/macos/Tests/QiaoUITests/ReportPresentationTests.swift)
- [apps/macos/Tests/QiaoUITests/Wave6HubRecipesUITests.swift](../apps/macos/Tests/QiaoUITests/Wave6HubRecipesUITests.swift)
- [apps/macos/Tests/QiaoUITests/WorkbenchEditorTests.swift](../apps/macos/Tests/QiaoUITests/WorkbenchEditorTests.swift)

### 模板和文档（4）

- [README.md](../README.md)
- [docs/backend-api.md](../docs/backend-api.md)
- [docs/wave-a-verification.md](../docs/wave-a-verification.md)
- [examples/dispatch.json](../examples/dispatch.json)
