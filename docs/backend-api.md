# Qiao 本地后端接口 v1

客户端启动 `qiao --db <运行数据库的绝对路径> api`，通过标准输入写一行 JSON，通过标准输出读一行 JSON。一个连接绑定一次运行；客户端退出后，已经启动的后台执行器会继续工作。原生角色 `agy-cli` 由后台直接执行。原聊天角色 `agy` 和其他外部工作会话使用 MCP 领取与回传任务。[MCP 接入说明](plugin.md)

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
| `doctor` | 无 | 返回 Codex、Claude、AGY CLI（`agy-cli`）的 `[{id,executable}]`。完整工具、登录和运行库诊断见下方的 `qiao doctor` 命令 |
| `inventory` | 无 | 本机工具、运行绑定的 `project`、执行器 `driver` 及逐角色的任务和 MCP 会话。选择尚未创建的数据库时，可先查看本机工具 |
| `project_runs` | `project`、可选 `library` | 返回该项目在指定运行库中的 `runs`、跳过数量和 `truncated`。排序和字段见「查看同一项目的多个运行」 |
| `models` | `agent` | 该 Agent 当前可选的模型或路由名，返回 `{agent,source,models}`。可在创建运行前调用 |
| `model_policy` | 无 | 返回 `require_choice` 和 `awaiting`。后者列出等待选择的任务，每项含 `task_id`、`agent`、`attempt` |
| `set_model_policy` | 布尔 `require_choice` | 更新本次运行的选模方式并返回当前策略。设为 true 后，未选择的原生任务等待用户决定 |
| `select_model` | `task`、`expected_attempt`，以及 `model` / `default_model:true` 和/或 `reasoning_effort` / `default_effort:true`（至少指定一项，同一维度二选一） | 为尚未被领取的原生任务指定模型和/或推理深度（`none`、`low`、`medium`、`high`、`xhigh`、`ultra`、`max`，AGY 支持的档位见下文），或显式恢复原生默认值，成功返回该任务 |
| `sessions` | 无 | 当前数据库上已经连接的 MCP 客户端、角色及连接时间。客户端名称来自握手 |
| `validate` | `pipeline` | 检查图中的依赖、环和集成节点接线，返回 `{"valid":true}` |
| `submit` | `pipeline`、`request`（需求文字）、`project`（有编码、集成节点或允许派出编码任务时必填） | 保存模板和 Git 基线，返回初始节点名称到数字任务编号的映射。动态任务的编号随后出现在快照中 |
| `submit_auto` | `request`（需求文字）、可选的 `project` | 返回与 `submit` 相同的编号映射。有仓库时使用[动态派工模板](../examples/dispatch.json)，原生 AGY 规划节点按目标发布分工和依赖。启动本地执行器时可从运行参数、节点或项目配置取得集成检查。没有仓库时创建一个原生文本节点，启动后在临时空目录中运行。 |
| `enqueue` | `agent`、`instruction` | 向独立收件箱添加任务并返回任务。已提交管线会拒绝追加 |
| `start` | 可选 `project`、`work_dir`、正整数 `concurrency`、`check` 或 `checks`、`worktree_setup`、`check_idle_timeout_secs`、`check_wall_timeout_secs` | 启动后台驱动并返回取得锁的进程状态。可省略已绑定的项目。集成任务需要一条命令或一组检查。单条命令保持 argv 边界，例如 `["cargo","test","--offline"]`。多步格式见下方项目配置。 |
| `run_config` | 无 | 已保存的启动参数，含绝对路径 `project`、`work_dir` 和原样的 `check`，以及生效的可选并发、超时、`checks` 和 `worktree_setup`。未启动过返回 `null`。 |
| `resume` | 无 | 用原运行的配置继续调度。尚在执行的本地任务沿用原尝试，已经交付的任务保留结果。已有后台执行器在运行时返回该进程 |
| `driver` | 无 | 运行方式、执行器状态、PID、开始和结束时间、错误及本地日志路径 |
| `status` | 可选 `task` | 指定编号返回单个任务，省略时返回任务数组。合并失败的任务附带 `conflict`。 |
| `snapshot` | 无 | `project`、`tasks`、`edges`、`status`、`cursor`、`approval` 和 `can_enqueue`。边为 `{"from":1,"to":2}`。存在有效审查候选时，`active_review_task_id` 和 `active_review_revision` 给出同一候选的集成任务编号和版本。合入前仍需读取该任务的 `review` |
| `readiness` | 无 | 返回运行的 `status` 和各任务的 `id`、`agent`、`status`、`waiting_on`（未完成的直接依赖编号）、`awaiting_model`、`requested_model`、`model_selected`、可选 `requested_reasoning_effort` / `reasoning_effort_selected`、`next_for_role`。最后一项表示该任务在当前依赖、模型选择、退避时间与可用并发名额下是否可被调度 |
| `dispatch_plan` | `task`（规划任务编号） | 规划发布后返回 `summary` 和 `tasks`。每项含 `agent`、`instruction`、可选的 `role`、`model`、`reasoning_effort`、名称 `id`、依赖名称 `needs`、从 1 开始的 `stage` 和实际任务编号 `task_id`。旧运行缺少绑定时编号为 `null`。任务尚未发布拆分方案时整个结果为 `null` |
| `pipeline_template` | 无 | 返回提交时的管线定义，可重新编辑并保存为模板。运行时派发的子任务不写入模板。旧运行和独立收件箱返回 `null` |
| `events` | `after`（非负游标）、`limit`（1–1000） | 返回按序递增的事件页及 `next_cursor`。没有新事件时游标保持原值 |
| `cancel` | 无 | 首次取消返回 `{"changed":true}`，重复取消返回 false。取消整次运行，已完成产物可继续查看 |
| `attempts` | `task` | 当前和历史尝试的编号、状态、起止时间戳（`started_at_ms` / `ended_at_ms`）、外部编码工作树路径（`worktree`）、结果及模型/推理深度选择（已设置时包含 `requested_reasoning_effort` 与 `reasoning_effort_selected`）。编号从 1 开始。已登记的 Claude、Codex、AGY CLI 和集成测试尝试还含 `native_process`。`cwd` 是实际工作目录，`worker_pid` 是 Qiao 工作进程号，`native_pid` 是原生 CLI 或集成测试命令的启动进程号 |
| `activity` | `task`、`attempt`，可选 `after`（默认 0）、`limit`（默认 100，1–1000） | 这次尝试的原生编码活动，返回 `events`、`next_cursor`、`truncated`、`usage` |
| `usage` | 无 | 按原生 Agent 返回尝试总数、上报过用量的尝试数和各 token 字段的已知小计 |
| `check_log` | `task`、`attempt`，可选字节位置 `offset`（默认 0）、`limit`（默认 4096，1–65536） | 分页读取指定集成尝试的测试日志，可在测试进行中轮询 |
| `retry` | `task`，可选 `expected_attempt`、`model`、`default_model`、`reasoning_effort`、`default_effort`、`abandon_claim`、`feedback` | 重排一个失败任务。反馈与重排同时保存，只传给新的一次尝试。换模型/推理深度或显式改回默认值时须提供失败尝试的编号。省略对应字段会继承上次选择。仅在确认旧执行者停止后才回收未交回的领取凭据 |
| `guidance` | `task`、`text` | 追加持续有效的指导，返回投递结果。支持在线指导的服务可通过心跳接收，原生 CLI 在下次领取时读取。 |
| `cancel_task` | `task` | 停止指定的已领取任务。本机执行器清理其子进程，MCP 执行器的领取凭据失效。任务记为 `failed`，可调用 `retry`。原生执行器已丢失且无法确认原进程退出时，保留领取状态并返回原因。 |
| `resolve_conflict` | 集成任务的 `task`、`agent`，可选 `model`、`reasoning_effort`、`expected_attempt` | 让选定的原生编码代理处理这次合并，随后执行原集成检查，返回任务。 |
| `continue_integration` | 集成任务的 `task`，可选 `expected_attempt` | 校验保留工作树中手动完成的合并提交，随后执行原集成检查，返回任务。 |
| `reclaim` | `task`、`keep_worktree:true`，可选 `expected_attempt` | 回收外部 MCP 编码凭据。返回与 `claim_code` 相同的 `task` 和 `worktree`，新尝试复用暂存区和全部本地编辑。以新 `task.attempt` 和 `task.token` 调用 `finish_code`。 |
| `review` | `task` | 已完成开发或集成任务的 `task_id`、`attempt`、`commit`、`diff`、`check_log`。同时返回 `review_revision`：可批准的集成候选为正整数，普通开发任务或尚未发布的集成结果为 `null`。补丁、日志分别最多读取 256 KiB，通过 `diff_truncated`、`log_truncated` 标记截断 |
| `revise` | `task`、`expected_attempt`、`feedback`，可选 `model` / `default_model:true`、`reasoning_effort` / `default_effort:true` | 重新排队该开发节点及受影响的后继。新工作树沿用运行基线和上一次开发提交。主仓可切换分支、提交热修复、保留暂存和未暂存的编辑。省略选模或推理深度时继承上次设置 |
| `approve` | `project`、集成任务的 `task`、`expect`、正整数 `review_revision`，可选 `mode`、`target_branch`、`message`、布尔值 `cleanup` | `expect` 与版本取自同一份 `review`。默认返回 `{"approved":"<受测提交号>","review_revision":N}`。分支和压缩交付另含 `mode`、`target_branch` 和 `delivered_commit`。启用清理时，另含 `cleanup` 报告 |
| `export_patch` | 集成任务的 `task` | 返回当前受测候选的 `task_id`、`base`、`commit`、`review_revision` 及完整补丁。可在批准前使用 |
| `templates` | 无 | 模板列表，每项含 `name`、`source`（`builtin` 或 `user`）及 `path`。内置模板的路径为 null。 |
| `stop` | 无 | 当前驱动状态。接到停止请求后返回 `stopping`，已运行的本地尝试结束后为 `stopped`。重复请求也返回当前状态。 |
| `cleanup`、`gc` | 可选 `run`（数据库路径）或 `library`，以及非负天数 `older_than`、布尔值 `keep_latest_attempt`、`dry_run` | 默认处理本连接绑定的数据库。结果给出计划、实际回收、跳过原因和逐库错误，见下文。 |
| `snapshot_tree` | `auth`、`snapshot_id` | 冻结输入的 `base_commit_oid`、`tree_oid`、`entries` 和 `omitted_manifest`。文件项含路径、大小、可读、已脱敏和可写补丁标记。 |
| `snapshot_read_file` | `auth`、`snapshot_id`、相对 `path`、`start_line`、`end_line` | 在导出文本中按从 1 开始的闭区间取行。返回 `lines`、`total_lines`、`start_line`、`truncated`、`redacted` 和 `patch_writable`。 |
| `snapshot_search` | `auth`、`snapshot_id`、非空单行 `query`、可选 `path_prefix`、`max_matches`（1–1000） | 在可见文件中搜索字面文本。返回含 `path`、`line` 和 `text` 的 `matches` 以及 `truncated`。 |
| `snapshot_read_artifact` | `auth`、`snapshot_id`、`target_task_id`、`target_attempt`、`kind`（`diff` 或 `check_log`）、字节 `offset` 和 `limit`（1–65536） | 读取冻结输入关联尝试的脱敏产物。返回字节数组 `data`、`next_offset`、`total_bytes`、`has_more`、`truncated`、`redacted` 和 `omitted_files`。检查日志须已结束。 |
| `poll_service_events` | `service_token`、可选非负 `after_seq`、`limit`（1–1000） | 返回按订阅和可见范围筛选的 `events`、`acked_seq`、`next_seq`。省略起点时从已确认位置继续。即使事件列表为空，`next_seq` 也可能前进。 |
| `ack_service_events` | `service_token`、非负 `acked_seq` | 确认已经消费的服务事件，返回单调递增的 `acked_seq`。超出当前日志末端的值会截到末端。 |
| `post_follow_up` | `service_token`、`request_id`、可选 `task_id`、`severity`（`info`、`warning`、`action_needed`）、`summary`、可选 `external_ref` | 留下脱敏卡片，返回 `id`、`service_id`、内容和 `created_at_ms`。同一服务重发相同请求得到原回执，重用编号更换内容会报错。 |
| `follow_ups` | 非负 `after_id`、`limit`（1–1000） | 操作者分页查看 `follow_ups`，用 `next_id` 继续。 |

