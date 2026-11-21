# 同一运行中的两次定向返工

2026 年 11 月 21 日至 22 日，真实 AGY 通过 MCP 给 Codex 和 Claude 派单。样例项目要求 Codex 实现 HTTP 状态码，Claude 实现响应文字。首次集成通过后，各退回一个开发任务。每次都从项目目录外执行 `qiao --db "$DB" resume`，只提供同一个运行数据库。三轮均通过原有的 `http_response_contract`，AGY 三次交回的完整提交号都与 Git 一致。[运行记录](evidence/resumed-revisions.json)

| 轮次 | Codex 的提交 | Claude 的提交 | 已测试的集成提交 |
| --- | --- | --- | --- |
| 首次派单 | `d528b49`，按健康状态返回 200 或 503 | `b85c96e`，返回对应响应文字 | `72116c9` |
| 只退回 Claude | 沿用 `d528b49` | `dd387d5`，提取并使用 `READY_BODY` | `489236b` |
| 只退回 Codex | `5ee3abe`，提取并使用 `HTTP_UNAVAILABLE` | 沿用 `dd387d5` | `581f652` |

Claude 返工时继承了它首次选择的 Sonnet 路由。Codex 首次使用原生默认模型，返工时在同一条 `revise` 命令里提交反馈，并从它自己的 Magpie 目录选定 `codex/gpt-6.2-astra`。领取前的尝试记录已包含新选择。该任务执行期间，对应路由的四次网关回执都是 HTTP 200，响应模型均为 `gpt-6.2-astra`。

三次集成使用同一个测试程序和参数数组。测试程序先确认 `joint revision v1` 是一个完整的参数，再运行 `cargo test --locked --offline`。三份日志都包含该参数和通过的测试名。两个过期候选均无法再批准。结束时五个任务全部完成，样例源分支仍在基线 `08dafe0`，等待用户批准最终候选。

## 离线复验

在 Qiao 仓库根目录执行以下命令，可以独立检查每一轮的两个父提交及测试结果。[三份候选的 Git 历史](evidence/resumed-revisions.bundle)

```sh
work="$(mktemp -d)"
git clone --branch review-before docs/evidence/resumed-revisions.bundle "$work/project"
for ref in review-before review-after review-final; do
  git -C "$work/project" switch --detach "origin/$ref" || exit 1
  git -C "$work/project" log -1 --format='%h %p'
  cargo test --manifest-path "$work/project/Cargo.toml" --locked --offline || exit 1
done
```
