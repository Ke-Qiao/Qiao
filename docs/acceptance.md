# 真实 Agent 验收记录

## 统一执行器中的 AGY CLI

2026-12-01，Qiao 在 macOS 临时 Git 仓库中启动官方 Antigravity CLI 1.5.21。AGY 先返回一项编码分工，再在独立工作树创建 `greeting.txt`。Qiao 在另一棵工作树运行 `grep -Fx hello-qiao greeting.txt`，退出码为 0。AGY 随后汇报了通过检查的候选提交 `c0d128945a47217778265827debf89c02aeae78a`。最终核对文件内容恰为 `hello-qiao` 加一个换行。四个节点均完成，源仓库仍在原始提交。[默认派工模板](../examples/dispatch.json) · [离线回归](../crates/cli/tests/service.rs)

## AGY 原聊天的后端编码与复测回查

2026-11-26，运行 `agy-backend-20261126` 中，AGY 在原聊天领取一次 `backend` 第 1 次尝试，只修改了 `backend.py`。服务未就绪时，`GET /ready` 改为返回 503。交付曾因宿主中断而重试；Qiao 最终接收提交 `7d90e18c3879cc19b15c02d7d58405491fafbf89`，在独立工作目录复跑原有三个测试，全部通过。[运行模板](../examples/agy-code.json)