快照读取的 `auth` 可以是观察服务的 `{"service_token":"…"}`，或任务租约的 `{"service_token":"…","task_id":1,"claim_seq":2,"claim_token":"…"}`。服务授权和任务可见范围仍适用。CLI 用连字符拼写这八个操作，例如 `qiao --db "$DB" snapshot-read-file 3 src/lib.rs --start-line 1 --end-line 20 < auth.json`。快照命令从标准输入读取整个 `auth` 对象，服务事件命令读取带 `service_token` 的对象。`post-follow-up` 从标准输入读取凭据及卡片字段。`follow-ups` 使用操作者连接。轮询成功后可将处理完的 `next_seq` 交给 `ack_service_events`。

## 新建运行、查看进度与恢复

```sh
qiao templates --format table
qiao run --project "$REPO" --template team --library "$RUNS" --check 'cargo test --locked' --follow "修复登录页面"
qiao run --project "$REPO" --auto "规划并实现请求"
qiao run --project "$REPO" --template ./my-pipeline.json "复查接口"
```

每次 `run` 创建独立的 `<UTC时间>-<需求短名>-<随机后缀>/run.sqlite`，目录权限为 `0700`。普通输出返回 `database`、`run`、`tasks`、`work_dir`、`template`、检查设置和 `driver`。内置名称是 `team`、`dispatch`、`agy-code` 和只读代码审查 `review`，默认使用 `team`。用户模板放在 `~/.config/qiao/templates/<名称>.json`，同名用户模板优先。其后查找内置模板，再查找项目的 `examples/<名称>.json`，也可直接传 JSON 路径。`--auto` 使用内置自动派工。`--model`、`--effort`、`--concurrency` 可为本次运行指定默认值。集成节点未指定任何检查时，快捷命令 `run` 以 `git diff --check <基线> HEAD --` 检查改动的空白问题。项目测试应写入配置或通过 `--check` 传入。

