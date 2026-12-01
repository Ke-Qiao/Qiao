# 在 AGY 和其他 MCP 宿主中接入 Qiao

宿主启动一个固定角色的本地 Qiao 进程，即可在同一连接里查看任务、收取规划任务和交付代码。运行库的结构是 `<Runs>/<运行名>/run.sqlite`。同一角色可以在不同运行中领取任务。

## 配置一个宿主

```sh
qiao setup cursor --library "/absolute/path/to/Qiao/Runs" --dry-run
qiao setup cursor --library "/absolute/path/to/Qiao/Runs" --write
qiao doctor --library "/absolute/path/to/Qiao/Runs" --check-auth
```

`setup` 支持 `agy`、`claude-desktop`、`cursor`、`codex`。默认角色与宿主同名，Codex 使用 `codex-mcp`，可用 `--agent agy-fe` 等名称覆盖（`codex`、`claude`、`agy-cli` 与 `integrator` 保留给本地原生执行器，不能用作 MCP 角色）。管线中的 `agent` 须与该名称一致。要分配编码任务，节点需声明 `"role":"code"` 并绑定 Git 项目。

默认调用创建私有的 `0700` 运行库，通过真实 stdio 握手核对九项工具，然后输出配置和目标路径。`--write` 将 `qiao` 条目合入现有宿主配置。`--dry-run` 使用临时库检查工具，只输出预览。已有库权限不符时，`doctor` 的 `runs.mode` 会显示当前权限。确认目录归自己独用后可用 `chmod 700 "/absolute/path/to/Qiao/Runs"` 修正。安装后可用 `qiao sessions --library "/absolute/path/to/Qiao/Runs"` 查看已连接的宿主。