后续的回查验收用本地 MCP 客户端重放了这份真实差异。客户端用原凭据确认交付已入库，再等到独立集成返回已测试的提交号。另一个回归用例让测试命令失败，确认编码任务保留交付提交、集成节点报告失败。AGY 桌面已识别并启用第三项工具 `code_status`。真实聊天中对新工具的调用仍待验证。[MCP 回归](../crates/cli/tests/mcp_stdio.rs) · [原聊天用法](plugin.md#在原聊天中完成编码任务)

## 原生 CLI 活动与用量验收

2026-11-22，在 macOS 上让 Qiao 并行启动已安装的 Claude Code 2.1.330 和 Codex CLI 0.171.0-alpha.13，各自向本机回环地址的测试服务请求两次。Claude 用 Read 读取临时文件，Codex 用 view_image 打开临时 PNG，第二次请求中分别收到了对应的工具结果。服务返回预设回答与 token 计数，此次验收覆盖真实 CLI 的输出格式和 Qiao 的记录、查询链路。没有使用在线推理额度。

| 原生客户端 | Qiao 实际收到的活动 | 输入 / 输出 token | 缓存读取 / 写入 |
| --- | --- | --- | --- |
| Claude Code | 回合开始、工具开始、工具结束、消息、回合结束 | 24 / 10 | 4 / 2 |
| Codex CLI | 回合开始、消息、回合结束。该版本此次没有为 view_image 输出工具活动帧 | 23 / 8 | 3 / 未上报 |

从同一运行库分别通过 CLI 和 JSON 接口读回，两者一致。自动化回归另用可控进程验证活动在任务运行中可见、失败尝试的 token 单独保留、集成日志在重试前后可独立分页读取。[运行诊断接口](backend-api.md#排查一次运行)

## 规划、并行开发与恢复

Linux 内核把旧 Codex 的 PID 分给了一个无关进程。旧子进程还活着时，后端点名该子进程并拒绝重派。它退出后，无关进程继续发心跳，原运行只重试了 Codex。Claude 的提交进入最终候选，测试通过，AGY 已汇报。[真实 PID 复用与心跳记录](linux-pid-reuse.md)

后台和工作进程都已退出时，对同一单发起了三次重试。前两次分别遇到存活的原生 Codex 和脱离原会话的子进程，后端两次拒绝。全部退出后第三次成功，Claude 保留原提交，集成测试通过，AGY 已汇报。[存活子进程阻止重派的验收](native-retry-guard.md)

在 Claude 已提交、Codex 留下部分实现后，终止了后台和在途工作的整个进程树。从原库恢复时，先核对旧提交与进程退出情况，再只重试 Codex。Claude 的原提交参与最终集成，测试通过，AGY 已汇报。[后台和在途工作同时中断的验收](lost-worker-recovery.md)

在 Claude 已提交、Codex 仍在执行时，对 Qiao 后台发送了 `SIGKILL`。分别验证了立即恢复、在途任务先自行交付再恢复两种时机。两轮均在各自原库完成集成测试，AGY 通过 MCP 汇报了对应的 Git 提交。[后台意外退出恢复验收](driver-crash-recovery.md)

同一运行先后退回了 Claude 和 Codex。两次都从项目外仅凭原数据库恢复，未被退回的一侧保留原提交。三次集成均通过，AGY 汇报了三个正确的候选提交号。[定向返工与恢复验收](resumed-revisions.md)

在原失败运行库中，Codex 保留了第一次的提交，Claude 换模型重试后通过了集成测试，AGY 交回了完整候选提交号。另一次从手动选模开始的真实运行记录了两次 Claude 尝试各自的路由。[单边失败重试验收](failed-branch-retry.md)

完整的双编码节点验收已通过，包含真实进程重叠时间、单边失败对照、合并后通过的测试和可离线复验的 Git 历史。[AGY 同时派单给 Claude Code 和 Codex](dual-agent-acceptance.md)

2026-11-21，在 macOS 临时 Git 仓库中，Qiao 完成了四个节点，并将实际通过测试的提交快进合入临时仓库的 `main`。起始文件 `STATUS.txt` 的内容是 `PENDING`，最终内容恰好是两个字节 `4f 4b`，即 `OK`，末尾没有换行。

| 节点 | 实际执行者 | 观察到的结果 |
| --- | --- | --- |
| 1 规划 | Google AGY CLI 1.5.13，通过通用 MCP 领取、交回任务 | 规划明确给出 `0x4F 0x4B` 和无换行的验收条件。 |
| 2 修改 | Codex CLI 0.171.0-alpha.13，通过 Qiao 原生适配器 | 在独立 worktree 修改了 `STATUS.txt`。Git 差异仅包含这个文件。 |
| 3 集成测试 | Qiao 本地集成节点 | 从共同基线组合候选改动并运行 Python 字节断言。测试日志打印 `4f4b`，进程退出码为 0。 |
| 4 汇报 | Google AGY CLI 1.5.13，通过通用 MCP | 报告了一处文件改动、测试通过，并给出与集成结果一致的完整候选提交号。 |

四项任务在 SQLite 中均为 `completed`。批准前，源仓库的 `main` 仍在基线提交 `6328d4ca0b4c5610c98119597af97661ee4afdc6`。核对 diff、测试日志和汇报后，用集成任务 3 及完整候选提交号执行了 `qiao approve`。批准后，`main` 与候选提交均为 `39c05770fdfbff310c20bc5fc51e369e692476ce`，源工作区干净，再次读取文件仍为 `4f4b`。

本机签名的 Qiao.app 已通过 macOS 的严格签名校验。在桌面窗口用“打开数据库”选择本次运行的 SQLite 文件，界面显示“4 / 4 已完成”，依次列出 AGY 规划、Codex 编码、本地集成和 AGY 汇报。

## 复现方法

1. 在一次性目录初始化 Git 仓库，向 `STATUS.txt` 写入 `PENDING`，创建基线提交。为本次运行选择单独的 SQLite 路径和在仓库外的 worktree 目录。
2. 准备下列四节点管线，保存为 `flow.json`。第二个节点只依赖规划，第三个只依赖代码，最后一个只依赖集成结果。

   ```json
   {
     "nodes": [
       {"id":"plan","agent":"agy","instruction":"给出一条明确文件改动与字节验收条件的计划。"},
       {"id":"code","agent":"codex","needs":["plan"],"instruction":"按计划修改 STATUS.txt，结果恰好是两个 ASCII 字节 OK，无换行。只修改这一个文件。"},
       {"id":"check","agent":"integrator","needs":["code"],"instruction":"集成代码改动，并运行操作者指定的精确字节检查。"},
       {"id":"report","agent":"agy","needs":["check"],"instruction":"根据收到的真实集成结果，简短汇报文件差异、测试结果和候选提交号。"}
     ]
   }
   ```

3. 在终端设置 `db`、`repo`、`trees` 为上述数据库、仓库和 worktree 父目录的绝对路径，用已构建的 Qiao 提交管线。

   ```sh
   qiao --db "$db" pipeline --file flow.json --project "$repo" '把 STATUS.txt 从 PENDING 改为无换行的 OK。'
   ```

4. 在 AGY 的本地 stdio MCP 设置中使用 `qiao --db "$db" mcp --agent agy` 对应的可执行文件和参数，将 `$db` 展开为绝对路径。本次通过 AGY ACP 的 `session/new` 显式传入服务配置。请 AGY 处理一项任务，让它领取、阅读指令并提交自己的计划。随后运行下面的原生命令。它在处理完编码与集成节点后会报告正在等待外部 Agent。

   ```sh
   qiao --db "$db" drive --project "$repo" --work-dir "$trees" -- /usr/bin/python3 -c 'from pathlib import Path; data=Path("STATUS.txt").read_bytes(); print(data.hex()); assert data == b"OK"'
   ```

5. 再请 AGY 处理一项任务，将它的汇报写回收件箱。运行 `qiao --db "$db" status`，核对四个状态、候选提交、实际 diff 和集成日志。用同一次 `qiao --db "$db" review 3` 回复中的 `commit` 和 `review_revision` 分别作为 `candidate` 和 `revision`，执行批准，检查 `HEAD` 及最终字节。

   ```sh
   qiao --db "$db" approve --project "$repo" --task 3 --expect "$candidate" --review-revision "$revision"
   git -C "$repo" rev-parse HEAD
   git -C "$repo" status --porcelain
   od -An -tx1 "$repo/STATUS.txt"
   ```

这次真实验收采用单个编码节点。当时 Claude Code 缺少直连登录。后续验收通过本机已有的 Claude 模型路由完成双编码节点联调。AGY 桌面插件的验证范围见[接入记录](plugin.md)。

## 后台执行与审查接口

2026-11-21，在另一份临时 Rust 仓库中通过本地 API 提交了两个节点。真实 Codex 修复状态码，本地集成节点运行 `cargo test --locked --offline`。启动命令退出后，后台执行器继续运行，两个节点均达到 `completed`。

| 检查 | 实际结果 |
| --- | --- |
| 修改前 | 基线为 `a8066bb916f5d8e5e55dcf6124e2465e4a830fbc`。函数返回 503，要求返回 200 的现有测试失败。 |
| 审查 | 通过新建的 API 连接读取集成任务 2 的第一次尝试。补丁只改了 `src/lib.rs` 中的状态码，原测试 `responds_ok` 通过。此时源仓库仍是 503。 |
| 批准 | 使用同一审查回复中的完整提交号批准两次。源分支快进至 `9367abd0494da17fb0b3abedf8fe223161ed7455`，工作区干净，在源仓库重跑测试通过。 |
| 重连 | 新连接读取到任务 2 的批准记录，并按顺序读出 7 条事件，包含一条批准事件。 |

## 按需派单的真实链路

2026-11-21，使用仓库内的动态模板验证一次纯后端修复。临时 Rust 项目的 `ready()` 初始返回 `false`，已有测试 `reports_ready` 失败。提交时只有 AGY 规划、集成测试、AGY 汇报三个节点，后台执行器在等待规划时已经启动。[本次使用的模板](../crates/cli/tests/fixtures/mcp-dispatch.json)

| 步骤 | 观察结果 |
| --- | --- |
| AGY 派单 | 真实 AGY CLI 通过显式配置的通用 MCP 领取规划任务，回传一段共享摘要和一项 Codex 指令。快照中出现任务 4，集成任务 2 新增对任务 4 的依赖，Claude 任务数为 0。 |
| 开发与集成 | 原生 Codex 在独立工作目录修改了 `src/lib.rs` 中的一行。集成节点执行 `cargo test --locked --offline`，原有 `reports_ready` 测试通过。 |
| 验收汇报 | 第二次 AGY 调用通过同一 MCP 契约领取汇报任务。汇报中的候选提交号与审查接口一致，四个任务均为 `completed`。 |
| 批准 | 批准前源仓库仍在 `1ca4636bfe2bbf6baaaafc99107aa70e9993d8ea`。用任务 2 和审查返回的提交号批准后，源分支位于 `1c277e72ae8e61340df1091f822a3caa7841e810`。工作区干净，在源仓库独立重跑测试通过，事件游标为 13。 |

数据库升级和异常情况另用自动化测试复现，覆盖重复回传、并发领取、越权角色、超限的任务内容以及升级前已建立的 MCP 写连接。工具清单的进程联调使用本地 MCP 测试客户端，宿主关闭后会话消失，已领取任务仍保留。

另从 Git 提交 `5acf0a9` 构建了旧版可执行文件。在两个旧 MCP 连接保持打开时，用新版将临时数据库从 v2 升到 v3。旧会话仍能完成独立的固定任务，尝试交付动态计划时收到版本错误，任务图和事件游标均未改变。新版使用原凭据连续交付两次，恰好生成两项工作。旧执行者领取动态任务时收到错误；新版执行者各自收到自己的指令和共享摘要。最终五项任务全部完成，图有五条边，游标为 15。这项验收使用真实的新旧二进制和本地测试客户端。

发布构建、61 项后端测试和 Clippy 均通过。现有桌面查看器按新数据库版本重新编译，Rust 读取测试和本机应用签名校验通过。