已有数据库可以用 `qiao --db "$DB" submit-auto [--project <仓库>] "<需求>"` 提交自动模板，用 `qiao validate --file <模板.json>` 校验模板，用 `qiao --db "$DB" pipeline-template` 取回保存的模板。这三个入口与 `submit_auto`、`validate`、`pipeline_template` 共用处理函数。对绑定单库的 API 客户端，新建运行的顺序是选择新数据库、`submit` 或 `submit_auto`、`start`。

| CLI | 输出与结束条件 |
| --- | --- |
| `run --follow` | 输出逐行 JSON。第一行为 `type=run`，含数据库路径。其后有 `event`、`activity`、`check_log`、`driver_log`，最后一行为 `driver`。驱动成功完成时退出码为 0。 |
| `events -f [--after N]` | 每行一个运行事件，`seq` 为下次续读游标。 |
| `activity TASK --attempt N -f [--after K]` | 每行一个活动事件。游标只属于这个任务和尝试。 |
| `check-log TASK --attempt N -f [--raw] [--offset B]` | 每行一页日志 JSON，也可用 `--raw` 连续写原始字节。使用字节 `next_offset` 续读。 |
| `driver-log [-n 100] [-f]` | 输出 `driver.log` 的末尾若干行，默认 100 行。`-n 0 -f` 从当前位置看新增输出。 |

跟随命令读完最后一页再退出。中途关闭输出连接，驱动仍继续工作。普通读取沿用原有 JSON 结构。`status`、`project-runs`、`attempts`、`usage`、`templates` 接受 `--format json|table`，默认 JSON。API 客户端可按 `events`、`activity` 和 `check_log` 各自的游标轮询。

`qiao --db "$DB" stop` 请求后台驱动暂停领取新任务，已启动的本地工作会收尾并保存结果。可用 `driver` 查看 `stopping` 到 `stopped` 的转换，再用 `resume` 继续同一数据库中的剩余任务。若在收尾期间调用 `resume`，同一驱动会再次查看队列。`cancel` 是永久取消整次运行的独立操作。

## 项目配置和多步检查

Qiao 先读 `~/.config/qiao/config.toml`（设置了绝对 `XDG_CONFIG_HOME` 时用其下的 `qiao/config.toml`），再读所选仓库根的 `.qiao.toml`。显式的 CLI/API 参数优先。表按字段合并，数组由较高层整组替换。文件中的相对目录和模板路径从该配置文件所在目录解析。各项均可省略。

```toml
default_template = "dispatch"
library = "../runs"
default_work_dir = "../worker-trees"
default_model = "provider/model"
default_effort = "medium"
concurrency = 3
cleanup_on_approve = false

[retry_policy]
max_retries = 1
backoff_secs = 5
retry_on = ["rate_limit", "timeout", "transient_network"]
fallback_models = ["provider/backup"]

[[checks]]
name = "format"
command = ["cargo", "fmt", "--check"]
idle_timeout_secs = 60
wall_timeout_secs = 300

[[checks]]
name = "tests"
command = "cargo test --locked"
wall_timeout_secs = 1800

[worktree_setup]
command = ["sh", "scripts/setup-worktree.sh"]

[worktree_setup.cache_env]
SCCACHE_DIR = "sccache"
```

- `library` 是新数据库的父目录。`default_work_dir` 为 `start`、`drive` 设置工作目录。`run` 在配置的工作目录下按运行名分隔各次尝试，通常位于 `<运行目录>/worktrees`。只设置 `default_work_dir` 时，`run` 也用它存放新数据库。未设置目录时，`run` 使用平台默认运行库。工作树须位于源仓库外。
- 原生节点及动态派工任务继承 `default_model` 和 `default_effort`，各节点或派工条目可以覆盖。模型和推理档位仍须受目标服务支持。提交时冻结这两个默认值和 `retry_policy`。
- 字符串命令经 `/bin/sh -c` 解释。数组按原样传给程序，可保留空格和空参数。运行级 `check` 或 `-- <程序> <参数>` 最高优先。否则先用该 `integrator` 节点的 `checks`，再用运行配置的 `checks`。例如 `{"id":"test","agent":"integrator","needs":["code"],"instruction":"verify","checks":[{"name":"lint","command":["make","lint"]}]}`。每组 1–64 步，按顺序执行，首个失败即停止。每一步的名称、命令和退出结果写入同一份 `qiao-check.log`。
- 每步可以单独指定空闲和总时限，单位为秒，范围 1–86400。启动时的显式超时覆盖步骤，未指定的维度继承节点、适配器及内置默认值。环境覆盖见后文。后台保存生效的检查和设置钩子，`resume` 沿用上次启动参数。
- 新建的编码或集成工作树会在工作树中运行 `worktree_setup.command`。集成钩子在合并后、第一项检查前执行，失败会留下日志并终止本次尝试。配置文件可以用 `worktree_setup = "命令"` 简写。项目中的命令以启动者权限执行。缓存映射为新目录命名，例如 `SCCACHE_DIR = "sccache"` 会指向项目专用缓存下的子目录。目录位于源码和工作树之外，映射拒绝绝对路径及 `..`。已有外层环境值（包括 `CARGO_TARGET_DIR`）优先。禁用构建缓存时跳过映射。

## 合并冲突与继续集成

本地编码任务合并上游输入或集成任务合并开发提交时，Git 的未合并索引会留在该次尝试的工作树中。`status`、`snapshot.tasks[]`、`attempts[]` 和失败任务的 `review` 返回同一个 `conflict` 对象。任务的 `result` 仍提供可读的错误文字。历史尝试保留诊断，旧库和普通失败可以省略此字段。

恢复尝试的 `attempts[].resolution` 给出 `source_attempt` 和 `mode`。`agent` 模式另含代理名 `agent` 及已指定的 `model`、`reasoning_effort`，`manual` 模式的 `commit` 是操作者提交的合并。成功后的 `review.resolution` 还附带原始 `conflict` 供追溯。批准使用顶层的受测 `review.commit`。

| `conflict` 字段 | 含义 |
| --- | --- |
| `conflicted_files: string[]` | Git 未合并索引中的完整相对路径列表，保留空格等文件名字符。 |
| `worktree: string` | 发生冲突的独立工作树绝对路径。手动处理时在此目录操作。 |
| `parent_commits: [string, string]` | 第一项是合并当时的 HEAD，第二项是 MERGE_HEAD，均为完整提交号。多个开发分支合并时，第一项可能已包含更早的合并。 |
| `merge_bases: string[]` | 这两个父提交的全部 Git 合并基点。项目起始提交另见 `snapshot.project.base`。 |
| `summary: string` | 未合并路径数和可用的 Git 冲突块行号。摘要从至多 16 KiB 的组合差异中选取前八个范围，过滤凭据，省略文件正文。二进制或删除冲突可能只有计数。 |

例如集成任务 4 第一次发生冲突时，`review` 可返回以下内容。示例提交号已缩写，实际接口返回完整 SHA。

```json
{"task_id":4,"attempt":1,"status":"failed","result":"integration could not complete: git merge conflict in 1 path(s); worktree retained at /work/4-integration-1","commit":null,"review_revision":null,"conflict":{"worktree":"/work/4-integration-1","conflicted_files":["src/lib.rs"],"parent_commits":["a1…","b2…"],"merge_bases":["c3…"],"summary":"1 unmerged path(s)\n@@@ -8,1 -8,1 +8,5 @@@"}}
```

