# Qiao 本地后端接口 v1

客户端启动 `qiao --db <运行数据库的绝对路径> api`，通过标准输入写一行 JSON，通过标准输出读一行 JSON。一个连接绑定一次运行；客户端退出后，已经启动的后台执行器会继续工作。AGY 等外部工作会话使用单独的 MCP 入口，领取与回传各自角色的任务。[MCP 接入说明](plugin.md)

## 消息格式

```json
{"v":1,"id":7,"request":{"op":"events","after":0,"limit":100}}
```

```json
{"v":1,"id":7,"result":{"events":[],"next_cursor":0}}
```

`id` 是客户端给出的非负整数。每条请求最多 2 MiB（含换行），依次得到一个回复。`result` 和 `error` 二选一。可识别请求的回复沿用请求编号；消息无法解析时编号为 null。错误对象包含 `code`、`message`，错误码为 `invalid_request`、`unsupported_version`、`frame_too_large` 或 `operation_failed`。单条消息出错后同一连接仍可继续使用。请将 stderr 与协议输出分别接收。

## 操作

下表列的是 `request` 对象中除 `op` 以外的字段。文件路径使用绝对路径。每次新管线选择一个新的数据库。JSON 模板示例见[默认管线](../examples/team.json)。

| op | 字段 | 成功结果 |
| --- | --- | --- |
| `doctor` | 无 | 本机原生 CLI 的标识和可执行路径 |
| `inventory` | 无 | 本机工具、运行绑定的 `project`、执行器 `driver` 及逐角色的任务和 MCP 会话。选择尚未创建的数据库时，可先查看本机工具 |
| `sessions` | 无 | 当前数据库上已经连接的 MCP 客户端、角色及连接时间。客户端名称来自握手 |
| `validate` | `pipeline` | 检查图中的依赖、环和集成节点接线，返回 `{"valid":true}` |
| `submit` | `pipeline`、`request`（需求文字）、`project`（有原生节点或允许派出原生节点时必填） | 保存模板和 Git 基线，返回初始节点名称到数字任务编号的映射。动态任务的编号随后出现在快照中 |
| `enqueue` | `agent`、`instruction` | 向独立收件箱添加任务并返回任务。已提交管线会拒绝追加 |
| `start` | `project`、`work_dir`、`check` | 返回已经取得执行锁的后台进程状态。工作目录放在项目外。含集成节点时，必须传入测试程序及参数数组，如 `["cargo","test","--offline"]` |
| `driver` | 无 | 运行方式、执行器状态、PID、开始和结束时间、错误及本地日志路径 |
| `snapshot` | 无 | `project`、`tasks`、`edges`、`status`、`cursor`、`approval`。边为 `{"from":1,"to":2}`，编号与任务表一致 |
| `events` | `after`（非负游标）、`limit`（1–1000） | 返回按序递增的事件页及 `next_cursor`。没有新事件时游标保持原值 |
| `cancel` | 无 | 首次取消返回 `{"changed":true}`，重复取消返回 false。取消整次运行，已完成产物可继续查看 |
| `attempts` | `task` | 当前和历史尝试的编号、状态和结果。编号从 1 开始 |
| `retry` | `task`、可选布尔 `abandon_claim` | 重试失败节点。仅在已确认旧执行者停止后，才可显式回收未交回的领取凭据 |
| `review` | `task` | 已完成开发或集成任务的 `task_id`、`attempt`、`commit`、`diff`、`check_log`。补丁、日志分别最多读取 256 KiB，通过 `diff_truncated`、`log_truncated` 标记截断 |
| `revise` | `task`、`expected_attempt`、`feedback` | 退回一个已完成的开发节点及受影响的后续节点。从已有代码继续修改，保留其他分支和所有旧尝试 |
| `approve` | `project`、集成任务的 `task`、`expect` | 使用审查回复中的完整提交号批准快进合入，成功返回 `{"approved":"<完整提交号>"}` |

## 工具和会话清单

`inventory` 返回 `{project,driver,agents}`。客户端在创建运行之前就可以查找工具，此时前两个字段均为 `null`。已选择运行时，`project` 引用提交时绑定的仓库，`driver` 提供 `state`、`mode` 和 `pid`。每个角色有以下字段。