- AGY 使用 `~/.gemini/config/mcp_config.json`。[AGY MCP 配置](https://antigravity.google/docs/mcp)
- macOS 上的 Claude Desktop 使用 `~/Library/Application Support/Claude/claude_desktop_config.json`。[Claude Desktop 配置](https://py.sdk.modelcontextprotocol.io/get-started/real-host/)
- Cursor 使用 `~/.cursor/mcp.json`。[Cursor MCP 配置](https://cursor.com/docs/mcp)
- Codex 使用 `$CODEX_HOME/config.toml`，默认路径是 `~/.codex/config.toml`。生成的表名是 `[mcp_servers.qiao]`。

## 安装到 Antigravity

1. 构建 `qiao` 可执行文件，例如在仓库根目录运行 `cargo build --release`。记录 `target/release/qiao` 的绝对路径和运行库的绝对路径。
2. 在支持插件的 AGY CLI 中，从仓库根目录验证并安装本地插件。

   ```sh
   agy plugin validate ./plugins/qiao-worker --strict
   agy plugin install ./plugins/qiao-worker
   ```

3. 打开 AGY 的 `/plugin` 或应用的 Customizations 面板，启用 **Qiao Worker**。按提示填写可执行文件、运行库和收件人，例如 `agy`。后续编排须使用完全相同的收件人名称。
4. 打开目标工作目录并输入「用 qiao-work 处理一项任务」。插件内的技能调用本地 MCP 工具。安装本身不会启动一个自动工作的模型会话。

可用一条小任务验证连接。在模型会话外派单，在插件配置的运行库下选择一个子目录，再调用一次技能。随后用 `status` 检查任务状态和回答。

```sh
target/release/qiao --db /absolute/path/to/Qiao/Runs/demo/run.sqlite submit --agent agy "用一句话描述当前项目"
target/release/qiao --db /absolute/path/to/Qiao/Runs/demo/run.sqlite status
```

本地插件封装使用 Google 支持的 `plugin.json`、`mcp_config.json` 和 `skills/<name>/SKILL.md`。安装路径变量由宿主在启用插件时填写。[Google 插件文档](https://antigravity.google/docs/build-plugins)

## 在原聊天中完成编码任务

在 Qiao 自定义管线中，给 AGY 选择编码角色，并把任务命名为 `backend` 或 `frontend`。在任务说明里写明实现范围与验收条件，让集成节点依赖这个编码节点。CLI 可使用同一个[示例模板](../examples/agy-code.json)。每个编码运行需要有首个提交的 Git 项目；在 Qiao 启动运行时指定项目自己的集成测试命令。

在 AGY 的 MCP 设置里一次添加本地 stdio 服务。下面是 macOS 的配置格式，请填已经构建的新版本 Qiao 可执行文件和桌面运行库的绝对路径。Qiao 桌面默认把运行库放在用户目录下的 `Library/Application Support/Qiao/Runs`。以后每次创建管线都可以通过同一服务点名。

```json
{
  "mcpServers": {
    "qiao": {
      "command": "/absolute/path/to/qiao",
      "args": ["mcp", "--agent", "agy", "--library", "/absolute/path/to/Qiao/Runs"]
    }
  }
}
```

用 `list_runs` 读取运行名称，用 `list_ready_tasks` 查看当前角色的 `run`、`id`、`key`、`attempt`、指令摘要和适用的领取工具。可传 `{"run":"backend-demo"}` 筛选任务。收件箱的 `claim_task` 按运行名和任务编号顺序领取，成功时返回所属 `run`。后续 `preview_plan` 和 `complete_task` 接受同一 `run`，省略时由收件人、任务编号和原回执共同定位。编码工具在运行库模式下需要明确传入 `run`。

提交代码前可调用 `preview_code_diff`，传入领取时的 `run`、`id`、`attempt`、`token`。`status` 包含未跟踪文件，`diffstat` 比较已跟踪文件与冻结基线，包含已提交、已暂存和未暂存的更改。预览保留索引和 HEAD。

每个运行使用 `<运行库>/<运行名>/run.sqlite` 和同目录的 `worktrees`。在 AGY 原聊天里亲自发出一次请求，例如「做 Qiao 运行 `backend-demo` 的 `backend`，第 1 次尝试。请在分配的工作目录写代码、跑测试，把实际改动交回，并在这里汇报」。AGY 按以下顺序操作：

1. 调用 `claim_code`，传 `{"run":"backend-demo","key":"backend","attempt":1}`。也可以用数字 `id` 代替 `key`。收件人和上游依赖须匹配。会话保存返回的领取凭据，在返回的绝对工作目录编辑、运行测试。如果 AGY 请求工作目录访问权限，请核对该路径。
2. 调用 `finish_code`，传入相同的 `run`、返回的数字 `id`、`attempt`、`token` 和含测试结果的 `summary`。Qiao 从已绑定的工作目录采集 Git 变更并返回候选提交。工作失败时附加 `"failed":true` 及原因。领取凭据只用于工具调用，不写进消息、文件或报告。
3. 用原领取凭据调用只读的 `code_status`，传相同的 `run`、数字 `id`、`attempt`、`token`。如果 `finish_code` 的回包丢了，先立即查一次：编码任务仍是 `claimed` 时可用完全相同的参数重发 `finish_code`；已是 `completed` 时直接用查询返回的候选提交，不要重交。不要为确认交付而重新领取。
4. 确认编码任务已交付（`completed`）后，可传 `wait_seconds: 30`，由 Qiao 等已配置的下游集成。如果到期仍是 `queued` 或 `claimed`，需要最终结果时可用同一凭据继续有界等待，不要连续发起即时查询，也不用让用户重新点名；若明确阻塞则如实汇报。
5. AGY 在原聊天分别汇报自己的改动、测试及候选提交，以及 Qiao 下游集成节点的独立结果。只有集成节点为 `completed` 且返回提交号，才表示 Qiao 对包含本次改动的候选复测通过。`queued` 或 `claimed` 只表示仍在等结果；`not_included` 表示集成候选未包含本次编码提交，不能算它通过复测。没有下游集成就说明未配置；查询出错就说明未确认。打开集成节点可查看差异和独立测试日志，再决定是否合入。

`code_status` 的 `wait_seconds` 可省略，取值为 0–30 秒，默认 0（立即返回）。返回编码任务的 `id`、`attempt`、`status`、`commit` 和下游集成数组 `integrations`。每个集成条目也包含 `id`、`attempt`、`status`、`commit`。没有可报告的提交时 `commit` 为 `null`，没有下游集成时 `integrations` 为空数组。

对已有的单库运行，MCP 命令可设为 `qiao --db /absolute/path/to/run.sqlite mcp --agent agy --coding-work-dir /absolute/path/to/worktrees`，工具调用省略 `run`。原有的 `--coding-library` 仍提供三项编码工具。单库收件箱的启动方式见下节。

## 连接单个收件箱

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
| `preview_plan` | 当前规划任务的数字 `id`、`token`、计划 JSON 编码成的字符串 `result` | 返回 `summary` 与按原顺序排列的 `tasks`。每项的 `needs` 列出前置任务名称，`stage` 从 1 开始。预演只读，`task_id` 此时为 `null`。 |
| `complete_task` | `{"id":1,"token":"<领取时返回的值>","result":"工作报告"}` | 成功返回任务编号及最终状态。失败时添加 `"failed": true`，在 `result` 中说明原因。工具错误通过 `isError` 返回。 |

若规划任务要求 Codex 先实现接口、Claude 再对接页面，`result` 字符串中的计划可以这样写。

```json
{
  "summary": "状态接口返回 ok 字段",
  "tasks": [
    {"id":"page","agent":"claude","instruction":"显示接口状态","needs":["api"]},
    {"id":"api","agent":"codex","instruction":"实现状态接口"}
  ]
}
```

用本次领取的凭据调用 `preview_plan` 后，`api` 的阶段是 1，`page` 的阶段是 2。阶段描述依赖顺序，同一阶段的开始时间还受模型选择和可用工作进程影响。依赖名写错时，修正原计划再预演即可。要正式派单，将同一份 `id`、`token`、`result` 交给 `complete_task`。旧客户端也可直接调用 `complete_task`，发布时后端会核对计划。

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