**交给代理。** 两个恢复命令都接受失败集成任务的编号。请把刚读到的 `attempt` 作为 `--expected-attempt`，以免操作另一轮。Qiao 在新工作树用记录的两个父提交重现冲突，核对基点和路径后调用代理。可选 `codex`、`claude` 或 `agy-cli`。代理可直接暂存或提交。对于仅能编辑文件的代理，Qiao 可以暂存已消除 Git 冲突标记的文本文件并创建合并提交。二进制及结构性冲突需要明确暂存。原工作树可用于查看或保留人工编辑。

```sh
qiao --db "$DB" resolve-conflict 4 --agent codex --model "$MODEL" --effort high --expected-attempt 1
```

```json
{"op":"resolve_conflict","task":4,"agent":"codex","reasoning_effort":"high","expected_attempt":1}
```

在提交的管线顶层加入 `"on_conflict":{"agent":"codex","model":"...","reasoning_effort":"high"}` 可让执行器自动开始下一次化解尝试。`model` 和 `reasoning_effort` 均可省略。Qiao 为 Claude 和 AGY CLI 化解任务接受 `low`、`medium`、`high`、`xhigh`、`max`，可用档位取决于所选模型。代理执行失败、仍有未解决路径或检查失败时，该次尝试保留现场，等待操作者处理。继续合并剩余父提交时遇到新的冲突，会生成对应的新诊断。[Claude CLI 参数](https://code.claude.com/docs/en/cli-reference)

**手动处理。** 在 `conflict.worktree` 修改列出的文件，暂存并提交合并，然后提交继续请求。

```sh
git -C "$WORKTREE" status
# 编辑冲突文件后，按实际路径暂存
git -C "$WORKTREE" add -- src/lib.rs
git -C "$WORKTREE" commit --no-edit
qiao --db "$DB" continue-integration 4 --expected-attempt 1
```

```json
{"op":"continue_integration","task":4,"expected_attempt":1}
```

服务器核对工作树归属、未合并索引和 MERGE_HEAD，要求已跟踪文件及暂存区干净，HEAD 是包含两个记录父提交的合并提交。未完成合并、陈旧编号或脏工作树会在建立新尝试前被拒绝。检查从已核实的提交在新的工作树中开始，操作者的未跟踪文件留在原目录。

两条路径都在新的集成尝试中纳入其余开发提交，执行冲突发生时生效的设置命令、单条 `check` 或有序的多步 `checks` 及超时。`check_log` 按新尝试编号读取。当名额可用时，恢复调用等待集成检查完成。名额已满时返回 `queued`，执行器随后可领取已保存的恢复请求。后台运行在恢复后可以继续派发下游报告任务。使用前台 `drive` 的运行可再次执行原启动命令完成下游任务。图中任务全部完成后，从同一次 `review` 取 `commit` 和正整数 `review_revision` 进行批准，交付分支在批准时更新。

## 运行清理

```sh
qiao gc --library "$RUNS" --older-than 30 --keep-latest-attempt --dry-run
qiao cleanup --run "$DB" --keep-latest-attempt
qiao --db "$DB" approve --project "$REPO" --task "$TASK" --expect "$COMMIT" --review-revision "$REV" --cleanup
```

`--run` 选择一个数据库，`--library` 扫描库中私有的命名运行以及库顶层的数据库文件。`--older-than` 按最近运行活动计算整天数。`--keep-latest-attempt` 为每个任务保留最新尝试的工作树、对应快照引用和驱动日志。需要继续审查或批准的候选应使用这个选项。完整清理会移除审查、导出补丁和读取检查日志所需的磁盘产物。

执行删除时，后端持有 SQLite 的写入预留、驱动锁、任务锁、快照锁和批准锁。忙碌的运行、仍持有领取凭据的运行和交付中的运行会跳过。后端核对 Git 工作树所属仓库、基线、登记路径和本次任务的记录，再强制移除匹配的工作树。删除私有引用时同时核对 `refs/qiao/runs/<运行 UUID>/` 前缀和旧对象号。运行数据库、批准回执、原仓库分支与共享构建缓存保留。数据库副本会跳过清理。较早的 v5 项目库使用原驱动记录或带数据库身份的任务锁确认归属，缺少这些凭据时返回 `unverified_legacy_database`。工作树目录已消失时只回收可核实的本运行 Git 登记。

结果中的 `planned_worktrees`、`planned_refs`、`planned_logs` 和 `planned_bytes` 表示本次计划。`removed_worktrees`、`pruned_refs`、`removed_logs` 和 `reclaimed_bytes` 表示实际完成的回收。字节数按删除文件的逻辑长度计算，排除共享硬链接。Git 以后回收对象释放的空间另计。预演时实际回收为零。`skipped_active_runs` 列出锁或活动领取阻止的数据库，`skipped_runs` 给出年龄、状态等跳过原因，`errors` 按数据库给出校验或文件错误。重发清理会继续处理尚存的产物。

`approve` 的 CLI 和 API 都返回同一 JSON 回执。`--cleanup` 或 API 的 `"cleanup":true` 在批准写入后执行清理。省略时读取 `cleanup_on_approve`。`--cleanup=false` 或 API 的 `false` 可覆盖配置。清理的锁冲突或逐库错误记录在回执的 `cleanup` 中，已完成的交付仍有效。

## 交付受测代码

先运行 `qiao --db "$DB" review "$TASK"`。从这次回复复制完整的 `commit` 和正整数 `review_revision`。即使提交号相同，重新测试后也要使用新版本。三种模式共用同一次集成检查和上游提交包含关系的校验。

| `--mode` / `mode` | 目标和结果 |
| --- | --- |
| `ff-only`（默认） | 在原仓库、原分支、干净工作区上，将基线快进到受测提交。CLI 与 API 返回相同的 JSON 批准回执。 |
| `branch` | 在本机创建或快进 `target_branch`，使其指向受测提交。默认名为 `qiao/<运行 UUID 的前 12 个十六进制字符>`。主仓的 HEAD、文件和暂存区都保留，可处于分离 HEAD。需要移动的目标分支须在所有工作树中空闲。 |
| `squash` | 创建一个提交，唯一父提交为运行的 `base`，文件树与受测候选完全相同。`message` 指定提交说明，默认是 `Apply Qiao candidate <候选短号>`。省略分支时，当前分支须干净且位于基线。指定分支时可创建或快进它。若指定的正是当前分支，也要满足工作区快进条件。 |

`target_branch` 使用短分支名，如 `delivery/login`，适用于 `branch` 和 `squash`。`message` 仅用于 `squash`。目标上有独立提交时可选新的分支名。采集开发工作树和创建 squash 提交时，Git 使用项目内生效的 `user.name`、`user.email`，缺少的字段分别回退为 `Qiao`、`qiao@localhost`。

```bash
qiao --db "$DB" approve --project "$PROJECT" --task "$TASK" --expect "$COMMIT" \
  --review-revision "$REV" --mode branch --target-branch delivery/login
```

```json
{"op":"approve","project":"/work/app","task":3,"expect":"<review.commit>","review_revision":2,"mode":"squash","target_branch":"delivery/login","message":"修复登录表单"}
```

`approved` 始终指受测候选。对于 `squash`，`delivered_commit` 指新建的单父提交。成功后 `snapshot.approval` 同样保留受测的 `commit` 和新模式的交付字段。Qiao 在移动分支前持有 `approve.lock`，将版本、交付选项和实际提交写入 `applying` 记录。中断后重发原请求即可。目标已到实际交付提交时只补记回执，最终批准事件只写一次。[故障恢复验收](service-phase1-acceptance.md)

如需交给其他人应用，可直接导出基线到受测提交的完整 Git 补丁。CLI 的标准输出保留原始字节，包含二进制补丁和文件模式。导出不产生批准记录。

```bash
qiao --db "$DB" export-patch "$TASK" > candidate.patch
git -C "$BASE_CHECKOUT" apply --check /absolute/path/to/candidate.patch
```

`--task "$TASK"` 也可指定任务。IPC 请求为 `{"op":"export_patch","task":3}`。UTF-8 补丁在 `patch` 字符串中，需要按原样写出，包括末尾换行。遇到非 UTF-8 的文本差异时，`patch` 为 `null`，`patch_bytes` 为完整字节数组。导出没有 `review.diff` 的 256 KiB 预览上限。

## 配置宿主与诊断

`setup` 通过 CLI 运行。使用 `qiao setup <agy|claude-desktop|cursor|codex> --library <Runs绝对路径>` 可生成宿主配置并验证 MCP 握手。`--agent <角色>` 可覆盖默认角色。省略 `--library` 时，macOS 使用 `~/Library/Application Support/Qiao/Runs`。

| 命令 | 结果 |
| --- | --- |
| `qiao setup cursor --library "$RUNS" --dry-run` | 在临时运行库校验工具，返回预览的 `config`、`config_path`、`library` 和 `smoke.tools`。 |
| `qiao setup cursor --library "$RUNS" --write` | 在选定的私有运行库握手后合并宿主配置，成功时 `written` 为 true。默认调用也在选定库握手，仅 `--write` 写入宿主配置。 |
| `qiao doctor --library "$RUNS" --check-auth` | 返回 `tools` 和 `runs`。`tools[]` 分别给出 Codex、Claude、AGY CLI（`agy-cli`）、Git、AGY 的 `id`、`executable`、`desktop_app`、`auth`。可省略的 `--check-auth` 启用本机 CLI 登录探测。`runs` 报告路径、状态及预期权限 `0700`。 |

宿主使用 `qiao mcp --agent <角色> --library "$RUNS"` 连接整个运行库。每个运行位于 `$RUNS/<run>/run.sqlite`。一条连接提供以下九项工具。旧的单库 `--db` 和编码库 `--coding-library` 入口仍可使用。[MCP 字段和宿主示例](plugin.md)

| 工具 | 用法 |
| --- | --- |
| `list_runs`、`list_ready_tasks` | 前者列出可访问的 `runs[].run`，后者可按 `run` 筛选，返回本角色的 `run`、`id`、`key`、`attempt`、`summary` 和 `claim_tool`。 |
| `claim_task`、`preview_plan`、`complete_task` | 在运行库中领取收件箱任务、预览拆分计划、交回结果。 |
| `claim_code`、`preview_code_diff`、`finish_code`、`code_status` | 编码工具使用明确的 `run`。领取后凭原 `id`、`attempt`、`token` 预览或交付。`preview_code_diff.status` 包含未跟踪路径，`diffstat` 比较已跟踪内容与冻结输入。 |

## 工具和会话清单

`inventory` 返回 `{project,driver,agents}`。客户端在创建运行之前就可以查找工具，此时前两个字段均为 `null`。已选择运行时，`project` 引用提交时绑定的仓库，`driver` 提供 `state`、`mode` 和 `pid`。每个角色有以下字段。

| 字段 | 含义 |
| --- | --- |
| `id`、`adapter` | 角色名与内置接入方式。`codex`、`claude` 和 `agy-cli` 为 `native`，原聊天 `agy` 和自定义外部角色为 `mcp`，Aider 为 `discovery_only`，集成节点为 `builtin` |
| `executable`、`desktop_app` | 找到的本机 CLI 路径与 macOS 应用路径。各字段独立，缺失时为 `null`。非标准路径的 AGY CLI 可用 `QIAO_AGY_BIN` 指定 |
| `tasks` | 选中运行分给此角色的任务编号和持久化状态，例如 `{"id":4,"status":"claimed"}`。领取状态在执行者意外断开后也会保留 |
| `sessions` | 完成握手且连接仍存活的 MCP 宿主。托管运行还包含其所在运行库的在线宿主。`scope` 为 `run` 或 `library`。宿主名来自客户端自身。会话列表、执行器状态和任务记录各有独立的观测时间 |

使用 `qiao sessions --library <Runs>` 或 `qiao inventory --library <Runs>` 可汇总整个库的在线连接。同一库连接只计一次。

## 查看同一项目的多个运行

桌面客户端可发送 IPC 请求 `{"op":"project_runs","project":"<Git 项目>","library":"<运行库目录>"}`，也可执行 `qiao project-runs --project <Git 项目> --library <运行库目录>` 并读取标准输出的 JSON。该命令只读，查找库目录及一级运行子目录中的 `.sqlite`、`.sqlite3` 和 `.db`，按项目根目录筛选。各窗口对具体运行的操作仍使用各自的 `--db … api` 连接。

`runs` 按最新活动时间 `latest_activity` 倒序排列，同一时间按数据库路径排序。`created_at` 与 `latest_activity` 使用 UTC，旧库中未知时间为 `null`。`request_summary` 是脱敏后最多 160 个字符的请求摘要，`approved` 表示是否已有最终批准回执。每条含 `database`、Git 基线 `base`、分支 `branch`、运行 `status`、各状态任务数 `task_counts`、后台状态 `driver_state`、在线 MCP 会话数 `live_sessions` 以及与 `usage` 接口同格式的用量。后三项各自采样，暂时无法读取的项返回 `null`。合法但属于其他项目、尚未绑定项目的库分别计入 `other_projects`、`unbound`，无法读取的条目计入 `skipped`。一次最多枚举 4096 个目录项、检查 128 个候选库；`truncated` 为 true 时可选更小的目录查询。

## Claude 工作树测试权限

Claude 编码工作树默认使用 `edit_only`。设置 `QIAO_CLAUDE_TOOLS_PROFILE=edit_and_test` 后，Qiao 给受限的 Claude CLI 传入精确的 Bash 许可，包括 `cargo check`、`cargo test`、这两条命令的 `--locked --workspace` 形式，以及 `npm test`。Rust 调用方可用 `ExecutionOptions.claude_tools_profile` 覆盖环境设置。该模式要求 Claude 的 Bash 沙箱可用。

## 排查一次运行

用 `qiao --db "$DB" attempts "$TASK"` 或 `{"op":"attempts","task":3}` 找到尝试编号 `number`。`started_at_ms` 和 `ended_at_ms` 是领取和结束时的 Unix 毫秒数，两者都有值时可相减得到耗时。进行中的尝试和老记录可能缺少时间字段。`claim_code` 绑定成功后，`worktree` 给出该次外部编码的工作树路径。失败的 `result` 可含原生 CLI 的脱敏诊断尾部，最多 2 KiB。

MCP 工具 `code_status` 使用领取时的 `run`、`id`、`attempt`、`token`，可传 `wait_seconds`（默认 0，最大 30）。顶层的 `status`、`commit` 描述编码任务的交付。`integrations[]` 中的每项给出下游检查的 `id`、`attempt`、`status` 和 `commit`。只有 `completed` 且带有提交号才表示这次改动通过了独立集成测试。`not_included` 表示该次提交未被候选包含。集成失败时可附带 `check_log_tail`，最多 4 KiB，取自通过身份校验并脱敏的日志。

可用 `qiao --db "$DB" activity "$TASK" --attempt 1` 或下列 IPC 请求查看事件。

```json
{"op":"activity","task":3,"attempt":1,"after":0,"limit":50}
```

每条活动含 `seq`、UTC 时间 `timestamp` 和 `kind`。`turn_started` 表示回合开始，`tool_started` / `tool_completed` 表示工具执行，`message` 表示产生消息，`turn_completed` / `turn_failed` 表示原生 CLI 报告的回合结果。任务交付状态仍由 `snapshot` 或 `attempts` 给出，例如模型回合结束后，Git 提交仍可能失败。工具事件可含 `tool_name` 与 `detail`。详情只取工作树内的相对路径或已识别的命令名。

下一次查询把 `next_cursor` 传给 `after`。该游标属于一个任务的一次尝试，与 `events` 的运行游标独立。超过 512 条时保留最初 64 条和最新 448 条，`truncated` 为 true。页内序号可以跳过已淘汰的行。继续使用 `next_cursor` 即可读到随后到达的事件和最终用量。旧运行及外部 MCP 角色可以返回空活动页。

```json
{"op":"usage"}
```

`agents` 中每项的 `attempts` 包括排队中的当前尝试和已归档尝试，`reported_attempts` 只计算返回过至少一项 token 计数的尝试。`tokens` 包含 `input_tokens`（含缓存的总输入）、`output_tokens`、`cache_read_tokens`、`cache_write_tokens`。缓存字段是明细，再加到总输入上会重复计算。Claude 的普通输入、缓存读取与写入三项齐全时才计算总输入。AGY 将未缓存输入与缓存读取分开上报，Qiao 把两项相加得到总输入，缺少任一项时总输入为 `null`。每个字段只汇总实际收到的值，全缺显示为 `null`，明确上报的零保留为 0。`field_attempts` 给出各小计实际覆盖的尝试数。例如两次尝试中只有一次报告输出 token，`field_attempts.output_tokens` 就是 1。失败尝试也可能有用量，可以在 `attempts` 或 `activity` 的 `usage` 中逐次核对。

```json
{"op":"check_log","task":4,"attempt":1,"offset":0,"limit":4096}
```

`available` 表示能否定位这次尝试的日志。`data` 是字节数组，按 `next_offset` 接着读取并拼接后解码，可保留跨页的中文和非文本输出。`size` 和 `has_more` 描述本次读取时的文件大小和剩余数据；任务仍在执行时，即使已读到末尾，也可以从同一字节位置继续轮询。重新运行集成测试后使用新的 `attempt` 和起始位置 0。读取日志和批准合入是两个独立操作，批准仍需匹配通过测试的候选提交。

新执行器在启动测试时将日志标识绑定到当前尝试。日志尚未建立、已经移走或旧失败尝试缺少绑定时，返回 `available:false`。已绑定的文件被替换或重定向时，返回 `operation_failed`。旧版成功尝试可凭原有的 Git 测试记录读取。

## 在任务执行时选择模型

模板可显式指定节点模型和推理深度。自动模式依次使用节点选择、运行默认值和原生 CLI 默认值。希望逐任务选择模型时，在启动执行器前发送 `{"op":"set_model_policy","require_choice":true}`。原生规划任务以及随后发布的原生任务都会出现在 `model_policy.awaiting`。这里也可能列出尚在等待上游结果的任务，选择会保留到它实际可运行时。

前端对每个任务用其 `agent` 查询 `models`，从该回复构建选择器，并提供“使用 Agent 默认模型”。例如，用户为任务 5 选择目录中的一个 ID 后，发送 `{"op":"select_model","task":5,"expected_attempt":1,"model":"<所选 ID>"}`。使用默认项则把 `model` 换为 `"default_model":true`。执行器运行时会接收新选择；已经领取的工作保留本次决定。

| 目录来源 | 使用方式 |
| --- | --- |
| `agy_cli` | Antigravity CLI 通过 `agy models` 列出当前账户可用的模型 |
| `claude_cli`、`codex_cli` | 使用本机原生 CLI 公布的可见选项。Claude 使用初始化控制消息，Codex 使用原生模型目录 |
| `magpie` | 给控制客户端与执行器设置 `QIAO_MAGPIE_BIN` 为本机 Magpie CLI 的绝对路径。按 Codex 或 Claude 读取其可见模型和路由组。推理仍使用该原生 CLI 已配置的提供方 |
| `operator` | 使用绝对路径 `QIAO_MODEL_CATALOG` 指向 JSON，如 `{"claude":["sonnet"],"codex":["my-coding-model"]}`。该来源与 `QIAO_MAGPIE_BIN` 二选一 |
| `cli_default`、`host` | 对应原生 CLI 缺失或由外部 MCP 宿主管理。AGY 的 ACP 客户端支持在自己的会话列出和选择宿主公布的模型。[AGY 使用方法](plugin.md) |

提交选择和启动工作时都会复核所选 ID 属于该 Agent 的当前目录。后台进程继承启动时的环境，客户端与后台应使用相同的目录来源和原生提供方配置。路由组的实际响应模型、授权状态和余额由提供方决定。

某一边失败时，显示它的 `attempts`，让用户保留、改选模型或改回默认值。换模型重试可以直接发送 `{"op":"retry","task":5,"expected_attempt":1,"model":"<新选 ID>"}`。失败历史、重排和新选择在一个事务中保存。随后发送 `{"op":"resume"}`，其余成功任务保留原提交。客户端可根据 `model_selected` 区分显式默认值和没有记录的旧尝试。记录的 `requested_model` 是用户请求的 ID，实际响应模型需从宿主或提供方另行确认。

如果一个 Agent 在另一个选好模型前就失败，仍可给后者选模型。只要该任务自己的依赖都已完成，就能在同一运行启动它。集成节点继续等待两个分支都成功。

### 推理深度（Reasoning Effort）

Antigravity CLI 接受 `low`、`medium`、`high`、`xhigh` 和 `max`，执行器通过 `--effort` 将选择传给 AGY。各模型可用的档位由 AGY 决定。

Codex 支持通过 `reasoning_effort` 指定推理深度，允许值为严格白名单：`none`、`low`、`medium`、`high`、`xhigh`、`ultra`、`max`（拒绝其他值与注入字符）。执行 `codex exec` 时会自动追加 `-c model_reasoning_effort="<effort>"`。

配置来源与优先级（由高到低）：

1. **尝试级显式覆盖**：通过 CLI `select-model` / `retry` / `revise` 的 `--effort <EFFORT>`（或 JSON API 的 `reasoning_effort`）指定；传入 `--default-effort`（或 `default_effort:true`）可显式清除覆盖并回退为原生 CLI 默认值。`retry` 与 `revise` 省略该参数时自动继承上一次尝试的推理深度设置。
2. **管线节点级默认值**：在管线模板的 `nodes[*]` 中声明可选字段 `"reasoning_effort": "max"`（旧模板不传完全兼容），提交时写入第 1 次尝试，并在后续尝试中继承，直至被尝试级覆盖或清除。
3. **环境变量兜底**：未设置尝试级或节点级覆盖时，Codex 工作进程读取 `QIAO_CODEX_REASONING_EFFORT`（例如 `QIAO_CODEX_REASONING_EFFORT=max`）；后台调度器会将其随 `WorkerSettings` 透传给每个 `__run-attempt` 子进程。
4. **原生 CLI 默认**：以上均未指定（或显式使用 `--default-effort` / `default_effort:true`）时，不传 `-c model_reasoning_effort=...`，沿用 Codex 原生默认配置。

示例（为任务 5 指定 `gpt-6.2-astra` + `max` 推理深度）：

```bash
qiao --db /abs/path/to/run.sqlite select-model 5 --expected-attempt 1 --model gpt-6.2-astra --effort max
```

```json
{"op":"select_model","task":5,"expected_attempt":1,"model":"gpt-6.2-astra","reasoning_effort":"max"}
```

### 双层超时（Idle Timeout + Wall-Time Cap）

原生 CLI（`codex` / `claude` / `agy-cli`）与集成测试（`integrator`）均采用双层超时模型：

- **静默超时（`idle`）**：子进程 `stdout`/`stderr`（或集成测试日志 `qiao-check.log`）持续产生新字节时自动刷新活跃时间；仅当连续静默超过 `idle` 无任何输出时才判定卡死，并执行整棵进程树强杀（macOS `killpg` / Linux delegated cgroup v2 `cgroup.kill` 或 `setsid` + `killpg` / Windows JobObject）。
- **总墙钟上限（`wall`）**：防止死循环持续刷日志的硬兜底上限，达到后同样强杀整棵进程树并明确区分 `idle` 与 `wall-time` 超时原因。

默认契约值：

| 角色 | 默认 `idle_timeout_secs` | 默认 `max_wall_time_secs` |
| --- | --- | --- |
| `codex` / `claude` / `agy-cli` | `600`（10 分钟无输出） | `3600`（60 分钟总上限） |
| `integrator` | `300`（5 分钟无日志输出） | `1800`（30 分钟总上限） |

超时配置优先级（由高到低，所有数值范围校验 `1..=86400` 秒）：

1. **环境变量覆写**：`QIAO_AGENT_IDLE_TIMEOUT_SECS`、`QIAO_AGENT_WALL_TIMEOUT_SECS`（原生 Agent）；`QIAO_CHECK_IDLE_TIMEOUT_SECS`、`QIAO_CHECK_WALL_TIMEOUT_SECS`（集成检查）。后台调度器会随 `WorkerSettings` 透传给每个 `__run-attempt` 子进程。
2. **CLI / API 集成参数**（仅集成检查）：`start` / `drive` / `integrate` 的可选 `--check-idle-timeout-secs` / `--check-wall-timeout-secs`（API `start` 为 `check_idle_timeout_secs` / `check_wall_timeout_secs`）。
3. **管线节点级配置**：`nodes[*]` 中可选 `idle_timeout_secs` 与 `max_wall_time_secs`（旧模板不传完全兼容）。
4. **服务适配器配置**：`qiao_run_services.adapter_json`（可通过管线模板 `services.<id>.idle_timeout_secs` / `max_wall_time_secs` 调整；旧库缺失 `idle_timeout_secs` 时自动回退默认）。
5. **内置默认值**：上表默认值。

### Worktree 共享构建缓存与集成洁净树校验

- **共享构建缓存**：Qiao 为同一目标项目在 worktree 与源仓库之外创建按规范化项目路径哈希隔离的私有缓存目录（`0700` 权限，默认 `<work_dir>/.qiao-cache/<project-hash>/`，可用 `QIAO_CACHE_DIR` 指定根路径，或 `QIAO_DISABLE_BUILD_CACHE=1` 关闭）。
- **集成检查自动复用**：当集成 worktree 根目录存在 `Cargo.toml` 且未在进程环境或检查命令（如 `env CARGO_TARGET_DIR=...` / shell 赋值）中显式指定 `CARGO_TARGET_DIR` 时，自动向集成检查子进程注入 `CARGO_TARGET_DIR=<cache_dir>/cargo-target`，避免每次新建 worktree 从零冷编译。
- **Codex 沙箱最小权限权衡**：默认仅对 `integrator` 开启共享缓存，Codex 沙箱保持 `sandbox_workspace_write.writable_roots=[]`；仅当操作者显式设置 `QIAO_CODEX_SHARE_BUILD_CACHE=1` 时，才将私有托管的 `<cache_dir>/cargo-target` 加入 `writable_roots` 并注入 `CARGO_TARGET_DIR`（绝不开放宿主机任意路径，只读模式永不开启）。
- **集成测试后的洁净树校验**：集成测试成功退出后，若发生**已跟踪文件修改、暂存区变更或 HEAD 漂移**仍严格拒绝失败；若仅产生**未跟踪的临时测试产物**，不再推翻已通过的测试结果，这些未跟踪文件绝不会进入测试前已固定的候选提交，并在 `qiao-check.log` 末尾附带被忽略未跟踪文件的数量与路径提示。

## 按需求派出子任务

在一个没有上游节点、支持规划和派工的角色上设置 `dispatch`。例如下面的模板让 AGY 最多派出两项工作，集成节点等待实际派出的每一项。固定节点模板的行为保持兼容。[可运行的管线文件](../examples/dispatch.json)

```json
{
  "nodes": [
    {"id":"plan","agent":"agy-cli","role":"plan","instruction":"按需求拆单","dispatch":{"agents":["codex","claude"],"max_tasks":2}},
    {"id":"test","agent":"integrator","instruction":"测试所有改动","needs":["plan"]}
  ]
}
```

原生规划节点（如 `agy-cli` / `codex` / `claude`）直接把下述 JSON 对象作为最终回复返回；外部 MCP 规划会话（如 `agy`）则通过 MCP 工具 `complete_task` 交还同一 JSON 字符串。这个回答只会创建一个 Codex 任务。

```json
{"summary":"沿用现有就绪接口，现有测试必须通过","tasks":[{"agent":"codex","instruction":"修复后端的就绪状态返回值"}]}
```

每次运行最多一个派单节点，至少有一个直接后继。任务数从 1 到模板的 `max_tasks`，固定节点与预留名额合计最多 64 个。直接连接集成节点时，每个允许的服务都须具备编码能力。发布计划时，每项任务的角色都须能交付 Git 候选。提交时绑定 Git 仓库后，外部 MCP 编码可使用 `{"agent":"agy","role":"code","instruction":"实现功能"}`。测试命令由启动者指定。生成的工作节点收到原始需求、共享摘要和分给自己的指令。规划结果与整批任务同时保存；工具拒绝格式或角色时，原凭据仍可用于修正提交。断线后用相同凭据重发完全相同的结果，只会生成一批任务。

前端收到新的 `task_created` 事件后重新读取 `snapshot`，用其中的 `edges` 更新画布。原来的后继现在同时等待规划节点和所有新任务。批准集成提交、退回单个编码节点和恢复连接沿用现有操作。

本地控制协议仍是 v1，数据库格式为 v5。新版可以只读打开旧数据库，首次写入时会迁移并保留原领取凭据。旧尝试缺失的选模信息按未知处理。使用动态派单、模型选择或新交付模式时应使用新版执行器。

## 并发、自动重试和外部通知

`qiao start --work-dir <dir> --concurrency 3` 和 `qiao drive --work-dir <dir> --concurrency 3` 指定整个运行的本地并发上限，包含集成检查。默认值为 2。每个编码任务使用自己的 worktree，同一个 Agent 可以同时处理多个任务。MCP 领取使用独立名额。后台 `resume` 沿用保存的上限。

可在管线或单个节点设置 `retry_policy`。节点配置覆盖整份管线配置，动态工作节点继承管线配置。以下配置允许一次原生任务自动重试，等待 5 秒后改用指定模型。

```json
{"retry_policy":{"max_retries":1,"backoff_secs":5,"retry_on":["rate_limit","timeout","transient_network"],"fallback_models":["provider/backup"]}}
```

`max_retries` 只计算此任务的自动重试次数。等待期间其他就绪任务可以占用名额。每次自动重试按顺序取一个备用模型，列表用完后继承最近选择。未配置策略或错误类别未匹配时，失败的尝试留待操作者处理。涉及 Magpie 的模型查询先读取 `magpie models <agent> --json`，兼容旧版针对该 Agent 的文本目录。成功结果按可执行文件和 Agent 在当前进程缓存 30 秒。

可在启动执行器时设置 `QIAO_ON_EXTERNAL_READY` 为可执行文件路径或 shell 命令。执行器观察到进入就绪状态的 MCP 尝试时传入 `QIAO_DB`（绝对路径）、`QIAO_TASK_ID`、`QIAO_AGENT` 和 `QIAO_ATTEMPT`。通知独立运行，限时 5 秒，退出状态不影响任务。新启动的执行器会通知当时已经就绪的尝试。

命令行对应操作为 `qiao guidance <task> "<text>"`、`qiao cancel-task <task>`、`qiao retry <task> --feedback "<text>"` 和 `qiao reclaim <task> --keep-worktree`。可在回收时加 `--expected-attempt <n>`，防止误替换别的会话刚领到的凭据。

## 状态与重连

首次连接用 `snapshot` 取得同一数据库事务中的任务、依赖和游标。布尔字段 `can_enqueue` 表示是否可以追加独立任务。已取消的运行和已提交的管线（包括未绑定 Git 的单节点管线）均返回假。从该游标请求 `events`，翻页到空页。需要刷新完整内容时重新取快照，从新游标继续。事件含 `seq`、`task_id`、`kind`、`status`、UTC `timestamp`。事件只记录状态，不含领取凭据、需求文字或模型输出。旧数据库第一次由新版本写入时生成基线快照事件，时间是迁移时间。

运行状态为 `empty`、`pending`、`running`、`failed`、`cancelled` 或 `completed`。节点状态表示队列中的实际情况。运行取消后，尚未交付的节点标为 `blocked`，运行本身标为 `cancelled`。本机工作进程会终止托管的 Agent 与测试进程组。已在外部 MCP 宿主运行的模型由宿主管理，旧领取凭据失效。后台状态、任务状态和合入批准分别查询。

后台意外退出时，`driver` 返回 `interrupted`。原生 CLI 和集成测试各由独立工作进程执行，仍可把原尝试的结果写回 SQLite。若还有后续节点，客户端直接向原库发送 `{"op":"resume"}`。后台根据任务状态继续，已交付的提交直接参与集成。旧模板中的 `agy` 仍通过原运行的 MCP 入口领取汇报任务。[两种恢复时机的实测](driver-crash-recovery.md)

工作进程从领取到交付一直持有任务锁。若它意外退出，后台保留原领取并报告任务编号和尝试编号。从 `attempts` 的 `native_process.cwd` 可以检查旧目录的 HEAD、已有提交与未提交修改。

决定重做后，发送 `{"op":"retry","task":5,"abandon_claim":true,"expected_attempt":1}`，其中两个编号取自刚核对的尝试。CLI 与 API 共用一次后端核对。工作进程仍持锁、原生 CLI、集成测试命令或其后代仍存活，或后端无法确认它们均已退出时，请求返回 `operation_failed`，保留原领取和尝试编号。可以在旧进程退出后重复原请求。后端在派单时保存宿主、启动会话以及内核进程身份，识别系统复用的 PID。同次开机的核对须在原用户和原进程可见范围内进行。旧版领取或在记录启动身份之前就中断的领取缺少核对依据，后端会拒绝回收。原执行者仍可凭原有凭据交付。

macOS 使用内核分配的进程代际和出生时的父进程代际。Linux 记录 PID 和以时钟滴答计数的启动时间，并为原生 CLI 和集成测试命令创建独立会话。如果一个会话里仍有成员早于这次任务启动，后端可以排除该会话中的进程，即便 PID 和启动滴答都碰巧与旧记录相同。后端还会记住核对时已经辨认出的后代。旧子进程即使被系统接管，仍能阻止重派。检查覆盖原用户可观察到的本机进程，遇到来源无法确定的孤儿进程仍会拒绝。[Linux 进程状态字段](https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html) · [Linux 会话与进程组](https://man7.org/linux/man-pages/man7/credentials.7.html)

重试成功后旧领取凭据失效，旧工作目录和启动记录保留。发送 `{"op":"resume"}` 后，仅中断的任务进入新工作目录，集成采用已交付的提交。[半成品核对](lost-worker-recovery.md) · [原生 CLI 与子进程的两次拒绝](native-retry-guard.md)

对已领取的 `integrator` 任务，工作进程先在运行库登记测试进程的身份，再放行测试命令。工作进程在测试中退出后，重试会在新的集成目录中重新合并两侧已交付的提交。合并冲突等已由工作进程上报的失败仍可按普通失败流程重试。

后台启动时会将项目、工作目录和测试命令保存在运行库旁的私有执行器目录中。命令按参数数组保存，带空格的参数和空字符串会原样传给测试程序。新进程继承启动客户端当前的环境，所以恢复时仍需提供本次使用的 CLI 和提供方设置。任务的选模记录继续从同一数据库读取。

收到 `retry` 或 `revise` 的成功回复后可直接调用 `resume`。如果 `run_config` 返回 `null`，用显式 `start` 建立配置。旧版本、仅在前台运行过的任务和复制的数据库都可这样接续。想改用不同的集成测试时，也可在后台退出后显式 `start`，下次恢复会沿用这次成功启动的参数。

## 审查与返工

展示 `review` 回复中的差异和测试证据，并保留同一回复的 `attempt` 和 `commit`。退回开发节点用它的尝试编号，批准集成节点用它的提交号。两者都不能从后续快照替换为“最新版本”。并发返工保留审查记录并使旧候选失效。成功合入后，快照的 `approval` 含 `task_id` 和 `commit`。若操作进程在 Git 已更新、数据库凭据写入前退出，可用相同参数再次批准。

例如，用户审查任务 5 的第一次尝试后，可以发送 `{"op":"revise","task":5,"expected_attempt":1,"feedback":"请保留响应值，并把成功响应文字提取为常量","model":"<该 Agent 目录中的 ID>"}`，随后发送 `{"op":"resume"}`。如果尝试编号已过期或模型不在该 Agent 的目录，后端会返回错误，原候选仍可审查。

后端持有 SQLite、Git 与本机进程。客户端只需掌握这份协议，无需写数据库、解析 CLI 提示文字或向进程号发送信号。
