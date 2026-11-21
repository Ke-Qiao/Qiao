# 旧 Codex 的 PID 被复用后，在原运行里重试

Linux 内核先后把 PID `706` 分给了原生 Codex 和一个独立的心跳进程。重试时，Qiao 点名了仍存活的旧子进程 `811`。这个子进程退出后，同号的心跳进程继续运行，Qiao 当场放行，只重新派发 Codex 任务 5。[脱敏现场记录](evidence/linux-pid-reuse.json)

| 观察点 | 内核和原运行中的结果 |
| --- | --- |
| AGY 通过 MCP 并行派单 | Claude 任务 4 交付了 `7046d180`。Codex 任务 5 的第一次尝试在 `5-codex-1` 留下未提交的 `src/status.rs` 修改。 |
| 中断后台和工作进程 | 原生 Codex 的 PID 是 `706`，启动时钟是 `54034841`。第一次回收请求被拒绝，后端同时记住了其官方子进程 `codex-code-mode-host` 的身份 `811 / 54035315`。 |
| 内核重新分配 PID 706 | Codex 已退出。新进程的启动时钟是 `54036748`，继承了在派单前就存在的会话 `623`。旧子进程 `811` 仍在独立会话中，父进程已变为 PID 1。相同的重试请求再次被拒绝，诊断指向 `811 / 54035315`。事件游标保持在 `12`，原领取、Claude 提交和旧工作目录均保留。 |
| 旧子进程退出，新 706 继续运行 | 事件 13 记录了任务 5 唯一一次重新排队。新进程的心跳从拒绝前的 `2` 增至重排并恢复时的 `10`，PID 和启动时钟一致。Codex 在新目录 `5-codex-2` 交付了 `003bef11`。 |
| 集成与汇报 | 候选 `657ffdd5` 的两个直接父提交是原 Claude 提交 `7046d180` 和新 Codex 提交 `003bef11`。合并后的 `cargo test --locked --offline` 通过了原有的 `http_response_contract`。AGY 通过 MCP 向原库交回了测试结果和完整候选提交号。五个任务均完成，仅 Codex 有第二次尝试。 |

独立观察程序收到了新 PID 706 连续的 1,099 次心跳。整个观察期间，它的启动时钟一致，五种受监测信号的计数均为零。AGY 汇报后才通知它结束，父进程收到正常退出码 `0`。

## 如何固定故障现场

验收在同一个私有 Linux PID 命名空间内进行。控制程序使用内核的定向 PID 分配接口，在确认旧 Codex 已退出后才创建心跳进程。Qiao 和编码 Agent 均以普通用户运行，PID 分配权限仅由单独的测试辅助进程持有。

普通配置下，Codex 的工具沙箱会在清理时收回模型启动的 `sleep`。为得到一个可重复观察的幸存子进程，正式验收在官方 companion 启动时让它新建会话，再以同一个 PID 执行原版二进制。现场核对了实际可执行文件，并暂停 companion 固定观察窗口。内核此时显示状态 `T`，它仍可以继续执行。第二次拒绝后才终止它。整个过程使用原生 Codex 的工作区沙箱。

## 启动时钟也可能相同

另一次独立的内核实验里，两个不同的进程先后占用 PID `6`，启动时钟也恰好都是 `53985429`。前一个进程属于会话 `6`，后一个属于更早建立的会话 `1`。Rust 回归覆盖了同一滴答和不同滴答两种情况。后端先利用早已存在的会话排除无关进程。遇到身份和来源仍然不明的孤儿进程时，后端继续拒绝重派。[独立实验的 PID、启动时钟和退出状态](evidence/pid-reuse-same-tick.json)

## 离线复验提交和测试

从 Qiao 仓库根目录运行下面的命令，可复验两个直接父提交和原合约测试。原始未提交修改的补丁、基线和文件哈希保存在现场记录的 `wip` 字段中。[样例 Git 历史](evidence/linux-pid-reuse.bundle)

```sh
set -e
archive="docs/evidence/linux-pid-reuse.bundle"
scratch="$(mktemp -d)"
git bundle verify "$archive"
git clone -q --branch recovered-candidate "$archive" "$scratch/project"
git -C "$scratch/project" show -s --format='%H %P' HEAD
test "$(git -C "$scratch/project" rev-parse HEAD^1)" = "$(git -C "$scratch/project" rev-parse origin/preserved-claude)"
test "$(git -C "$scratch/project" rev-parse HEAD^2)" = 003bef113e78dab5398ec63eb2c87bbc35574043
cargo test --manifest-path "$scratch/project/Cargo.toml" --locked --offline
```
