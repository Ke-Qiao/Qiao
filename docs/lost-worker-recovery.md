# 后台和正在编码的工作进程一起退出后，恢复原运行

2026 年 11 月 22 日，AGY 通过 MCP 给 Claude Code 和 Codex 并行派单。Claude 负责响应文字，Codex 负责 HTTP 状态码。验收项目让 Codex 在实现健康分支后提交一次，再进入 90 秒的检查点。这个等待用于准确选择中断时机，文件和提交均由真实 Codex 创建。[进程、事件与 AGY 汇报记录](evidence/lost-worker-recovery.json)

| 阶段 | 在原运行里观察到的结果 |
| --- | --- |
| 中断前 | Claude 任务 4 已交付 `fd13cf7`。Codex 任务 5 的第 1 次尝试仍为 `claimed`，在 `5-codex-1` 中已有提交 `8961ed3`。 |
| 中断 | 对照 `attempts`、实际目录、父子进程关系和启动时间，锁定后台 10139、工作进程 10171、Codex CLI 10301 及其两个子进程。先暂停这些进程固定现场，再逐个发送 `SIGKILL`，确认五个原进程均已退出。 |
| 首次恢复 | 对原库执行 `resume`。后台报告任务 5 失去执行者，该任务仍为 `claimed`，结果为空。事件游标保持在 13，两边均未被重新派单。 |
| 核对旧目录 | Git HEAD 是 `8961ed3`，比基线多一个提交，仅改动 `src/status.rs`。暂存区和工作目录均干净。单独编译该实现，健康输入返回 200，异常输入仍返回 0，应为 503。 |
| 定向重试 | 对已核对的第 1 次尝试执行一次 `retry 5 --expected-attempt 1 --abandon-claim`，再 `resume`。Codex 在新目录 `5-codex-2` 从原基线重做并交付 `20ad66b`。第 1 次尝试进入 `abandoned`，旧目录和半成品提交均保留。Claude 全程只领取一次。 |
| 集成与汇报 | 候选 `5c03702` 的两个直接父提交为 `fd13cf7` 和 `20ad66b`，原测试 `http_response_contract` 通过。AGY 通过 MCP 汇报测试结果和完整候选提交号。 |

## 在自己的运行里核对

后台报告某项任务已经失去执行者时，先运行 `qiao --db "$DB" attempts "$TASK"`。从对应尝试的 `native_process` 读取 `cwd`、`worker_pid` 和 `native_pid`。下面的 `TREE` 是这条记录里的绝对路径，`BASE` 是运行绑定的 Git 基线。

```sh
git --no-optional-locks -C "$TREE" status --short --untracked-files=all
git -C "$TREE" log --oneline "$BASE"..HEAD
git -C "$TREE" diff --cached --stat
git -C "$TREE" diff --stat
ps -p "$WORKER_PID,$NATIVE_PID" -o pid=,ppid=,pgid=,lstart=,comm=
```

PID 是启动时的记录。还需核对系统里的进程身份、已知子进程和工作目录。Qiao 工作进程退出时，原生 CLI 或它启动的工具仍可能存活。确认现场并决定重做后，对原库执行以下两条命令。`ATTEMPT` 取刚检查过的编号，旧命令指向过期尝试时会被拒绝。

```sh
qiao --db "$DB" retry "$TASK" --expected-attempt "$ATTEMPT" --abandon-claim
qiao --db "$DB" resume
```

## 离线复验

归档保留中断时已经存在的 Git 提交和测试通过的候选。在全新克隆中，半成品的状态码为 200 和 0，原合约测试失败。切到集成候选后，状态码为 200 和 503，同一合约测试通过。以下命令可查看中断时的改动和最终的两个父提交，并重跑原测试。[样例 Git 历史](evidence/lost-worker-recovery.bundle)

```sh
work="$(mktemp -d)"
git clone --branch recovered-candidate docs/evidence/lost-worker-recovery.bundle "$work/project"
git -C "$work/project" diff origin/run-base origin/interrupted-wip -- src/status.rs
git -C "$work/project" show -s --format='%H %P' HEAD
cargo test --manifest-path "$work/project/Cargo.toml" --locked --offline
```
