# 上游实现记录

Qiao 在本机直接启动 Codex 或 Claude Code。AGY 等外部工具通过 Qiao 的通用插件和 MCP 领取任务、交付结果。安装和启动 Qiao 均不需要 hcom 或 Magpie。

| 项目与固定版本 | 借用的实现 | Qiao 中的落点 |
| --- | --- | --- |
| [hcom 的进程管理](https://github.com/aannoo/hcom/blob/de33e31a0cdbba4c5863f7cc050d8b79aa50bcdf/src/sys/process.rs#L299-L337) | 适配 Unix 分支的 `kill_child_group`。先尝试终止整个任务进程组，失败时用已有子进程句柄停止主进程 | `crates/agents/src/process.rs` 将每个 CLI 放入独立进程组，同时处理输入、输出与超时，最后回收进程 |
| [Magpie 的可执行文件探测](https://github.com/yetone/magpie/blob/0d3572961d7784be2b982c802b2806f65f636d63/internal/agent/agent.go#L492-L513) | 将 Go 函数 `binAt` 的查找顺序移植为 Rust，先查 PATH，再补查桌面进程通常缺少的本机安装路径 | `crates/agents/src/discovery.rs` 优先接受用户指定的绝对路径，然后查 PATH、个人 bin 目录及 macOS Claude Desktop 管理的 CLI |

**运行约定。** 可通过 `QIAO_CODEX_BIN` 或 `QIAO_CLAUDE_BIN` 指定可执行文件的绝对路径。发现操作只检查本地可执行文件。执行时每次启动一个独立 CLI，通过标准输入提交任务。模型由原生 CLI 选择，Qiao 不设置模型名，也不读写密钥。Codex 保留其模型配置及规则，并为本次执行关闭外部 MCP 和插件。Claude 的 restricted 模式会忽略用户和项目设置文件，采用生效的托管配置、启动环境及 CLI 登录状态。若某个 Claude 模型路由只配置在被忽略的设置文件里，需要在启动环境中明确指定该路由。

对于 Codex，成功需要收到最终 Agent 消息及 `turn.completed`，且进程正常退出。对于 Claude，成功需要有效的 `result` JSON，其中 `subtype` 为 `success`、`is_error` 为 `false`，并包含非空文本。两个适配器都只把这段结果文本送往下一节点。代码任务的改变由工作区 diff 另行确认。[Codex 非交互接口](https://developers.openai.com/codex/noninteractive/) · [Claude CLI 参数](https://code.claude.com/docs/en/cli-reference)

## 上游许可

以下版权及许可声明适用于上述适配和移植的代码。上游版本均使用 MIT License。[hcom 许可证](https://github.com/aannoo/hcom/blob/de33e31a0cdbba4c5863f7cc050d8b79aa50bcdf/LICENSE) · [Magpie 许可证](https://github.com/yetone/magpie/blob/0d3572961d7784be2b982c802b2806f65f636d63/LICENSE)

```text
MIT License

Copyright (c) 2025 aannoo
Copyright (c) 2026 yetone

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
