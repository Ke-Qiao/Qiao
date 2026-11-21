# 后台意外退出后，从原运行继续

2026 年 11 月 22 日，真实 AGY 通过 MCP 派出两项工作。Claude Code 修改响应文字，Codex 修改 HTTP 状态码。在两个独立样例中，均等到 Claude 的提交已经写入 Git 和运行库、Codex 的原生 CLI 仍在执行，才向该次 Qiao 后台进程发送 `SIGKILL`。每次都使用原数据库执行 `qiao --db "$DB" resume`。[实测事件、提交与 AGY 汇报](evidence/driver-crash-recovery.json)

| 调用恢复的时机 | 后台 PID 变化 | 保留的 Claude 提交 | 原 Codex 任务的提交 | 集成通过、AGY 汇报的提交 |
| --- | --- | --- | --- | --- |
| Codex 原生进程 19181 仍在执行 | 18896 → 25114 | `c1da284` | `2636043` | `fdafdee` |
| Codex 原生进程 61077 已经完成交付 | 60925 → 82003 | `50a380f` | `8908e13` | `fa3eb0a` |

第一轮，新后台接手时，Codex 工作进程和原生 CLI 都还活着。第二轮让后台保持离线，35 秒后 Codex 用第一次领取的任务交回提交。此时数据库已经记录两边完成，集成节点仍为 `queued`，磁盘上只有两个编码工作目录。随后恢复后台，才创建集成工作目录。

两轮中，重复调用 `resume` 均返回同一个新后台 PID。每个编码任务的事件只有一次领取和一次完成，尝试编号始终为 1。每个集成提交的两个直接父提交正好对应 Claude 和 Codex 的交付。两轮都运行了原有的 `http_response_contract`，AGY 均通过同一运行的 MCP 汇报测试通过、两个改动文件和完整候选提交号。

## 在自己的运行中恢复

当 `driver` 显示 `interrupted`，沿用原来的数据库、工作目录和本机工具配置。执行以下命令后，集成完成时让 AGY 调用一次 `qiao-work` 领取汇报。

```sh
qiao --db "$DB" resume
qiao --db "$DB" snapshot
qiao --db "$DB" events --after 0 --limit 100
```

这两轮只终止调度进程。若整机重启或任务工作进程也消失，已领取任务可能还留有未登记的文件或提交。后台会保留记录，待操作者核对工作目录和进程后显式回收。[后台和在途工作进程均退出的实测](lost-worker-recovery.md)

## 离线复验两个候选

在 Qiao 仓库根目录运行以下命令，可直接看到每个集成提交的两个父提交并重跑测试。[两个候选的 Git 历史](evidence/driver-crash-recovery.bundle)

```sh
work="$(mktemp -d)"
git clone --branch resume-while-running docs/evidence/driver-crash-recovery.bundle "$work/project"
for ref in resume-while-running resume-after-delivery; do
  git -C "$work/project" switch --detach "origin/$ref" || exit 1
  git -C "$work/project" show -s --format='%h %p'
  cargo test --manifest-path "$work/project/Cargo.toml" --locked --offline || exit 1
done
```
