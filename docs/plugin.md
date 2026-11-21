# 在 AGY 和其他 MCP 宿主中接入 Qiao

Qiao 提供一个本地 stdio MCP 服务。AGY 或其他宿主启动 `qiao` 子进程，通过它领取任务、交回结果。每个服务实例固定使用一个 SQLite 文件和一个收件人名称。派单和领单需要使用同一个数据库与收件人，并让工作会话打开目标项目。安装插件后，在已打开的会话中调用一次工作技能，处理一项任务。空队列立即返回，后续调用由用户或宿主发起。

## 安装到 Antigravity

1. 构建 `qiao` 可执行文件，例如在仓库根目录运行 `cargo build --release`。记录 `target/release/qiao` 的绝对路径和派单使用的数据库绝对路径。
2. 在支持插件的 AGY CLI 中，从仓库根目录验证并安装本地插件。

   ```sh
   agy plugin validate ./plugins/qiao-worker --strict
   agy plugin install ./plugins/qiao-worker
   ```

3. 打开 AGY 的 `/plugin` 或应用的 Customizations 面板，启用 **Qiao Worker**。按提示填写可执行文件、数据库和收件人，例如 `agy`。后续编排须使用完全相同的收件人名称。
4. 打开目标工作目录并输入「用 qiao-work 处理一项任务」。插件内的技能调用本地 MCP 工具。安装本身不会启动一个自动工作的模型会话。

可用一条小任务验证连接。在模型会话外派单，把下面的数据库路径替换成插件启用时所填的路径，再调用一次技能。随后用 `status` 检查任务状态和回答。

```sh
target/release/qiao --db /absolute/path/to/qiao.sqlite submit --agent agy "用一句话描述当前项目"
target/release/qiao --db /absolute/path/to/qiao.sqlite status
```

本地插件封装使用 Google 支持的 `plugin.json`、`mcp_config.json` 和 `skills/<name>/SKILL.md`。安装路径变量由宿主在启用插件时填写。[Google 插件文档](https://antigravity.google/docs/build-plugins)

## 在其他宿主复用

在宿主的 MCP 设置中添加本地 stdio 服务。使用下列可执行文件和独立参数数组，替换示例路径与收件人。支持 `mcpServers` 结构的宿主可直接采用这段配置。其他宿主的设置界面可填入相同的命令、参数。

```json
{
  "mcpServers": {
    "qiao-inbox": {
      "command": "/absolute/path/to/qiao",
      "args": ["--db", "/absolute/path/to/qiao.sqlite", "mcp", "--agent", "agy"]
    }
  }
}
```

支持 Agent Skills 的宿主可以加载 `plugins/qiao-worker/skills/qiao-work`。支持 MCP 工具的其他宿主可按下面的调用约定工作。安装信息只包含本地路径和收件人。每个有权读写数据库的本机进程处于同一信任范围，收件人名称用于路由。

| 工具 | 输入 | 结果 |
| --- | --- | --- |
| `claim_task` | `{}` | `task` 为空表示当前无任务。成功领取会返回任务指令、数字 `id` 和本次专用的 `token`。 |
| `complete_task` | `{"id":1,"token":"<领取时返回的值>","result":"工作报告"}` | 成功返回任务编号及最终状态。失败时添加 `"failed": true`，在 `result` 中说明原因。工具错误通过 `isError` 返回。 |

Qiao 使用官方 Rust MCP SDK 处理 stdio 通信和协议协商。宿主关闭标准输入即可结束服务。[MCP Rust SDK](https://github.com/modelcontextprotocol/rust-sdk)

## 已验证的接入范围

外部 MCP 会话的模型由宿主选择。使用仓库内的 AGY ACP 验收客户端时，可先仅协商会话，读取宿主公布的模型选项和当前项。这个查询不领取任务，也不发起模型回合。

```sh
python3 scripts/agy_worker.py --agy "$AGY_CLI" --project "$PROJECT" \
  --gemini-dir "$AGY_PROFILE" --list-models
```

在处理规划或汇报任务的调用中，可加 `--model "$AGY_MODEL_ID"`。客户端会对照本次会话的目录，收到 AGY 的选择回执后再发起模型回合。其他 MCP 宿主按各自的模型选择机制操作。

- Google 官方 AGY CLI 1.5.13 在临时目录对本仓库插件运行了 `plugin validate --strict --json`。它识别出一个 MCP 服务和一项技能，报告零错误、零警告。
- 在隔离测试项目中，真实 AGY CLI 会话通过 ACP 的 `session/new` 显式加载本地 stdio 服务。它自行发现两个工具，一次模型回合领取并完成一项任务。Qiao 查询到最终状态为 `completed`，结果精确为 `QIAO_OK`。
- Rust 进程测试覆盖使用 `initialize` 的 2025-11-25 客户端和使用 `server/discover` 的 2026-07-28 客户端。可运行 `cargo test -p qiao --test mcp_stdio` 复查。

本机另有 Antigravity 桌面应用 2.33.0。该应用中的安装、设置填写和技能触发仍待界面验证。仅把插件复制到实验项目后，ACP 会话没有枚举它的工具。上述模型测试使用了显式服务配置。
