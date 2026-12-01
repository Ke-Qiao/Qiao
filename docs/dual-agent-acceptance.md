# AGY 同时派单给 Claude Code 和 Codex

2026-11-21，在 macOS 上用一个独立的 Rust 项目跑通了五个节点。AGY 通过通用 stdio MCP 在一次规划回传中派出两项工作。Claude Code 和 Codex 分别从同一 Git 基线修改一个文件，Qiao 合并两个提交并运行原有测试。AGY 随后领取汇报任务，给出的完整提交号与审查接口一致。批准后，在样例主分支重跑测试通过。[运行事件及进程采样](evidence/dual-native-run.json)

## 并行证据

AGY CLI 1.5.13 通过 ACP 测试客户端显式连接 Qiao MCP，使用 `claim_task`、`complete_task` 完成规划和汇报。上海时间 23:12:19.705，SQLite 在同一事务发布 Codex 任务 4、Claude 任务 5 并完成规划任务 1。后台执行器在 23:13:10.716 和 23:13:10.717 分别交出两个领取凭据。

在执行器 PID 44971 下，macOS 的 32 次进程采样同时观察到 Claude Code 2.1.326 的打印模式进程（PID 45047）与 Codex CLI 0.171.0-alpha.13 的 `exec` 进程（PID 45098）。首次与末次同时观测为 23:13:12.661 和 23:13:20.239，间隔 **7.578 秒**。采样按父进程、可执行文件、模式和存活状态过滤，排除了 Codex 的 MCP 发现命令。这证明两个工作进程同时存活，采样粒度为进程级。

Claude Code 用本机已有网关的 Sonnet 路由执行。该工作时段的三次 Claude 请求均返回 HTTP 200，网关记录的响应模型均为 `claude-sonnet-4-6`。路由参数仅传给临时 Claude 子进程。首轮尝试另一条 Claude 路由时，上游因余额不足返回 HTTP 402，集成与汇报节点均被阻塞。上面的通过结果来自另一份干净运行库。

## 同一份集成测试

`http_response_contract` 同时检查健康和不可用两种 HTTP 响应。对下列四个版本分别执行 `cargo test --locked --offline`。两个工作提交的唯一父提交都是基线；候选提交的两个父提交正是表中的两个工作提交。整个提交历史中，测试文件保持同一版本。

| 版本 | 改动文件 | 健康时的结果 | 不可用时的结果 | 测试 |
| --- | --- | --- | --- | --- |
| 基线 `08dafe0` | 初始值 | `0 / unknown` | `0 / unknown` | 失败 |
| 仅 Claude `0ce38fb` | `src/body.rs` | `0 / ready` | `0 / unavailable` | 失败 |
| 仅 Codex `8a73627` | `src/status.rs` | `200 / unknown` | `503 / unknown` | 失败 |
| 两者集成 `967f716` | 上述两个文件 | `200 / ready` | `503 / unavailable` | 通过 |

批准前源分支仍在基线。用集成任务 2 和审查返回的 `967f716ddf924eb07147f92d75e83c3f4cc390a0` 批准快进合入后，源分支指向该提交，工作区干净，事件游标为 16。[样例仓库的完整 Git 历史](evidence/dual-native.bundle)

## 离线复核

在 Qiao 仓库根目录执行以下命令，可以从留存的四个提交重跑测试，无需模型账号。

```sh
run_dir="$(mktemp -d)"
git clone docs/evidence/dual-native.bundle "$run_dir/project"
git -C "$run_dir/project" log --graph --oneline --all
cargo test --manifest-path "$run_dir/project/Cargo.toml" --locked --offline
```

## 重新运行真实 Agent

沿用上面刚克隆的样例，在基线创建新分支。以下命令用 `jq` 调整规划指令，随后启动后台执行器等待 AGY。两个原生 CLI 需要各自可用的模型入口。[动态模板](../crates/cli/tests/fixtures/mcp-dispatch.json)

```sh
PROJECT="$run_dir/project"
DB="$run_dir/run.sqlite"
git -C "$PROJECT" switch -c dual-check 08dafe0
jq '.nodes[0].instruction = "Dispatch both assignments in one plan, honoring the requested file ownership."' \
  crates/cli/tests/fixtures/mcp-dispatch.json > "$run_dir/flow.json"
target/release/qiao --db "$DB" pipeline --project "$PROJECT" --file "$run_dir/flow.json" \
  'Claude edits only src/body.rs: true gives ready, false gives unavailable. Codex edits only src/status.rs: true gives 200, false gives 503. Preserve the public signatures and existing tests.'
target/release/qiao --db "$DB" start --project "$PROJECT" --work-dir "$run_dir/work" -- cargo test --locked --offline
```

验收脚本让真实 AGY 每次处理一个可领取节点。对同一个新运行库先传规划编号，待后台集成测试结束后再传汇报编号。参数 `AGY_PROFILE` 指向用户主目录下现有的 AGY 测试配置目录，`AGY_CLI` 指向已安装的 AGY 可执行文件。脚本使用 Python 标准库，仅用于验收。[AGY 验收脚本](../scripts/agy_worker.py)

```sh
python3 scripts/agy_worker.py --agy "$AGY_CLI" --qiao target/release/qiao \
  --db "$DB" --project "$PROJECT" --gemini-dir "$AGY_PROFILE" --task "$TASK"
```
