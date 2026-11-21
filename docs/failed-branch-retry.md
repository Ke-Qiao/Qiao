# 同一运行中重试失败的 Claude 任务

在 macOS 上用真实 AGY、Claude Code、Codex 和本机 Rust 测试验证了两个场景。样例项目要求 Codex 实现 HTTP 状态码，Claude 实现响应文字。原有的 `http_response_contract` 同时检查健康及不可用两种响应，两个工作提交都要进入候选版本才能通过测试。

## 恢复上轮余额不足的运行

打开上轮失败的原始 SQLite 文件，升级后沿用同一个项目、工作目录、任务编号和 Git 基线。重试前最后一个事件序号是 13，重试后第一个事件是 14。两次快照之间只给 Claude 建立了第二次编码尝试。[运行记录](evidence/failed-branch-retry.json)

| 节点 | 重试前 | 重试后 |
| --- | --- | --- |
| AGY 规划，任务 1 | 已通过 MCP 发出两项工作 | 沿用原计划 |
| Codex，任务 4 | 第一次完成，提交 `8fc5141` | 仍是同一提交，领取次数仍为 1 |
| Claude，任务 5 | 第一次失败，上游返回 HTTP 402 | 第二次选用 `botcf/claude-sonnet-4-6`，提交 `b5432b6` |
| 集成，任务 2 | 等待失败分支恢复 | 合并上述两个提交，原有测试通过，得到 `55d442f` |
| AGY 汇报，任务 3 | 等待集成 | 通过 MCP 交回文件改动、测试结果和完整候选提交号，与 Git 一致 |

重试期间只观测到新的 Claude 编码进程。Claude 的三次网关响应都是 HTTP 200，响应模型均为 `claude-sonnet-4-6`。旧库的首次尝试没有选模字段，升级后保留为未知。最后仅在样例仓库批准了集成提交，并在该提交上再次运行了测试。

## 在新运行里等用户选模型

用同一基线另建运行，提交的模板只指定角色及依赖。先设置手动选模并启动后台，再让真实 AGY 通过 MCP 派单。两个编码任务都在队列里等待选择。先给 Codex 选“使用 Agent 默认模型”，等它领取工作，再从 Claude 自己的 Magpie 目录选择 Fable。两个 Agent 按各自的选择启动。

Fable 收到 HTTP 402。Codex 完成第一次尝试并产出 `27f6074`。在同一运行库只重试 Claude，这次选择 Sonnet。网关记录三次 HTTP 200，Claude 产出 `fcd3292`。两个提交成为集成候选 `0c4be4c` 的父提交，原有测试通过。真实 AGY 汇报了两个改动文件、测试通过和完整提交号，五个任务全部完成。记录中的 `fresh_manual_run` 包含每次所选的路由、默认项和领取时间。[运行记录](evidence/failed-branch-retry.json)

另用一个独立的只读任务验证了 Codex 的具名选择。从它自己的 Magpie 目录选定 `codex/gpt-6.2-astra` 后，原生 Codex 第一次执行即交回指定文字，退出码为 0。网关记录的一次请求返回 HTTP 200，响应模型为 `gpt-6.2-astra`。[Codex 具名选模回执见 `codex_named_model_probe`](evidence/failed-branch-retry.json)

## 离线复验第一份候选提交

在新的本地克隆上分别检查了四个版本。基线 `08dafe0`、仅有 Codex 改动的 `8fc5141` 和仅有 Claude 改动的 `b5432b6` 都未通过 `http_response_contract`。合并两者的 `55d442f` 通过。测试文件与 Cargo 清单在四个版本中一致。可在 Qiao 仓库根目录复验。[样例 Git bundle](evidence/failed-branch-retry.bundle)

```sh
run_dir="$(mktemp -d)"
git clone docs/evidence/failed-branch-retry.bundle "$run_dir/project"
git -C "$run_dir/project" log -1 --format='%H %P'
cargo test --manifest-path "$run_dir/project/Cargo.toml" --locked --offline
```

在自己的运行中，先用 `qiao --db "$DB" attempts "$TASK"` 查失败尝试的编号，用 `qiao models claude` 查看 Claude 当前的可选模型。执行 `qiao --db "$DB" retry "$TASK" --expected-attempt "$ATTEMPT" --model "$MODEL"` 后，如果后台已经结束，用原数据库、工作目录和测试命令再次启动执行器。前端可通过相同的 JSON 接口列出等待选择的任务和每次尝试的结果。[后端接口](backend-api.md) · [AGY 会话设置](plugin.md)
