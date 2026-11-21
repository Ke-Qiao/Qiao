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
| `sessions` | 无 | 当前数据库上已经连接的 MCP 客户端、角色及连接时间。客户端名称来自握手 |
| `validate` | `pipeline` | 检查图中的依赖、环和集成节点接线，返回 `{"valid":true}` |
| `submit` | `pipeline`、`request`（需求文字）、`project`（含原生开发节点时必填） | 冻结图与 Git 基线，返回节点名称到数字任务编号的映射 |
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

## 状态与重连

首次连接用 `snapshot` 取得同一数据库事务中的任务、依赖和游标。从该游标请求 `events`，翻页到空页。需要刷新完整内容时重新取快照，从新游标继续。事件含 `seq`、`task_id`、`kind`、`status`、UTC `timestamp`。事件只记录状态，不含领取凭据、需求文字或模型输出。旧数据库第一次由新版本写入时生成基线快照事件，时间是迁移时间。

运行状态为 `empty`、`pending`、`running`、`failed`、`cancelled` 或 `completed`。节点状态表示队列中的实际情况。运行取消后，尚未交付的节点标为 `blocked`，运行本身标为 `cancelled`。后台终止本机托管的 Agent 与测试进程组；已在外部 MCP 宿主运行的模型由宿主管理，旧领取凭据失效。后台进程异常消失时 `driver` 返回 `interrupted`，可再次 `start`；已领取但结果未知的节点需要核对后回收。后台进程的运行状态与是否已经批准合入分别查询。

## 审查与返工

展示 `review` 回复中的差异和测试证据，并保留同一回复的 `attempt` 和 `commit`。退回开发节点用它的尝试编号，批准集成节点用它的提交号。两者都不能从后续快照替换为“最新版本”。并发返工保留审查记录并使旧候选失效。成功合入后，快照的 `approval` 含 `task_id` 和 `commit`。若操作进程在 Git 已更新、数据库凭据写入前退出，可用相同参数再次批准。

后端持有 SQLite、Git 与本机进程。客户端只需掌握这份协议，无需写数据库、解析 CLI 提示文字或向进程号发送信号。