| 字段 | 含义 |
| --- | --- |
| `id`、`adapter` | 角色名与内置接入方式。Codex、Claude 为 `native`，AGY 和自定义外部角色为 `mcp`，Aider 为 `discovery_only`，集成节点为 `builtin` |
| `executable`、`desktop_app` | 找到的本机 CLI 路径与 macOS 应用路径。各字段独立，缺失时为 `null`。非标准路径的 AGY CLI 可用 `QIAO_AGY_BIN` 指定 |
| `tasks` | 选中运行分给此角色的任务编号和持久化状态，例如 `{"id":4,"status":"claimed"}`。领取状态在执行者意外断开后也会保留 |
| `sessions` | 这一运行中完成握手且连接仍存活的 MCP 宿主。宿主名来自客户端自身。会话列表、执行器状态和任务记录各有独立的观测时间 |

## 按需求派出子任务

在一个没有上游节点的外部规划角色上设置 `dispatch`。例如下面的模板让 AGY 最多派出两项工作，集成节点等待实际派出的每一项。固定节点模板的行为保持兼容。[可运行的管线文件](../examples/dispatch.json)

```json
{
  "nodes": [
    {"id":"plan","agent":"agy","instruction":"按需求拆单","dispatch":{"agents":["codex","claude"],"max_tasks":2}},
    {"id":"test","agent":"integrator","instruction":"测试所有改动","needs":["plan"]}
  ]
}
```

规划会话通过原有 MCP 工具 `complete_task` 交还结果。它的 `result` 是一个字符串，字符串内的 JSON 如下。这个回答只会创建一个 Codex 任务。

```json
{"summary":"沿用现有就绪接口，现有测试必须通过","tasks":[{"agent":"codex","instruction":"修复后端的就绪状态返回值"}]}
```

每次运行最多一个派单节点，至少有一个直接后继。任务数从 1 到模板的 `max_tasks`，固定节点与预留名额合计最多 64 个。直接连接集成节点时，允许的角色须全部是原生编码角色。测试命令由启动者指定。生成的工作节点收到原始需求、共享摘要和分给自己的指令。规划结果与整批任务同时保存；工具拒绝格式或角色时，原凭据仍可用于修正提交。断线后用相同凭据重发完全相同的结果，只会生成一批任务。

前端收到新的 `task_created` 事件后重新读取 `snapshot`，用其中的 `edges` 更新画布。原来的后继现在同时等待规划节点和所有新任务。批准集成提交、退回单个编码节点和恢复连接沿用现有操作。

本地控制协议仍是 v1，数据库格式为 v3。新版可以只读打开旧数据库，首次写入时进行迁移并保留原领取凭据。升级前已连接的 MCP 服务仍可交付普通任务。如果它收到动态派单版本错误，宿主应重启该 MCP 服务并指向新版 `qiao`。直接读取 SQLite 的桌面客户端需要使用新版 `qiao-core`；通过控制协议接入的客户端继续使用 v1。

## 状态与重连

首次连接用 `snapshot` 取得同一数据库事务中的任务、依赖和游标。从该游标请求 `events`，翻页到空页。需要刷新完整内容时重新取快照，从新游标继续。事件含 `seq`、`task_id`、`kind`、`status`、UTC `timestamp`。事件只记录状态，不含领取凭据、需求文字或模型输出。旧数据库第一次由新版本写入时生成基线快照事件，时间是迁移时间。

运行状态为 `empty`、`pending`、`running`、`failed`、`cancelled` 或 `completed`。节点状态表示队列中的实际情况。运行取消后，尚未交付的节点标为 `blocked`，运行本身标为 `cancelled`。后台终止本机托管的 Agent 与测试进程组；已在外部 MCP 宿主运行的模型由宿主管理，旧领取凭据失效。后台进程异常消失时 `driver` 返回 `interrupted`，可再次 `start`；已领取但结果未知的节点需要核对后回收。后台进程的运行状态与是否已经批准合入分别查询。

## 审查与返工

展示 `review` 回复中的差异和测试证据，并保留同一回复的 `attempt` 和 `commit`。退回开发节点用它的尝试编号，批准集成节点用它的提交号。两者都不能从后续快照替换为“最新版本”。并发返工保留审查记录并使旧候选失效。成功合入后，快照的 `approval` 含 `task_id` 和 `commit`。若操作进程在 Git 已更新、数据库凭据写入前退出，可用相同参数再次批准。

后端持有 SQLite、Git 与本机进程。客户端只需掌握这份协议，无需写数据库、解析 CLI 提示文字或向进程号发送信号。
