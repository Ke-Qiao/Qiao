# 旧进程仍在运行时，Qiao 拒绝重复派单

2026 年 11 月 22 日，在 macOS 的独立运行库里，真实 AGY 通过 MCP 并行派给 Claude Code 和 Codex 各一项任务。后台退出后，同一条 `retry 5 --abandon-claim --expected-attempt 1` 命令先后被拒绝两次。第一次原生 Codex 仍在运行，第二次只剩它启动的一个子进程。最后一个子进程退出后，这条命令成功，Claude 已完成的提交直接进入集成。[脱敏现场记录](evidence/native-retry-guard.json)

## 现场发生了什么

Claude 任务 4 实现了健康与故障响应的文字，提交 `7be3a2e`。Codex 任务 5 在工作目录 `5-codex-1` 提交了半成品 `33abd3f`。独立编译当时的代码，健康状态返回 200，故障状态仍返回 0。为准确选择中断时刻，样例让真实 Codex 提交后执行前台命令 `/bin/sleep 240`。

| 现场 | 原运行中的观察结果 |
| --- | --- |
| 逐个终止后台 82638 和 Qiao 工作进程 82670 | Codex CLI 和它的子进程继续运行。第一次重试以状态码 1 退出，报出原生 CLI 的 PID `82790` 和内核进程代际 `4248975`。代际用于区分内核先后分配同一个 PID 的不同进程。 |
| 只终止原生 CLI 82790 | 其工具进程随之退出，只剩 `sleep`。系统把它的父进程改为 PID 1，它仍拥有自己的进程组和会话。第二次重试以状态码 1 退出，报出这个子进程的 PID `83455` 和代际 `4249638`。 |
| 核对两次拒绝前后 | 任务 5 第一次尝试始终是 `claimed`，结果为空。事件游标保持在 12，两个任务各只有一次尝试，现场只有原来的两个工作目录。Claude 的提交、Codex 的半成品提交和补丁哈希均一致。 |
| 终止最后的子进程 83455 | 确认原进程树中五个进程均已退出。原库执行 `resume` 后报告任务 5 仍待处理，游标保持在 12。此时再次明确回收第 1 次尝试才成功，游标 13 记录了任务 5 重新排队。 |
| 重新执行、集成和汇报 | 再次 `resume` 后，Codex 从固定基线开始，在新目录 `5-codex-2` 交付 `9bcc142`。集成候选的两个直接父提交是这次 Codex 提交和原 Claude 提交。原合约测试 `http_response_contract` 通过，AGY 通过 MCP 汇报了完整候选提交。 |

五个逻辑任务全部完成。Claude 领取一次，Codex 领取两次。原 Codex 尝试最终为 `abandoned`，半成品保留在原目录。候选等待人工审阅，样例源分支停在原基线。

本次通过各角色的 Magpie 模型清单，分别选择了 `botcf/claude-sonnet-4-6` 和 `codex/gpt-6.2-astra`。路由记录按角色、所选模型与尝试时间段匹配。AGY 使用 Antigravity 宿主默认模型，通过 ACP stdio 连接角色专属的 Qiao MCP 服务。现场记录保留了两次失败命令的原始诊断、内核代际、状态事件与 AGY 汇报。验收还从操作系统独立读取了原生 CLI 的代际，与运行库登记值一致，并核对了这次启动绑定的主机、开机实例和观察者信息。

## 离线复验 Git 和测试

从 Qiao 仓库根目录运行以下命令。新克隆可复验真实提交、父提交关系、半成品的返回值及最终合约测试。进程退出和两次拒绝的现场证据见上面的运行记录。[样例 Git 历史](evidence/native-retry-guard.bundle)

```sh
set -e
archive="docs/evidence/native-retry-guard.bundle"
scratch="$(mktemp -d)"
git bundle verify "$archive"
git clone --quiet --branch recovered-candidate "$archive" "$scratch/project"
git -C "$scratch/project" show -s --format='%H %P' HEAD
test "$(git -C "$scratch/project" rev-parse HEAD^1)" = "$(git -C "$scratch/project" rev-parse origin/preserved-claude)"
test "$(git -C "$scratch/project" rev-parse HEAD^2)" = 9bcc142c38507df937903fa37c3edc90f92d7db4
cargo test --manifest-path "$scratch/project/Cargo.toml" --locked --offline

git -C "$scratch/project" show origin/interrupted-wip:src/status.rs > "$scratch/status.rs"
cat > "$scratch/probe.rs" <<'RS'
mod status;
fn main() {
    let codes = (status::code(true), status::code(false));
    assert_eq!(codes, (200, 0));
    println!("{codes:?}");
}
RS
rustc "$scratch/probe.rs" -o "$scratch/probe"
"$scratch/probe"
```

| 可核对的对象 | 标识 |
| --- | --- |
| 验收用 Qiao 二进制 SHA-256 | `2cecf5b6f88d228d45cb8407212d2ee5128a9a2c5b9dfea7ae3af9cf81183bf8` |
| Git bundle SHA-256 | `58153acaf225fa2bfd6fec24c37c996c398c9efd455b6910964fc5c56531a881` |
| 现场 JSON SHA-256 | `2efea90bcb91a338b3ea4fffc74fac6dfaa0b966673811e0214134ab8a3d4c5c` |
| 基线 `run-base` | `08dafe0ebd09a2df901e0d2f8429b0b5b422318f` |
| 原 Claude 提交 `preserved-claude` | `7be3a2e4433da3f784260ac6fded7e2a7a6e16f0` |
| 原 Codex 半成品 `interrupted-wip` | `33abd3f2fd8248ec71f3809eb1b763257e4dedf3` |
| 最终候选 `recovered-candidate` | `1b7fabfbea9a3b0447605381d1adc3ab4064ccdd` |

半成品的完整补丁保存在 JSON 的 `checkpoint.codex_worktree.diff_against_base` 字段，SHA-256 为 `c233eeea53f9b01cc3c6cc13c28a8744e89d3f0d49b792b1e690441a1397d813`。将该补丁应用到另一个全新的基线克隆，所得 `src/status.rs` 与归档半成品提交里的文件逐字节相同。
