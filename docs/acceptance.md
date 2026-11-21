# 真实 Agent 验收记录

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

5. 再请 AGY 处理一项任务，将它的汇报写回收件箱。运行 `qiao --db "$db" status`，核对四个状态、候选提交、实际 diff 和集成日志。用本次查询得到的完整提交号作为 `candidate`，执行批准，检查 `HEAD` 及最终字节。

   ```sh
   qiao --db "$db" approve --project "$repo" --task 3 --expect "$candidate"
   git -C "$repo" rev-parse HEAD
   git -C "$repo" status --porcelain
   od -An -tx1 "$repo/STATUS.txt"
   ```

这次真实验收采用单个编码节点。Claude Code 缺少登录，完整模板中的双编码节点并行协作仍待三款工具全部可用时实测。AGY 桌面插件的验证范围见[接入记录](plugin.md)。

## 后台执行与审查接口

2026-11-21，在另一份临时 Rust 仓库中通过本地 API 提交了两个节点。真实 Codex 修复状态码，本地集成节点运行 `cargo test --locked --offline`。启动命令退出后，后台执行器继续运行，两个节点均达到 `completed`。

| 检查 | 实际结果 |
| --- | --- |
| 修改前 | 基线为 `a8066bb916f5d8e5e55dcf6124e2465e4a830fbc`。函数返回 503，要求返回 200 的现有测试失败。 |
| 审查 | 通过新建的 API 连接读取集成任务 2 的第一次尝试。补丁只改了 `src/lib.rs` 中的状态码，原测试 `responds_ok` 通过。此时源仓库仍是 503。 |
| 批准 | 使用同一审查回复中的完整提交号批准两次。源分支快进至 `9367abd0494da17fb0b3abedf8fe223161ed7455`，工作区干净，在源仓库重跑测试通过。 |
| 重连 | 新连接读取到任务 2 的批准记录，并按顺序读出 7 条事件，包含一条批准事件。 |
