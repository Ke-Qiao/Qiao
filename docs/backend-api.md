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

下表列的是 `request` 对象中除 `op` 以外的字段。文件路径使用绝对路径。每次新管线选择一个新的数据库。JSON 模板示例见[默认动态管线](../examples/dispatch.json)。

| op | 字段 | 成功结果 |
| --- | --- | --- |
| `doctor` | 无 | 返回 Codex、Claude、AGY CLI（`agy-cli`）的 `[{id,executable}]`。完整工具、登录和运行库诊断见下方的 `qiao doctor` 命令 |
| `inventory` | 无 | 本机工具、运行绑定的 `project`、执行器 `driver` 及逐角色的任务和 MCP 会话。选择尚未创建的数据库时，可先查看本机工具 |
| `agent_environment` | 可选 `library`、布尔 `check_auth` | 返回 `{runs,agents}`，含 CLI 与桌面版本、登录状态，以及各 MCP 宿主的配置与在线会话。默认跳过登录检查 |
| `setup_host` | `host`，可选 `library`、`agent`、布尔 `write`、`dry_run` | 验证 MCP 握手，返回与 `qiao setup` 相同的配置预览、握手结果和 `mcp_setup`。只有 `write:true` 写入宿主配置，不能与 `dry_run:true` 同用 |
| `remove_host_setup` | `host`，可选 `library` | 从该宿主配置中移除 `qiao`，返回 `{host,config_path,removed,mcp_setup}`。条目或文件不存在时 `removed` 为 false |
| `project_runs` | 可选 `project`、`library` | 返回运行库中的 `runs`、跳过数量和 `truncated`。传入 `project` 可按项目筛选。排序和字段见「查看运行库」 |
| `context_capsule` | 无 | 当前运行保存的脱敏会话胶囊。未传入胶囊或旧库中没有胶囊时返回 `null` |
| `playbook_read` | `project` | 项目守则的 `{path,markdown}`。文件缺失时 `markdown` 为 `null` |
| `playbook_distill` | `project`、`library`、可选布尔 `write` | 返回完整的拟议 Markdown、候选规则和扫描计数。显式传入 `write:true` 才写回项目 |
| `timeline` | 无 | 当前运行的实测时间范围、依赖关键路径、耗时最多的任务和按尝试排列的 `spans` |
| `analytics` | `project`、`library` | 项目汇总 `summary`、按 Agent、模型和推理深度分组的 `groups`，以及扫描范围 |
| `export_bundle` | `out` | 在指定新文件写入脱敏回放包，返回 `{format,sha256,path,bytes}` |
| `inspect_bundle` | `file`（也可用 `path`） | 验证格式、摘要和字段后返回完整回放包。只需要归档文件 |
| `models` | `agent` | 该 Agent 当前可选的模型或路由名，返回 `{agent,source,models}`。可在创建运行前调用 |
| `model_policy` | 无 | 返回 `require_choice` 和 `awaiting`。后者列出等待选择的任务，每项含 `task_id`、`agent`、`attempt` |
| `set_model_policy` | 布尔 `require_choice` | 更新本次运行的选模方式并返回当前策略。设为 true 后，未选择的原生任务等待用户决定 |
| `select_model` | `task`、`expected_attempt`，以及 `model` / `default_model:true` 和/或 `reasoning_effort` / `default_effort:true`（至少指定一项，同一维度二选一） | 为尚未被领取的原生任务指定模型和/或推理深度（`none`、`low`、`medium`、`high`、`xhigh`、`ultra`、`max`，AGY 支持的档位见下文），或显式恢复原生默认值，成功返回该任务 |
| `sessions` | 无 | 当前数据库上已经连接的 MCP 客户端、角色及连接时间。客户端名称来自握手 |
| `validate` | `pipeline` | 检查图中的依赖、环和集成节点接线，返回 `{"valid":true}` |
| `submit` | `pipeline`、`request`（需求文字）、`project`（有编码、集成节点或允许派出编码任务时必填）、可选 `context_capsule` 和 `disable_playbook` | 保存模板和项目起点，返回初始节点名称到数字任务编号的映射。动态任务的编号随后出现在快照中 |
| `submit_auto` | `request`（需求文字）、可选 `project`、`planner`、`dispatch`、`context_capsule` 和 `disable_playbook` | 返回与 `submit` 相同的编号映射。有项目文件夹时使用[动态派工模板](../examples/dispatch.json)。可用 `"dispatch":{"agents":["claude"],"max_tasks":1}` 限制规划节点能派给哪些助手、最多创建几项子任务。指定桌面规划助手时默认只派给该助手，其余情况沿用模板默认值。启动本地执行器时可从运行参数、节点或项目配置取得集成检查。未选择项目文件夹时创建一个本地文本节点，启动后在临时空目录中运行，此时传入派工限制会报错。 |
| `enqueue` | `agent`、`instruction` | 向独立收件箱添加任务并返回任务。已提交管线会拒绝追加 |
| `start` | 可选 `project`、`work_dir`、正整数 `concurrency`、`check_mode`、`check` 或 `checks`、`worktree_setup`、`check_idle_timeout_secs`、`check_wall_timeout_secs`、`snapshot_command`、`snapshot_dir`、`preview_command` | 启动后台驱动并返回取得锁的进程状态。可省略已绑定的项目。默认自动识别项目检查。单条命令保持 argv 边界，例如 `["cargo","test","--offline"]`。多步格式见下方项目配置。 |
| `run_config` | 无 | 已保存的启动参数，含绝对路径 `project`、`work_dir`、可选 `check_mode` 和 `check`，以及生效的可选并发、超时、`checks`、`worktree_setup` 和视觉预览设置。未启动过返回 `null`。 |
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
| `collisions` | 无 | 返回本次运行的并行编码任务、无法读取的任务和重叠路径。 |
| `steer` | `task`、`message`，可选 `expected_attempt`、`mode`、`invalidate_in_flight` | 写入操作者指导，返回 `guidance_id`、`task_id`、`input_version` 和 `outcome`。 |
| `guidance` | `task` | 按指导编号返回数组，包含内容、作者、目标尝试及投递回执。兼容旧客户端携带 `text` 写入持续有效的指导。 |
| `takeover` | `task`、`to`、`expected_attempt`，可选 `model`、`effort`、`reason`、`preserve_worktree`、`force_stop` | 返回已重新排队的任务、新 `attempt`、`handoff_commit` 和 `handoff_summary`。没有保留改动时后两项为 null。 |
| `human_patch` | `task`、`expected_attempt`，可选 `summary` | 将保留工作树中的人工改动作为编码候选提交，返回任务、`attempt`、`commit` 和 `actor:"human"`。 |
| `cancel_task` | `task` | 停止指定的已领取任务。本机执行器清理其子进程，MCP 执行器的领取凭据失效。任务记为 `failed`，可调用 `retry`。原生执行器已丢失且无法确认原进程退出时，保留领取状态并返回原因。 |
| `resolve_conflict` | 集成任务的 `task`、`agent`，可选 `model`、`reasoning_effort`、`expected_attempt` | 让选定的原生编码代理处理这次合并，随后执行原集成检查，返回任务。 |
| `conflict_info` | `task` | 只读。返回该任务最近一次合并冲突的路径、父提交、化解状态和差异。没有冲突记录时返回 `null`。 |
| `contract_locks` | 无 | 只读。返回 `{"locks":[...],"violations":[...]}`，包括契约提交、Red 命令退出码和曾被拒绝的路径。 |
| `continue_integration` | 集成任务的 `task`，可选 `expected_attempt` | 校验保留工作树中手动完成的合并提交，随后执行原集成检查，返回任务。 |
| `reclaim` | `task`、`keep_worktree:true`，可选 `expected_attempt` | 回收外部 MCP 编码凭据。返回与 `claim_code` 相同的 `task` 和 `worktree`，新尝试复用暂存区和全部本地编辑。以新 `task.attempt` 和 `task.token` 调用 `finish_code`。 |
| `review` | `task` | 已完成开发或集成任务的 `task_id`、`attempt`、`commit`、`diff`、`check_log`。同时返回 `review_revision`：可批准的集成候选为正整数，普通开发任务或尚未发布的集成结果为 `null`。补丁、日志分别最多读取 256 KiB，通过 `diff_truncated`、`log_truncated` 标记截断 |
| `revise` | `task`、`expected_attempt`、`feedback`，可选 `model` / `default_model:true`、`reasoning_effort` / `default_effort:true` | 重新排队该开发节点及受影响的后继。新工作树沿用运行基线和上一次开发提交。主仓可切换分支、提交热修复、保留暂存和未暂存的编辑。省略选模或推理深度时继承上次设置 |
| `diff_attribution` | 集成任务的 `task` | 只读。返回 `{task_id,commit,files}`。每个文件含上游负责人和逐段的新侧行号。 |
| `revise_comments` | `integration_task`、`comments` 数组，可选 `model`、`reasoning_effort` | 按编码任务合并反馈，一次事务返回 `{revised_tasks:[{task_id,new_attempt,comment_count}]}`。 |
| `preview_artifacts` | `task`，可选 `attempt`，默认当前尝试 | 只读。返回 `{pairs:[…]}`。没有快照的尝试返回空数组。 |
| `delivery_status` | `project`、`task` | 只读。返回 `head_diverged`、`current_head`、`behind_commits`、`can_fast_forward` 和 `worktree_clean`。 |
| `rebase_verify` | `project`、`task`、`expect`、`review_revision`，可选 `onto` | 在独立工作树重放受测差异并复跑检查。成功后返回 `{task_id,attempt,base,commit,review_revision}`。 |
| `pr_draft` | `project`、`task`，可选 `title` | 只读。返回 Markdown `body`、`title`、`task_id`、`commit`、`review_revision` 和 `check_log_sha256`。 |
| `create_pr`（别名 `deliver_pr`） | `project`、`task`、`expect`、`review_revision`、`target_branch`，可选 `base_branch`、`push`、`dry_run` | 默认返回 PR 草稿、参数数组 `commands` 和本地分支交付目标。显式推送成功后返回 `url`。 |
| `approve` | `project`、集成任务的 `task`、`expect`、正整数 `review_revision`，可选 `mode`、`target_dir`、`target_branch`、`message`、布尔值 `cleanup` | `expect` 与版本取自同一份 `review`。默认返回 `{"approved":"<受测提交号>","review_revision":N}`。分支和压缩交付另含 `mode`、`target_branch` 和 `delivered_commit`。启用清理时，另含 `cleanup` 报告 |
| `export_patch` | 集成任务的 `task` | 返回当前受测候选的 `task_id`、`base`、`commit`、`review_revision` 及完整补丁。可在批准前使用 |
| `templates` | 无 | 模板列表，每项含 `name`、`source`（`builtin` 或 `user`）及 `path`。内置模板的路径为 null。 |
| `review_verdicts` | 无 | 各审查任务历次尝试的结构化判定、摘要和全部发现。 |
| `heal_status` | 无 | 自动返工的策略、累计用量、停止原因和每轮返工明细。 |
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

## 普通文件夹与自动检查

`submit_auto` 与 `submit` 接受普通目录、尚无提交的 Git 项目和已有提交的 Git 仓库。前两种项目在 `snapshot.project` 中标记为 `"workspace_kind":"folder"`。`root` 指向选定文件夹，`base` 指向初始快照，`branch` 为 null，`shadow_repo` 指向运行数据库旁 Qiao 私有的隔离仓库。已有提交的仓库和旧版 v5 运行按 `git` 解释，响应可以省略 `workspace_kind` 和 `shadow_repo`。运行数据库、隔离副本和工作目录均应放在所选普通文件夹之外。初始快照复制常规文件，跳过符号链接和各层的 `.git`。上限为 20,000 个条目、单文件 64 MiB、文件总计 512 MiB。

```json
{"op":"submit_auto","project":"/Users/me/Desktop/site","request":"让首页在手机上更好读"}
{"op":"start","check_mode":"auto"}
```

`check_mode` 的缺省值为 `auto`。显式配置的命令或检查步骤优先。没有配置时，集成器在合并后的文件中依次查找以下入口。

| 项目文件 | 自动运行 |
| --- | --- |
| `Cargo.toml` | `cargo test --offline` |
| `Package.swift` | `swift test` |
| `package.json` 含有效的 `scripts.test` | `npm test` |
| `pyproject.toml` 或 `pytest.ini` | `pytest` |
| `go.mod` | `go test ./...` |

没有识别到测试套件时，集成器验证隔离合并和文件完整性，并在检查日志中记录实际完成的验证。检测到的脚本一旦失败，集成仍会失败。`ai_review_only` 跳过脚本测试，完成合并与完整性检查。`custom` 要求提供命令或检查步骤。单元素表达式（如 `["cargo test && echo ok"]`）自动交由 `/bin/sh -c` 执行。多参数数组保留参数边界。检查和准备命令使用继承的 PATH，并补入已安装的 Cargo、Homebrew 和用户工具目录。

默认动态模板由原生 AGY 规划，在允许的执行器中优先选用适合实现任务的 Codex。集成器检查后，AGY 按 `## 人话总结`、`## 专业技术报告` 输出中文报告。macOS 的「复制给 Gemini 解读」会把提问和技术正文写入剪贴板。用户仍需批准后才会更新原项目。

### 交付普通文件夹

从同一次 `review` 取出 `commit` 和 `review_revision`，再选一种交付方式。

```json
{"op":"approve","project":"/Users/me/Desktop/site","task":2,"expect":"<commit>","review_revision":1,"mode":"apply"}
{"op":"approve","project":"/Users/me/Desktop/site","task":2,"expect":"<commit>","review_revision":1,"mode":"export","target_dir":"/Users/me/Desktop/site-reviewed"}
```

普通文件夹省略 `mode` 时使用 `apply`。Qiao 比对初始快照和原文件夹，只回写候选涉及的文件。若这些文件已被手动修改，交付会停止。可使用 `export` 把完整候选写到原文件夹以外的绝对路径，再自行比较。导出目录必须尚不存在或为空。应用到原文件夹需要在同一卷上暂存文件，并使用硬链接安全替换。如果磁盘不支持，Qiao 会在批准前提示改用导出。两种交付都排除 `.git`。CLI 对应参数是 `approve --mode apply` 与 `approve --mode export --target-dir <绝对路径>`。

文件夹交付回执包含 `mode`、`delivered_commit` 和 `target_dir`。应用到原文件夹时还包含 `rollback_dir`，位于 `<数据库文件名>.rollback/`。恢复时先对照 `manifest.json` 检查交付后是否还有新的手动编辑，再从 `originals/` 按相对路径复制所需原件。清单中的 `added` 列出本次新增文件，`original_modes` 记录备份原件的权限。Git 仓库沿用 `ff-only`（默认）、`branch` 和 `squash` 的交付规则。

## 新建运行、查看进度与恢复

```sh
qiao templates --format table
qiao run --project "$REPO" --template team --library "$RUNS" --check 'cargo test --locked' --follow "修复登录页面"
qiao run --project "$REPO" --auto "规划并实现请求"
qiao run --project "$REPO" --template ./my-pipeline.json "复查接口"
```

每次 `run` 创建独立的 `<UTC时间>-<需求短名>-<随机后缀>/run.sqlite`，目录权限为 `0700`。普通输出返回 `database`、`run`、`tasks`、`work_dir`、`template`、检查设置和 `driver`。内置名称是 `team`、`dispatch`、`agy-code`、`agy-app` 和只读代码审查 `review`，默认使用 `dispatch`。用户模板放在 `~/.config/qiao/templates/<名称>.json`，同名用户模板优先。其后查找内置模板，再查找项目的 `examples/<名称>.json`，也可直接传 JSON 路径。`--auto` 使用内置自动派工。`--model`、`--effort`、`--concurrency` 可为本次运行指定默认值。`run`、`start` 和 `drive` 支持 `--check-mode auto|ai-review-only|custom`。

已有数据库可以用 `qiao --db "$DB" submit-auto [--project <项目文件夹>] "<需求>"` 提交自动模板，用 `qiao validate --file <模板.json>` 校验模板，用 `qiao --db "$DB" pipeline-template` 取回保存的模板。这三个入口与 `submit_auto`、`validate`、`pipeline_template` 共用处理函数。对绑定单库的 API 客户端，新建运行的顺序是选择新数据库、`submit` 或 `submit_auto`、`start`。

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

### 原生工作进程代理

操作者可以在 `~/.config/qiao/config.toml` 中设置下列字段。设置了 `XDG_CONFIG_HOME` 时使用其下的 `qiao/config.toml`。仓库的 `.qiao.toml` 无权设置工作进程代理。环境变量 `QIAO_WORKER_PROXY` 和 `QIAO_WORKER_NO_PROXY` 分别覆盖对应字段。`qiao start`、`drive` 和 `work` 还接受优先级最高的 `--worker-proxy <inherit|direct|URL>` 和 `--worker-no-proxy <LIST>`。例如 `qiao start --worker-proxy direct` 可覆盖 IDE 注入的代理。后台启动通过子进程环境传递覆盖值。`state.json` 和 `run_config` 均不保存代理地址或凭据。后续 `resume` 读取当时的环境和操作者配置。

在 Qiao 设置 → 代理与服务 → Worker 代理中保存设置，也会更新同一份操作者配置。恢复默认时移除对应键。桌面端创建的配置目录权限为 `0700`，配置文件权限为 `0600`。

```toml
worker_proxy = "http://127.0.0.1:8080"
worker_no_proxy = "localhost,127.0.0.1,::1"
```

- 默认的 `inherit` 保留已有环境。显式选择 `direct` 时，Qiao 在原生工作进程中移除大小写两种形式的 `HTTP_PROXY`、`HTTPS_PROXY`、`ALL_PROXY` 和 `NO_PROXY`，并清除指向临时目录或文件名含 `proxy` 的证书覆盖。其他系统或企业 CA 路径仍然生效。
- 自定义 URL 支持 `http`、`https`、`socks5` 和 `socks5h`。Qiao 将其写入大小写两种形式的 `HTTP_PROXY` 和 `HTTPS_PROXY`，清除 `ALL_PROXY` 和 `all_proxy`。替换继承的代理时也清理上述临时证书。配置了 `worker_no_proxy` 时会设置 `NO_PROXY` 和 `no_proxy`。
- 遇到代理或网络错误时，任务结果保留经过脱敏的具体错误和设置入口。Qiao 不会因连接失败自动改为直连。
- CLI 的 `qiao doctor` 返回 `worker_proxy` 对象。`mode` 为 `inherit`、`direct` 或 `custom`，`source` 为 `env`、`config` 或 `default`。`inherited_proxy_detected` 及 `ephemeral_proxy_ca_detected` 分别表示检测到宿主代理和临时 CA。`inherited_proxy_host` 只显示可解析的协议、主机和端口。在继承模式检测到回环代理或临时 CA 时，`warning` 给出提示。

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

在 `integrator` 节点上配置 `on_conflict` 可自动化解冲突。节点设置优先于旧模板的管线顶层默认值。只需指定一个本地编码服务 `codex`、`claude` 或 `agy-cli`。`model`、`reasoning_effort` 和 `max_attempts` 可省略。每对冲突父提交默认自动尝试一次，上限可设为 1–3。代理失败或留下冲突标记会消耗一次尝试。用尽次数后可用 `resolve-conflict` 手动再试。确定性集成检查失败会保留现场，等待操作者处理。

```json
{"id":"verify","agent":"integrator","needs":["left","right"],"instruction":"运行项目测试","on_conflict":{"agent":"codex","max_attempts":2},"checks":[{"name":"green","command":["cargo","test","--offline"]}]}
```

代理在独立工作树收到原计划、冲突文件和两侧编码任务摘要。Qiao 验证未合并索引为空，并检查冲突文件中的标记行。它先记录 `conflict_resolved`，随后纳入其余父提交并运行原检查。`{"op":"conflict_info","task":4}` 或 `qiao --db "$DB" conflict-info 4` 可读取 `attempt`、`worktree_path`、`base_commit`（多个合并基点时取第一个，完整列表见 `conflict.merge_bases`）、`ours_commit`、`theirs_commit`、`conflicted_paths`、`resolver_agent` 和 `status`。成功化解后还有 `resolution_commit` 和 `resolution_diff_summary`。差异使用 Git 的 `--remerge-diff`，只展示冲突文件从带标记的合并到实际解法的变化。预览限 256 KiB，超限时 `diff_truncated` 为真。

审查中的 `conflict_resolution` 提供相同证据，连续化解多个冲突时其 `previous` 数组保存较早的解法。化解发生后可能还需合并其他父提交，批准时请使用已经通过检查的顶层 `review.commit` 和 `review_revision`。

`status` 从 `conflicted` 进入 `resolving`。成功捕获解法时是 `resolved`，代理留下无效解法时是 `resolution_failed`。解法已提交、随后集成检查失败时，`conflict_info` 显示 `check_failed` 和已有的调解差异。已进入合并的上游契约同样约束代理对文件的编辑，调解中改写锁定测试会留下违规记录。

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

## 契约先行和红绿测试闸门

编码节点可先编写验收测试，再让下游节点实现需求。下面的管线让同一条命令在契约提交上先失败，在最终集成提交上再通过。

```json
{"nodes":[
  {"id":"spec","agent":"codex","instruction":"编写验收测试","contract_lock_paths":["tests/contract/**"],"lock_created_paths":true,"verify_red_check":["sh","tests/contract/check.sh"]},
  {"id":"implement","agent":"claude","needs":["spec"],"instruction":"实现功能并通过验收测试"},
  {"id":"verify","agent":"integrator","needs":["implement"],"instruction":"运行验收测试","checks":[{"name":"green","command":["sh","tests/contract/check.sh"]}]}
]}
```

- `verify_red_check` 是可选的非空参数数组。Qiao 在契约提交的独立工作树直接执行命令。正常退出且退出码非零时记录 `red_verified:true` 和实际退出码。退出 0 会使任务以 `contract_red_check_unexpectedly_passed` 失败。无法启动、被信号终止、超时或修改受测提交均使验证失败，下游继续等待。
- `contract_lock_paths` 默认为空。路径相对仓库根目录，目录前缀会覆盖子目录。`*` 和 `?` 匹配一个路径分量中的字符，独立的 `**` 匹配零或多层目录。显式模式按 ASCII 忽略大小写。`lock_created_paths` 默认为 `false`，启用后还会按实际文件名锁住契约节点新增或修改的文件，文件名中的通配符按字面处理。
- 契约节点完成时，Qiao 在同一数据库事务中启用锁并写入 `contract_locked` 事件。所有后代编码节点都要比较开始工作时的提交与交付提交，覆盖新增、修改、删除及重命名的两端。命中锁时返回 `contract_path_violation` 和具体路径，保留本次工作树。用失败尝试的编号执行 `retry` 后可修正实现并继续。
- 人工补丁也要通过本节点的 Red 检查和上游路径锁。接管时保留的改动计入最终检查，因此原工作者和接管者修改的文件都受同一份契约约束。
- 用 `qiao --db "$DB" contract-locks` 或 `{"op":"contract_locks"}` 查看证据。`locks[]` 给出 `contract_task_id`、`attempt`、`commit_oid`、`locked_paths`、`red_verified`、`red_exit_code` 和 `active`。未配置 Red 命令时退出码为 `null`。`violations[]` 保留违规任务、尝试、候选提交、对应契约尝试和路径。重试通过后仍可查看先前的违规记录。旧运行库首次只读查询返回空数组。

## 跨模型审查与有界自愈

要让另一个模型审查受测代码，将审查节点的 `role` 设为 `review`，`needs` 指向集成节点。下例由 Codex 开发、集成器测试、Claude 审查。`agy-cli` 和支持审查角色的 MCP 宿主也可承担审查。

```json
{
  "auto_heal": {
    "max_revisions": 2,
    "max_tokens": 120000,
    "on_check_failure": true,
    "on_review_reject": true,
    "min_severity": "major"
  },
  "nodes": [
    {"id":"backend","agent":"codex","instruction":"实现用户需求"},
    {"id":"test","agent":"integrator","needs":["backend"],"instruction":"验证候选","checks":[{"name":"Rust tests","command":["cargo","test","--locked","--offline"]}]},
    {"id":"audit","agent":"claude","role":"review","needs":["test"],"instruction":"对照用户需求检查实现，指出具体缺陷"}
  ]
}
```

Qiao 在领取时组装审查材料，包含原始需求、上游开发任务编号和节点名、相对固定基线的统一差异，以及可用的集成检查日志尾部。导出策略先过滤路径、脱敏完整文件，再截断展示内容。整份材料取 128 KiB 与服务上下文上限中的较小值，每份日志最多 8 KiB。集成前有相互冲突的候选时，材料分别列出各自的差异。

日志按任务和尝试编号读取。旧版运行缺少尝试标识时，Qiao 会核对项目、提交、工作树登记和私有集成记录。日志核验失败时，材料中会标明日志不可用。

原生审查在冻结提交的独立工作树中运行。Codex 使用 `read-only`，Claude 仅开放 `Read,Glob,Grep`，AGY CLI 使用 `plan` 并禁止写文件和运行命令。Qiao 在调用前后核对 HEAD 和工作树。MCP 宿主用 `claim_task` 接收材料，用 `complete_task` 的 `result` 字符串提交判定。

### 判定格式

`ReviewVerdict` 接受原始 JSON 或单个 Markdown JSON 代码块。`verdict` 可取 `approve` 或 `changes_requested`。`summary` 和 `findings` 必填。每项发现包含 `critical`、`major`、`minor` 三选一的 `severity`、仓库相对路径 `file`、从 1 开始的 `line` 和 `comment`。`target_node` 可省略。无发现时使用空数组。

```json
{"verdict":"changes_requested","summary":"空输入会使服务退出","findings":[{"severity":"major","file":"src/input.rs","line":42,"target_node":"backend","comment":"处理空输入并补上回归测试"}]}
```

### 返工与停止条件

- `auto_heal` 是可选管线字段，也接受 `heal_budget`。`max_revisions` 可取 0 到 5，默认 0 表示关闭。两个触发开关默认关闭。`min_severity` 默认 `major`。
- 检查命令退出失败或超时时，`on_check_failure` 使用错误摘要和脱敏日志尾部，要求直接上游的开发任务返工。合并冲突走原有的 `resolve_conflict` 或 `continue_integration` 流程。解决冲突后执行的检查可以触发返工。
- `on_review_reject` 在收到 `changes_requested` 且至少一项发现达到门槛时触发。反馈按 `target_node` 发给该审查的上游开发节点。省略目标的发现发给所有上游开发节点。无法对应上游节点的名字保留在判定中，供操作者处理。
- 同一轮涉及多个开发节点时只扣一轮。每个目标收到 `[Auto-Heal Round K/N]` 反馈。返工、受影响任务重新排队、账本与 `auto_healed` 事件在同一事务中提交。驱动重启会接续尚未处理的当前尝试。
- `max_tokens` 统计整次运行各尝试上报的输入与输出 token，缓存输入已计入。驱动在启动下一轮前检查上限，已经启动的尝试可继续完成。轮数或 token 达到上限且再次需要返工时，记录一次 `auto_heal_budget_exhausted`。配置了 token 上限且缺少完整用量时，驱动也会停下并给出 `usage_unknown`。此后可人工 `revise` 并重新执行检查与审查。
- `snapshot.review_gate_passed` 和已完成 Git 任务的 `review.review_gate_passed` 表示所有审查节点的当前尝试是否均已同意。没有审查节点时为 `true`。即使发现低于自动返工门槛，`changes_requested` 也会阻止批准。返工后需要新的判定。

```sh
qiao --db "$DB" review-verdicts
qiao --db "$DB" heal-status
```

只读 IPC 请求为 `{"op":"review_verdicts"}` 和 `{"op":"heal_status"}`。前者按 `task_id`、`attempt` 返回完整判定和 `created_at`。后者返回 `policy`、`rounds_used`、`tokens_used`、`usage_complete`、`budget_exhausted`、`exhausted_reason` 和 `ledger`。账本每个目标一行，含轮次、触发任务及尝试、`trigger_kind`（`check_failure` 或 `review_reject`）、目标任务、新尝试编号、该轮启动时的用量、反馈和时间。旧库可直接只读查询，缺少记录时相应数组为空。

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

## 行内评论与批量返工

`diff_attribution` 读取基线与集成提交之间的差异，结合编码任务的提交、上游依赖、逐行 Git blame 以及每个编码提交到集成结果的行号变化。路径是相对仓库根的原始名称。文件的 `owners` 元素含 `task_id`、`node_slug`、`agent`、`attempt`。每个 `hunks` 元素含 `new_start`、`new_count`、`attributed_task_id`、`attributed_agent`、`ambiguous`。归属变化时拆分行段。两边独立写出相同内容、或合并时才出现的行，都可能需要人工指定负责人。二进制或仅模式变化的文件可以只有文件级记录。

评论用新侧行号，`line_start` 和 `line_end` 均从 1 开始，包含两端。纯删除保留 Git 的 `new_count:0` 和删除锚点，评论行号取 `max(1,new_start)`。跨负责人、包含未改动行或归属不明的范围需要 `override_task_id`。覆盖目标须为该集成的上游编码任务，范围须与差异相交。所有评论先校验，然后在一个事务中重开受影响任务并使旧集成失效。任何一项失败都会回滚整批。后台运行可用 `resume` 继续。

```json
{"op":"diff_attribution","task":3}
{"op":"revise_comments","integration_task":3,"comments":[{"file":"src/login.rs","line_start":12,"line_end":14,"body":"请覆盖空令牌的分支","override_task_id":1}]}
```

CLI 为 `qiao --db "$DB" diff-attribution 3` 和 `qiao --db "$DB" revise-comments 3 --file comments.json`。文件内容就是上例中的评论数组。可加 `--model` 或 `--effort`，省略时沿用各任务的已有选择。

## 视觉快照与运行时预览

`start` 的这三个可选字段也可写入项目或用户 TOML 配置。CLI 的 `start`、`drive`、`integrate` 接受 `--snapshot-command`、`--snapshot-dir` 和 `--preview-command`，两个命令行参数各接收一个 JSON argv 数组字符串。

```json
{"op":"start","work_dir":"/work/run/trees","check":["make","test"],"snapshot_command":["./ci/screens","{out_dir}"],"snapshot_dir":"{out_dir}","preview_command":["./ci/runtime-smoke"]}
{"op":"preview_artifacts","task":3,"attempt":1}
```

`preview_command` 是在候选工作树运行并返回退出码的一次性检查。非零退出、超时或快照采集错误均使本次验证失败。快照命令在基线和候选各自的临时工作树运行，继承集成超时和配置的工作树准备步骤。命令参数中的 `{out_dir}` 和环境变量 `QIAO_SNAPSHOT_DIR` 都指向实际输出目录。默认使用私有的临时输出目录。相对 `snapshot_dir` 位于快照工作树内，也可写成 `{out_dir}/子目录`。

基线缓存按项目、基线提交、快照命令和输出设置隔离，完整生成后才可复用。每次均重新生成候选图像。两侧合计最多 32 张 PNG、SVG、JPG/JPEG，每个文件最大 16 MiB。采集拒绝符号链接、硬链接及非常规图像文件。图像按相对名称配对，复制到运行的私有 `<数据库>.driver/visual/`。对相同名称按文件字节比较。每项返回以下字段。

| 字段 | 含义 |
| --- | --- |
| `name`、`status`、`changed` | 状态为 `added`、`removed`、`changed` 或 `unchanged`。前三种的 `changed` 为 true。 |
| `baseline_path`、`candidate_path` | 私有副本的绝对路径，缺少的一侧为 null。 |
| `baseline_sha256`、`candidate_sha256` | 文件字节的 SHA-256 十六进制，缺少的一侧为 null。读取副本时校验摘要。 |
| `baseline_width`、`baseline_height`、`candidate_width`、`candidate_height` | 可从 PNG 或 JPEG 头读取的像素尺寸，其余为 null。 |

CLI 为 `qiao --db "$DB" preview-artifacts 3 --attempt 1`。旧运行可直接只读查询，缺少视觉表时返回空数组。

## 基线前进后的重验与 PR 交付

先读 `delivery_status`。`current_head` 是绑定目标分支的提交，`head_diverged` 比较它与运行基线是否相同。`behind_commits` 统计基线至该分支新增的提交。`can_fast_forward` 表示当前分支和提交满足既有 ff-only 策略的引用条件。真正批准还要求 `worktree_clean` 为 true。

```sh
qiao --db "$DB" delivery-status --project "$PROJECT" --task 3
qiao --db "$DB" rebase-verify --project "$PROJECT" --task 3 --expect "$OLD_COMMIT" --review-revision "$OLD_REV"
qiao --db "$DB" review 3
qiao --db "$DB" approve --project "$PROJECT" --task 3 --expect "$NEW_COMMIT" --review-revision "$NEW_REV" --mode ff-only
```

`rebase_verify` 默认选取绑定分支当前检出的 HEAD，可用 `onto`（CLI 为 `--onto`）指定 Git 引用。在全新分离工作树上将原基线到受测候选的完整差异重放为一个提交，其唯一父提交是所选 HEAD。原合并中的冲突处理也包括在差异中。重验使用原尝试保存的检查、准备步骤、超时和视觉配置。冲突会返回路径。冲突、检查失败、审核版本过期或重验期间目标移动，均保留已有审核。原仓库的文件、索引与分支只在后续显式批准时才可能更新。

成功后，新的基线、集成尝试、证据和审核版本同时生效。旧尝试按原编号查询。开发节点保留原编码基线，后续要求其返工时恢复这条基线，再次集成后可重新执行重验。旧版成功尝试可从已绑定日志及保存的检查计划恢复；无法确认命令时会报错。

```sh
qiao --db "$DB" pr-draft --project "$PROJECT" --task 3 --title "Login preview"
qiao --db "$DB" create-pr --project "$PROJECT" --task 3 --expect "$COMMIT" --review-revision "$REV" --target-branch review/login --base-branch main --dry-run
```

`pr_draft` 汇总需求、DAG 和各节点最后一次请求的模型与推理档位、尝试数、受测提交、审核版本、检查 argv、完整日志摘要、视觉摘要及各 Agent 的已报 token 用量。正文含按任务和尝试读取证据的本地命令。缺失计数显示为未上报。

`create_pr` 默认只预览。只有 `push:true`（CLI 为 `--push`）才会通过既有 `branch` 模式批准到本地目标分支，将指定提交推到 `origin`，并调用 `gh pr create --draft`。即使同时传入 `push:true`，`dry_run:true` 仍只预览。`base_branch` 默认使用绑定项目的分支短名，`commands` 保留参数边界，`body` 是提供给 `gh --body-file -` 的标准输入。网络操作在本地分支交付后执行。创建失败时，`recovery_command` 给出查询既有 PR 的参数；只有同仓库、同分支、同提交且标题和证据正文完全匹配的开放 PR 才会作为成功回执。

## 桌面自动接单

完整的[接入和验收步骤](desktop-agents.md)也适用于 Windows 客户端。桌面角色 `agy-app`、`codex-app`、`claude-app` 的执行器在本机运行，模型和工具权限由宿主管理。不能为此类节点指定 CLI 模型、推理深度或远端机器。旧版 `agy` 仍通过运行库 MCP 在原聊天领取。桌面队列使用独立的 `qiao_desktop` 服务。

```json
{"op":"submit_auto","project":"/Users/me/Desktop/site","request":"改进窄屏阅读体验","planner":"agy-app"}
```

`planner` 接受 `agy-cli`（默认）或一个桌面角色。它同时控制自动模板的规划和汇报，显式的 `dispatch.agents` 可覆盖执行池。命令行对应 `run --auto --planner agy-app` 或 `submit-auto --planner agy-app`。使用 `run --template agy-app` 可运行[编码、集成和浏览器验收模板](../examples/agy-app.json)。桌面的 `code` 和 `report` 节点支持布尔字段 `require_browser`、`require_computer_use`，默认均为 false。

| 接口 | 用途 |
| --- | --- |
| `qiao app --host agy projects` | 只读列出本地项目和已有绑定的 `project_ids`，过滤宿主管理的服务项目。传入 `--with-names` 时同时返回按 ID 索引的 `project_names`。不返回项目目录或权限。 |
| `qiao app --host agy\|codex\|claude status` | `sidecar` 表示 AGY 通知进程在线，`mcp` 表示 MCP 已握手，`waiting` 表示正在等候本机任务，`events` 表示本地事件源运行中。`ready` 只反映接单进程状态。 |
| `qiao app --host HOST setup` | 默认仅预览。`--write` 写入，AGY 需要 `--project-id ID`。`--remove` 仅移除匹配的条目。`--config-dir` 可隔离配置。 |
| `qiao app --host agy access --project-id ID` | 使用原项目 ID 检查独占的接单项目。返回 `configured`、`partial`、`blocked`、`preview`、`changed` 和两项 `rules`。只检查项目内的精确授权及冲突，不推断全局策略。单独确认后可选 `--grant` 或 `--revoke`，只增删领取和回传这两项授权。`--config-dir` 用于隔离配置。Windows 本地请求为 `{"op":"app_access","project_id":"…"}`，`grant` 和 `revoke` 默认均为 false。 |
| `qiao app --host HOST probe [--browser]` | 在宿主创建真实测试任务，默认 300 秒超时。 |
| `qiao app --host HOST mcp` | stdio，按宿主隔离，只提供下述接单工具。AGY 另由宿主启动 `app --host agy sidecar`，Codex 可接[事件服务](../plugins/qiao-events/README.md)，Claude Code 可加 `--channel`。 |

通知只携带本机票据。非 AGY 的轮询连接可调用 `wait_for_job({wait_seconds,notice_id?})`，等待 0 到 30 秒，返回 `{ticket}`，空闲时为 null。Codex 事件给出的 `notice_id` 仅匹配对应任务。AGY 和 Claude Channel 的通知直接带票据，不提供轮询工具。

1. `claim_job({ticket})` 原子领取，返回 `{ticket,token,task,deadline_ms,scope,delivery}`。任务包含 `cwd`、`instruction`、`edit`、`require_browser`、`require_computer_use`。禁止将凭据复制到日志、回答和项目文件中。
2. `job_status({ticket,token})` 查询本次领取是否仍有效。原派发进程结束、超时或取消会使未完成的凭据失效。
3. `finish_job({ticket,token,result,failed?,browser_evidence?,computer_evidence?})` 交回非空结果。成功必须带齐任务指定的证据。每项证据最多 16 KiB，正文与证据总量须小于 1 MiB 并留出格式开销。遇到阻碍应设 `failed=true`。相同交付可幂等重试，冲突结果会拒绝。

Windows 的 `qiao.exe desktop` 每个进程只接收一行 JSON。调用方在运行期间保持 stdin 打开，关闭即取消等待。进度行 `activity.kind` 为 `desktop`，`detail` 是面向用户的领取、断线和交付状态。库存 `inventory` 新增 `desktop_agents`。可用 `{"op":"app_projects"}` 只读查询 AGY 的项目 ID，增加 `"with_names":true` 可同时取得本地项目名。写入和移除使用 `app_setup`，参数为 `agent`、布尔 `remove` 和可选 `project_id`。测试使用 `app_probe`，参数为 `agent` 和布尔 `browser`。桌面 `agent` 请求须提供稳定的 `thread_key`，不能传非空 `model`。Windows 窗口验收由 WPF 创建临时窗口，并使用带 `require_computer_use` 的 `agent` 请求。

## 配置宿主与诊断

CLI 和 IPC 均接受 `agy`、`claude-desktop`、`cursor` 和 `codex` 四种宿主名。使用 `qiao setup <宿主> --library <Runs绝对路径>` 可生成宿主配置并验证 MCP 握手。`--agent <角色>` 可覆盖默认角色。省略 `--library` 时，macOS 使用 `~/Library/Application Support/Qiao/Runs`。

| 命令 | 结果 |
| --- | --- |
| `qiao setup cursor --library "$RUNS" --dry-run` | 在临时运行库校验工具，返回预览的 `config`、`config_path`、`library` 和 `smoke.tools`。 |
| `qiao setup cursor --library "$RUNS" --write` | 在选定的私有运行库握手后合并宿主配置，成功时 `written` 为 true。默认调用也在选定库握手，仅 `--write` 写入宿主配置。 |
| `qiao setup cursor --library "$RUNS" --remove` | 移除 Cursor 配置中的 Qiao 条目，保留其他服务器。可重复执行。`--remove` 与 `--write`、`--dry-run`、`--agent` 互斥。 |
| `qiao agents --library "$RUNS"` | 与 `agent_environment` 返回同一结构。可加 `--check-auth` 检查 Codex 和 Claude 登录，仅返回状态。可加全局 `--db` 纳入指定数据库的在线会话。 |
| `qiao doctor --library "$RUNS" --check-auth` | 返回 `tools`、`runs` 和上述 `worker_proxy` 诊断。`tools[]` 分别给出 Codex、Claude、AGY CLI（`agy-cli`）、Git、AGY 的 `id`、`executable`、`desktop_app`、`auth`。可省略的 `--check-auth` 启用本机 CLI 登录探测。`runs` 报告路径、状态及预期权限 `0700`。 |

`agents[]` 按 `native`、`mcp_host` 和 `discovery_only` 排列。每项包含 `id`、`kind`、`executable`、`executable_source`、`cli_version`、`desktop_app`、`desktop_version`、`auth`、`min_version`、`version_supported`、`mcp_host`、`mcp_setup` 和 `sessions`。只有检测到 AGY CLI 版本低于 `1.5.18` 时，`version_supported` 才为 false。MCP 宿主的 `mcp_setup` 给出配置路径、是否已配置、实际命令和角色、运行库匹配情况及读取错误。会话按默认或已配置的角色匹配，按会话 ID 去重。其他工具的 `mcp_setup` 为 `null`，`sessions` 为空数组。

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
| `id`、`adapter` | 角色名与内置接入方式。`codex`、`claude` 和 `agy-cli` 为 `native`，`agy-app`、`codex-app` 和 `claude-app` 为 `desktop_app`，原聊天 `agy` 和自定义外部角色为 `mcp`，Aider 为 `discovery_only`，集成节点为 `builtin` |
| `executable`、`desktop_app` | 找到的本机 CLI 路径与 macOS 应用路径。各字段独立，缺失时为 `null`。非标准路径的 AGY CLI 可用 `QIAO_AGY_BIN` 指定 |
| `tasks` | 选中运行分给此角色的任务编号和持久化状态，例如 `{"id":4,"status":"claimed"}`。领取状态在执行者意外断开后也会保留 |
| `sessions` | 完成握手且连接仍存活的 MCP 宿主。托管运行还包含其所在运行库的在线宿主。`scope` 为 `run` 或 `library`。宿主名来自客户端自身。会话列表、执行器状态和任务记录各有独立的观测时间 |

使用 `qiao sessions --library <Runs>` 或 `qiao inventory --library <Runs>` 可汇总整个库的在线连接。同一库连接只计一次。

## 查看运行库

执行 `qiao project-runs --library <运行库目录>`，或发送 IPC 请求 `{"op":"project_runs","library":"<运行库目录>"}`，可一次列出库中所有项目及未绑定项目的运行。查询只读，查找库目录及一级运行子目录中的 `.sqlite`、`.sqlite3` 和 `.db`。传入 CLI 参数 `--project <Git 项目>` 或 IPC 字段 `project` 时，只返回该项目的运行。省略 `library` 时，先读取配置中的 `library` 或 `default_work_dir`，再回退到默认运行库。仅在传入项目时加载项目配置。

扫描以 SQLite 只读模式打开候选数据库。对于启用 WAL 日志模式的库，SQLite 可能在旁边创建 `-wal` 和 `-shm` 辅助文件。各窗口对具体运行的操作仍使用各自的 `--db … api` 连接。

顶层 `project` 是筛选所用的项目根目录，全库查询时为 `null`。每条运行的 `project` 是提交时记录的 Git 根目录，未绑定运行的 `project`、`base` 和 `branch` 均为 `null`。`unbound` 统计未绑定运行。`other_projects` 统计因项目不同被过滤的运行，全库查询时为 0。`skipped` 统计无法读取的条目。一次最多枚举 4096 个目录项、检查 128 个候选库。`truncated` 为 true 时可选更小的目录查询。

`runs` 按最新活动时间 `latest_activity` 倒序排列，同一时间按数据库路径排序。`created_at` 与 `latest_activity` 使用 UTC，旧库中未知时间为 `null`。`request_summary` 是脱敏后最多 160 个字符的请求摘要，`approved` 表示是否已有最终批准回执。每条含数据库路径 `database`、Git 基线 `base`、分支 `branch`、运行状态 `status`、各状态任务数 `task_counts`、后台状态 `driver_state`、在线 MCP 会话数 `live_sessions` 以及与 `usage` 接口同格式的用量。后三项各自采样，暂时无法读取的项返回 `null`。

## 会话胶囊与项目守则

`submit` 可在请求或 `pipeline` 内传入一个 `context_capsule`。两处同时提供会报错。`submit_auto` 接受相同的请求字段。文件形式使用 `qiao --db "$DB" pipeline --file flow.json --capsule handoff.json --project "$PROJECT" "需求"`。

```json
{
  "source_agent": "codex",
  "source_session_id": "session-17",
  "source_title": "解析器回归",
  "distilled_summary": "已复现空行导致读取提前结束。",
  "decisions": ["继续兼容旧格式"],
  "constraints": ["保持输出顺序"],
  "referenced_files": ["src/parser.rs"],
  "open_questions": ["空输入应该返回什么？"]
}
```

四个列表可省略，默认是空列表。胶囊文件及胶囊紧凑 JSON 最大 64 KiB。写库前对全部文本脱敏，并再次检查大小。无前置依赖的节点会收到 `Context Capsule` 段。已保存模板也只含脱敏副本。`{"op":"context_capsule"}` 直接返回上面的对象。

项目管线提交时读取 Git 项目根目录下的 `.qiao/playbook.md`。这是最多 32 KiB 的 UTF-8 普通文件。`.qiao` 目录和文件都按持有的目录句柄打开，拒绝符号链接。缺失文件时照常提交，文件类型、大小或编码无效时返回错误。脱敏守则进入所有初始任务和动态派工任务的 `Project Playbook` 段。提交请求或模板的 `disable_playbook:true`、CLI 的 `--disable-playbook` 均可关闭自动读取。

```sh
qiao playbook show --project "$PROJECT"
qiao playbook distill --project "$PROJECT" --library "$RUNS"
qiao playbook distill --project "$PROJECT" --library "$RUNS" --write
```

CLI 输出 Markdown。`playbook_distill` 的 IPC 结果包含 `path`、`markdown`、`candidates`、`omitted_candidates`、`scanned_runs`、`skipped`、`truncated` 和 `written`。候选来自有返工事件的反馈、失败集成检查的诊断、胶囊约束、有效硬约束和模板中明确要求遵守的规则。至少两个匹配运行出现同一规则才会推荐，忽略大小写、标点和空白差异。拟议文本保留已有守则，按出现频率追加缺失条目。超出 32 KiB 预算的候选数计入 `omitted_candidates`。显式写入会原子替换文件。运行库沿用 `project_runs` 的目录深度、文件类型、项目身份和数量上限。

## 时间线、ROI 与离线归档

```sh
qiao --db "$DB" timeline
qiao analytics --project "$PROJECT" --library "$RUNS"
qiao --db "$DB" export-bundle --out review.qiaorun
qiao inspect-bundle review.qiaorun
```

`timeline` 返回 `run_started_at`、`run_ended_at`、`total_duration_ms`、`critical_path_task_ids`、`bottleneck_task_id` 和 `spans`。每个 span 包含 `task_id,node_slug,agent,attempt,model,reasoning_effort,status,queued_at,started_at,ended_at,wait_ms,active_ms,input_tokens,output_tokens,activity_count`。时间为 UTC，每项尝试单独计量。排队至领取为等待时间，领取至结束为工作时间。进行中的运行保持 `run_ended_at:null`，时长截至最近的已记录事件或活动。没有时间证据时对应时间为 `null`，无法计算的时长为零。迁移时写入的状态快照不作领取或完成时间。用量缺失为 `null`，工作量计数来自保留的活动记录。

关键路径沿 DAG 依赖累加每个任务各次尝试的工作时间。分支并行时选耗时最大的链，耗时相同时优先较长路径，再以任务编号稳定排序。瓶颈为累计工作时间最大的单个任务，并列取较小编号，没有可测工作时间时为 `null`。

`analytics.summary` 含 `total_runs,approved_runs,failed_runs,total_revisions`。每条 `groups` 记录以 `agent,model,reasoning_effort` 区分，模型和深度均可为 `null`。优先使用记录的执行者与选中模型，再使用该尝试的请求值。各指标如下。

| 字段 | 口径 |
| --- | --- |
| `attempts,completed_attempts,failed_attempts` | 所有尝试数、完成数、失败数。失败数包括放弃和租约到期。仅等待依赖的任务可计入总数 |
| `first_pass_rate` | 该组已完成或失败的首次尝试中，首次即完成且无需再次尝试的比例。无样本时为 0 |
| `avg_revisions_per_task` | 归属于该组的正式返工请求数除以该组涉及的不同任务数。一次返工只归属于被审查的尝试 |
| `median_active_ms` | 有起止时间的尝试的工作时长中位数，偶数样本取中间两项的整数均值。无样本时为 0 |
| `total_input_tokens,total_output_tokens,cache_read_tokens` | 每次尝试取已持久化的累计用量，各字段分别求和。缺失字段对合计贡献为 0 |
| `approved_runs` | 有最终批准回执且含该组的不同运行数，每次运行在同一组只计一次 |

`analytics` 同时返回 `project,library,skipped,truncated`。若扫描跳过文件或触及上限，汇总反映成功读取的范围。

`.qiaorun` 是 UTF-8 JSON 信封，包含 `format:"qiaorun.v1"`、`sha256` 和 `payload`。摘要采用 payload 递归按对象键排序、紧凑序列化后的 UTF-8 字节。它用于检验内容完整性。payload 包含 `metadata,snapshot,timeline,usage,events,reviews,approval`。每项审查关联任务和尝试，保留能验证的 Git 差异和检查日志摘录。文件内容先整份脱敏再生成差异，遵循内置和运行级拒绝路径。归档保留导出器生成的完整差异。日志校验所属尝试或历史集成凭证后整份脱敏，再截取最多 64 KiB。`log_truncated` 标明日志截断，`omitted_files` 记录差异中省略的文件数，`unavailable` 列出无法取得的审查材料。回放保留数字用量，并清理凭据、领取令牌和自由文本中的裸 64 位十六进制值。

导出只创建新文件，最大 64 MiB。`inspect_bundle` 校验格式、SHA-256 摘要、回放字段和脱敏状态，成功时返回整个信封。检查不需要原数据库、Git 仓库或工作树，也不会启动执行器。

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

每次运行最多一个派单节点，至少有一个直接后继。任务数从 1 到模板的 `max_tasks`，固定节点与预留名额合计最多 64 个。直接连接集成节点时，每个允许的服务都须具备编码能力。发布计划时，每项任务的角色都须能交付 Git 候选。提交时绑定 Git 仓库后，外部 MCP 编码可使用 `{"agent":"agy","role":"code","instruction":"实现功能"}`。可自动检测测试，也可由启动者指定命令。生成的工作节点收到原始需求、共享摘要和分给自己的指令。规划结果与整批任务同时保存；工具拒绝格式或角色时，原凭据仍可用于修正提交。断线后用相同凭据重发完全相同的结果，只会生成一批任务。

前端收到新的 `task_created` 事件后重新读取 `snapshot`，用其中的 `edges` 更新画布。原来的后继现在同时等待规划节点和所有新任务。批准集成提交、退回单个编码节点和恢复连接沿用现有操作。

本地控制协议仍是 v1，数据库格式为 v5。新版可以只读打开旧数据库，首次写入时会迁移并保留原领取凭据。旧尝试缺失的选模信息按未知处理。使用动态派单、模型选择或新交付模式时应使用新版执行器。

## 并发、自动重试和外部通知

`qiao start --work-dir <dir> --concurrency 3` 和 `qiao drive --work-dir <dir> --concurrency 3` 指定整个运行的本地并发上限，包含集成检查。默认值为 2。每个编码任务使用自己的 worktree，同一个 Agent 可以同时处理多个任务。MCP 领取使用独立名额。后台 `resume` 沿用保存的上限。

可在管线或单个节点设置 `retry_policy`。节点配置覆盖整份管线配置，动态工作节点继承管线配置。以下配置允许一次原生任务自动重试，等待 5 秒后改用指定模型。

```json
{"retry_policy":{"max_retries":1,"backoff_secs":5,"retry_on":["rate_limit","timeout","transient_network"],"fallback_models":["provider/backup"]}}
```

`max_retries` 只计算此任务的自动重试次数。默认对限流和临时网络错误重试最多 5 次，基础等待时间为 5 秒。显式设置 `max_retries = 0` 可关闭自动重试。`retry_on` 决定可重试类别，每次重试按序选择备用模型，列表用完后继承最近选择。

基础等待按尝试次数翻倍，倍数最多为 64，延迟上限为 300 秒或配置的基础等待时间，取较大值。提供方给出更晚的恢复时间时，执行器会等到该时间。支持本地钟点、相对时长、秒数形式的 `Retry-After` 和带时区的 ISO 时间。本地钟点已过或与当前钟点相同时，按次日处理；钟点后额外留出 15 秒。提供方提示的等待时长默认最多 6 小时，可用 `QIAO_MAX_AUTO_RETRY_DELAY_SECS` 调整。

同一运行中，同一 Agent 的排队任务共用限流冷却。后台执行器会继续等待。冷却结束后，同一队列的任务依次多等 2 秒，最多错开 20 秒。基础等待不超过 1 秒且没有提供方提示时省略错峰。不同 Agent 可继续占用空出的名额。操作者手动重试失败任务时，仅这次尝试跳过现有的共享冷却。遇到临时故障时，若编码工作树仍处于此次尝试的初始提交且内容完全未改动，执行器会清理该工作树。失败详情保留在 `attempts`。

`snapshot` 可返回 `next_retry_at_ms`（下一次符合依赖条件的唤醒时间）和 `agent_cooldowns`（每项含 `agent`、`ready_at_ms`、`error_class` 和可选 `reason`）。`snapshot.tasks[]` 和 `status` 可在排队任务上返回以下字段。所有时间均为 Unix 纪元毫秒。没有等待时省略这些字段和空冷却列表；旧版数据库可直接只读查询。

| 字段 | 含义 |
| --- | --- |
| `retry_after_ms` | 该任务最早可再次调度的时间，已计入自身重试、共享冷却和错开启动的等待。 |
| `retry_error_class`、`retry_reason` | 当前等待的错误类别及可用的提供方诊断。 |
| `auto_retries_used`、`auto_retries_max` | 此任务已安排的自动重试次数及策略上限。仅受其他任务冷却影响时，已用次数可以为 0。 |

涉及 Magpie 的模型查询先读取 `magpie models <agent> --json`，兼容旧版针对该 Agent 的文本目录。成功结果按可执行文件和 Agent 在当前进程缓存 30 秒。

可在启动执行器时设置 `QIAO_ON_EXTERNAL_READY` 为可执行文件路径或 shell 命令。执行器观察到进入就绪状态的 MCP 尝试时传入 `QIAO_DB`（绝对路径）、`QIAO_TASK_ID`、`QIAO_AGENT` 和 `QIAO_ATTEMPT`。通知独立运行，限时 5 秒，退出状态不影响任务。新启动的执行器会通知当时已经就绪的尝试。

命令行对应操作为 `qiao guidance <task> "<text>"`、`qiao cancel-task <task>`、`qiao retry <task> --feedback "<text>"` 和 `qiao reclaim <task> --keep-worktree`。可在回收时加 `--expected-attempt <n>`，防止误替换别的会话刚领到的凭据。

## 并行冲突雷达

运行 `qiao --db "$DB" collisions`，或向 v1 IPC 发送请求对象 `{"op":"collisions"}`。雷达读取 Git 和任务图，支持在执行器运行时轮询。示例结果如下。

```json
{
  "checked_at": "2026-12-02T09:40:00Z",
  "parallel_tasks": [3, 4, 7],
  "unreadable_tasks": [7],
  "overlaps": [{
    "path": "src/main.rs",
    "severity": "high",
    "tasks": [
      {"task_id": 3, "attempt": 1, "agent": "codex", "status": "completed", "touch": "committed"},
      {"task_id": 4, "attempt": 2, "agent": "claude", "status": "claimed", "touch": "dirty"}
    ]
  }]
}
```

`parallel_tasks` 收录至少有一个独立编码同伴的任务。通过任意中间节点相依的两个任务不会彼此触发警报。已完成任务使用运行基线与固定候选提交计算路径。已领取任务和保留了原生进程工作目录的任务还可提供现场 Git 状态。`dirty` 表示本地暂存、未暂存或未跟踪的文件，`both` 表示已有提交的路径上又有本地编辑。至少两个互相独立的任务在同一路径上有提交或已跟踪编辑时，级别为 `high`。其余重叠为 `warning`。读取某个目录或提交失败时，`unreadable_tasks` 标出证据缺失的任务，其余可读路径仍会返回。`checked_at` 为 RFC 3339 时间，工作进程可以在检查期间继续编辑文件。

## 活体纠偏、中途接管与人工补丁

```sh
qiao --db "$DB" steer 4 --expected-attempt 1 --mode current_turn "请保留原有接口"
qiao --db "$DB" guidance 4
qiao --db "$DB" takeover 4 --to claude --expected-attempt 1 --preserve-worktree --reason "继续完成测试"
qiao --db "$DB" resume
```

`steer` 的默认模式 `next_turn` 把指导交给下一次领取。正在尝试第 1 次的任务会在第 2 次领取时收到它。对尚在队列中的第 1 次尝试，两种模式均随第 1 次领取投递。`current_turn` 将补充指导交给正在执行的编码宿主。缺少在线通道时会留给下一次尝试。`--invalidate-in-flight` 提升输入版本，旧凭据无法再交付成功结果，本机监督进程会停止旧尝试。通过 `retry` 或 `takeover` 后，新尝试收到这条指导。

`guidance` 每条记录含 `guidance_id`、`task_id`、`actor`、`content`、`effect_mode`、`target_attempt`、`created_at_ms`、`status`、`delivery_attempt`、`delivered_at_ms` 和 `acked_at_ms`。持久指导的目标尝试可为 null，投递状态取最近一次领取。`effect_mode` 的存储值分别为 `next_attempt`、`supplement_in_flight` 和 `hard_constraint`。时间戳为 Unix 毫秒，尚未发生的投递或确认时间为 null。

- `pending` 表示等待投递。`steer.outcome` 表示路由结果，实际确认时间以 `guidance` 查询为准。
- `delivered` 表示指导已进入领取快照、原生工作树 Git 管理目录的私有 `qiao-guidance.md` 文件，或 MCP 的状态回复。运行中的原生宿主原子替换该文件，提示词中会给出路径。
- `acked` 表示宿主已接收提示词，或 MCP 编码客户端已确认这条指导。MCP 的 `code_status` 会重复返回 `pending_guidance: [{guidance_id,content}]`。客户端可在下一次查询用 `ack_guidance: [编号]` 确认已收到的项目。只有对应领取凭据可以确认，模型是否已执行指导要看实际改动。

`takeover` 接受 `codex`、`claude`、`agy-cli` 以及本次运行已授权编码的 MCP 服务。运行必须仍可修改，尝试编号必须匹配。已排队、已领取或失败的编码任务均可接管。模型和推理深度随目标服务校验，跨服务接管可显式通过 `--model` 和 `--effort` 指定新选择。接管记录会出现在 `attempts` 的新尝试下，含 `takeover.from_agent`、`to_agent`、`reason` 及交接提交和摘要。

原生工作进程仍在运行时，普通接管会返回错误。`--force-stop` 请求本机监督进程终止进程组，等任务锁释放后再检查进程树。如果原组长仍在，后端核对其 PID、进程创建标识和进程组，再终止该组。如果组长已退出，后端逐个核对仍存活的后代，只向身份匹配的进程发送终止信号。后端最多复查 3 秒。仍有进程存活或归属无法确认时，接管会返回错误并保留原尝试。对于外部 MCP 宿主，接管撤销旧任务凭据，新宿主从独立工作树继续。

`--preserve-worktree` 从旧工作树的当前文件内容生成私有 Git 提交，包含已提交改动、暂存与未暂存改动、未跟踪且未忽略的文件。旧工作树保留自己的 HEAD 和暂存区。新尝试从返回的提交开始，接管本身不会改动项目主分支。暂存与工作文件内容不同时，交接使用工作文件的内容。若工作区撤销了已有提交中的改动，交接提交保留该提交作为父提交，新尝试看到撤销后的内容。

`qiao --db "$DB" human-patch 4 --expected-attempt 2 --summary "修正边界条件"` 提交操作者在第 2 次尝试工作树中的改动。任务必须已领取或失败，工作树须属于该任务，且相对于固定输入有实际改动。任何存活的原生工作进程、未解决的合并或过期尝试编号都会使操作失败。成功后运行 `resume` 执行下游检查，用集成任务的 `review` 读取受测提交和版本，再调用 `approve`。事件流分别发出 `guidance_injected`、`task_taken_over`、`human_patched`，可据此刷新对应任务。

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

## Wave 6 工作节点与放置策略

管线可设置 `"worker_pool":"auto"` 或 `"local_only"`。缺省值为 `local_only`。节点可设置 `runs_on` 和 `redispatch_policy`。下例仅允许这个节点使用符合条件的 Linux 工作机。其他没有选择器的节点仍在主机执行。

```json
{
  "nodes": [{
    "id": "gpu-review", "agent": "codex", "role": "review",
    "instruction": "Review the CUDA build.",
    "runs_on": {"os":"linux","arch":"x86_64","labels":["gpu=cuda","docker"]},
    "redispatch_policy": "require_verified_stop"
  }]
}
```

`runs_on` 的 `os` 可为 `macos`、`linux` 或 `windows`，`arch` 可为 `aarch64` 或 `x86_64`。`node` 指向配对返回的稳定节点 ID，本机使用 `local`。每项约束都必须满足。最多 32 个标签，每个标签为 1–64 个小写 ASCII 字母、数字或 `._=/-`。一个非空选择器只为对应任务开放远端。空选择器沿用池策略。调度跳过离线、冷却中和满载节点，优先选择已用槽位比例最低的节点。无约束且负载相等时优先本机。

已提交的放置条件保存在运行库的 `qiao_node_placements` 中，旧库只读打开时采用缺省策略。IPC `{"op":"hub_route","task":1}` 根据该运行的任务、节点工具、放置条件和当前容量返回 `{"node":{...}}` 或 `{"node":null}`。查询本身不预留槽位。集成器在控制主机生成权威合并提交。

### 配对、轮换和节点清单

```sh
qiao hub init
qiao hub start --bind 0.0.0.0:7443 --advertise-mdns --background
qiao hub status
# 方式 A：零命令局域网发现 / 跨网协助码（推荐）
# 在工作机（macOS / Linux / Windows）上运行：
qiao worker up --name build-win --labels msvc --max-concurrency 2
# 同 Wi-Fi 控制端扫描并直连（核对 6 位 SAS 验证码）：
qiao hub scan --timeout-ms 2000
qiao hub connect-lan <IP> <OFFER_PORT>
# 跨局域网 / NAT 穿透：启动零信任盲中继并绑定 Hub，再使用 9 位协助码 + 6 位安全码连接：
qiao relay start --bind 0.0.0.0:7445 --background
qiao hub start --bind 0.0.0.0:7443 --relay <RELAY_HOST:7445> --background
qiao worker up --relay <RELAY_HOST:7445>
qiao hub connect-assist 482-917-305 --passcode K7M4P9 --relay <RELAY_HOST:7445>
# 或使用无中继直连协助码（VPN / Tailscale / 可路由局域网）：
qiao hub connect-assist "QIAO-D1-..."

# 方式 B：手动配对 URI / 二维码
qiao hub enroll --host hub.example.org --port 7443 --ttl-secs 300
qiao worker pair "$PAIRING_URI" --name build-linux --labels gpu=cuda,docker --max-concurrency 2
qiao worker connect --once
qiao worker connect --poll-once
qiao worker connect
qiao hub nodes
qiao hub stop
```

- **`qiao worker up`**：跨平台（macOS / Linux / Windows）零命令入口。首次启动时自动监听 UDP `7444`（IPv4 组播 `239.255.74.43` + 广播，可用 `--discovery-port` 修改）和临时 TCP Offer 端口，同时生成无中继直连协助码 `QIAO-D1-...`；配置 `--relay` 或 `QIAO_RELAY_ADDR` 时向盲中继注册 9 位协助码（仅上传零知识 `passcode_verifier`，明文安全码永不发给中继）。收到局域网 Offer 后核对 6 位 SAS（`--auto-approve` 可跳过终端确认），收到协助码 Offer 后使用本地安全码做端到端 HMAC 验签，再通过 SPKI 公钥固定 TLS 完成配对并进入心跳/作业循环。已配对工作机重跑 `worker up` 会直接上线（`--re-pair` 可重新配对到新 Hub，`--once` 配对并完成一次心跳后退出）。
- **`qiao worker up --json-events`** 通过 stdout 逐行输出 NDJSON 事件。未设置 `--auto-approve` 时，收到局域网邀请后会发出 `offer_pending`，并从 stdin 读取一行决定。如 `{"offer_id":"off_…","approve":false,"reason":"declined"}`。EOF、无效 JSON 或不匹配的编号会拒绝邀请。
  - `ready` 中的 `lan_discovery` 表示是否成功启动局域网发现。即使它为 false，仍可能有可用的直连协助码。
  - `paired` 表示配对成功，界面应清除协助码。`connected` 携带在线状态、往返延迟和是否使用中继。
  - `jobs` 在任务开始与结束时报告当前执行数量 `active`。开始时 `finished_ok` 为 null，结束时为本次执行结果的布尔值。事件不包含任务指令、凭据或执行日志。
  - `error` 中的 `relay_unavailable: true` 表示本次中继协助码已失效，需移除协助码和安全码，可保留直连码。该事件可能先于 `ready` 到达。
- **`qiao worker up --local-offers-only`** 将配对监听限制到 `127.0.0.1`，跳过局域网发现和中继注册，忽略 `QIAO_RELAY_ADDR`。该选项仅限制配对入口。已配对节点仍会连接其控制端，测试时应指定独立的临时 `--state-dir`。
- **`qiao relay start|status|stop`**：零信任盲 TCP/TLS 中继服务（Unix），默认监听 `127.0.0.1:7445`。中继永不终结 TLS、不窥视隧道字节、不接收明文协助安全码；仅凭 `sha256(hub_secret)` 保护 `hub_id` 防劫持、凭 `sha256(tunnel_token)` 放行隧道、并对协助码实行 5 次输错自动锁定与一次性消费。Hub 在 `relay_identity.json`（`0600`）持久化稳定 `hub_id`/`hub_secret`/`tunnel_token`，重启后已通过中继配对的 Worker 无需重配；Worker 的 `worker.json` 持久化可选 `endpoint.relay`，直连不可达时自动经由本地回环 `LocalRelayProxy` 透明穿透中继并保持端到端 SPKI 校验。

各子命令支持 `--state-dir <DIR>`（也可通过 `QIAO_HUB_STATE_DIR` 覆盖默认 Hub 状态目录）。macOS 默认使用 `~/Library/Application Support/Qiao/{Hub,Worker}`，Linux 使用 `$XDG_STATE_HOME/qiao/{Hub,Worker}`（缺省 `~/.local/state/qiao`），Windows 客户端使用 `%LOCALAPPDATA%\Qiao\Worker`。默认监听 `127.0.0.1:7443`。`--bind 127.0.0.1:0` 选择空闲端口。前台启动时输出一行含实际 `addr` 的 JSON；`--background` 在后台拉起 Hub 并写入 `hub.pid`，随后可通过 `hub status` 查看状态或 `hub stop` 停止。签发邀请可省略端口。mDNS 通过系统 Bonjour 或 Avahi 发布 `_qiao-hub._tcp`，只发布服务地址。

`hub init` 返回 `pin`、`staged_pin` 和 `transport`。`hub enroll` 返回 `pairing_uri`、`expires_at_ms`、`addr` 和 `pin`。URI 格式为 `qiao-pair://v1?addr=HOST:PORT&pin=sha256:HEX&token=TOKEN`。有效期为 1–3600 秒，默认 300 秒，一次成功配对即消费。配对成功时终端仅显示节点 ID、名称和指纹。长期 bearer 保存在工作机私有的 `worker.json`，Hub 保存凭据摘要。Unix 状态目录和凭据分别使用 0700、0600 权限。Windows 工作机给凭据设置所有者专用的 ACL。邀请和这个文件都属于凭据。

LAN 连接使用 HTTP/1.1 over TLS。Hub 使用系统 OpenSSL 生成私钥和自签证书，Unix 服务端传输适配器使用 OpenSSL 3。Unix 客户端也可使用支持公钥固定的系统 curl。工作机在同一 TLS 连接上验证证书公钥 DER SubjectPublicKeyInfo 的 SHA-256 后才发送凭据。缺少系统 OpenSSL 时，新 Hub 可以生成仅限数字回环地址的 HMAC 测试身份。这一模式通过邀请内单独的共享密钥验证随机挑战及连接两端的实际地址，回环上的 HTTP 内容可见。已有 TLS 邀请始终要求 TLS。Windows 工作机使用系统 `curl.exe` 的公钥固定功能。

`qiao hub init --rotate-cert --stage` 保留当前证书并返回下一指纹。此时签发的邀请含 `next_pin`。回环测试模式还随新邀请发放第二把节点专用挑战密钥。已配对工作机可用 `worker connect --tls-pin sha256:<下一指纹>` 加载第二个可信指纹。`qiao hub init --rotate-cert` 切换到已暂存的证书。

桌面 IPC 沿用本文开头的 `v/id/request` 格式。以下操作可在创建运行库前使用。

| request | result |
| --- | --- |
| `{"op":"hub_status"}` | `{"initialized","running","pid","addr","pin","transport","nodes_total","nodes_online","relay_addr","relay_connected"}` |
| `{"op":"hub_start","bind":"0.0.0.0:7443","advertise_mdns":true,"relay":"relay.example.com:7445"}` | 后台启动 Hub（已运行时直接返回状态），`bind`、`advertise_mdns` 与 `relay` 均可省略 |
| `{"op":"hub_stop"}` | 停止后台 Hub 并返回停止后的状态 |
| `{"op":"hub_nodes"}` | `{"nodes":[...]}`，含 `node_id,name,os,arch,tools,labels,online,last_seen_ms,used,max_concurrency,cooldown_until_ms,rtt_ms` |
| `{"op":"hub_enroll","host":"buildhost.local","port":7443,"ttl_secs":300}` | 与 CLI 签发邀请相同。可省略 host、port 和 ttl_secs |
| `{"op":"hub_scan","timeout_ms":2000}` | 扫描同一局域网内等待连接的 Worker，返回 `{"peers":[{device_id,name,os,arch,ip,offer_port,tools,labels,max_concurrency,already_paired,paired_this_hub,nonce}]}` |
| `{"op":"hub_connect_lan","ip":"192.168.1.42","offer_port":54321,"device_id":"dev_..."}` | 向局域网 Worker 推送一次性配对 Offer 并返回 `{"connected":true,"node_id","name","sas_code","addr","mode":"lan"}`（`device_id`、`hub_host` 可省略） |
| `{"op":"hub_connect_assist","assist_code":"482-917-305","passcode":"K7M4P9","relay":"relay.example.com:7445"}` | 支持中继协助码（`482-917-305` + `passcode` 或组合码 `QIAO-482917305-K7M4P9`）与无中继直连码（`QIAO-D1-...`），返回 `{"connected":true,"node_id","name","sas_code","mode":"relay"|"direct","addr"?,"relay_addr"?}` |
| `{"op":"recipes","project":"/path/to/repo"}` | `{"recipes":[...]}`，每项包含可直接交给 `validate`、`submit` 的 `pipeline` |

`hub_status`、`hub_start`、`hub_stop`、`hub_nodes`、`hub_enroll`、`hub_scan`、`hub_connect_lan`、`hub_connect_assist` 和 `hub_route` 支持可选的绝对路径 `state_dir`，且前八项均可在创建运行数据库前调用。`inventory` 在存在已配对节点时也会附加 `workers` 列表；`models` 与模型选择会聚合在线远端工作机上报的 `tool_models`（`source: "remote_hub"`）。

Hub 打开 `hub.sqlite` 前会解析上级目录的符号链接，包括 macOS 上的 `/var`。数据库文件本身必须是权限为 `0600` 的普通文件，指向数据库的符号链接会被拒绝。注册表尚未创建时，`hub_nodes` 返回空列表。

### Hub HTTP/1.1

除二进制 Bundle 端点外，所有写操作接受 JSON。消息头上限为 8 KiB，JSON 正文上限为 512 KiB，Bundle 二进制正文上限为 64 MiB。每个连接处理一条请求。除配对外，所有端点要求 `Authorization: Bearer qnode_<64hex>`。服务端根据 bearer 取得唯一的节点身份。JSON 正文里的 `node_id` 如存在，必须与认证结果相等；作业端点还需提供 `claim_token`（二进制端点通过 `X-Qiao-Claim-Token` 请求头传递）以实施节点 + 租约围栏。

| 方法和路径 | 正文与结果 |
| --- | --- |
| `POST /v1/pair` | `{token,name,capabilities}` → `{node_id,bearer,pin,next_pin,local_key,next_local_key}`。密钥字段仅在回环模式下有值。`capabilities` 为 `{os,arch,labels,tools,max_concurrency}`。并发上限范围 1–256 |
| `POST /v1/nodes/heartbeat` | `{capabilities,hb_seq,rtt_ms?,cooldown_until_ms?,active_reservations?,tool_models?}` → `{node_id,hb_seq,ttl_remaining_ms}`。冷却用 Unix 毫秒时间。30 秒无心跳则离线。`tool_models` 上报该工作机各工具可用模型列表。客户端从发送时刻计算剩余时间 |
| `GET /v1/nodes` | 与 `hub_nodes` 返回相同的节点清单 |
| `POST /v1/slots/reserve` | `{run_uuid,task_id,attempt?,redispatch_policy?}` → `{reservation_id}`。默认 attempt 为 1。Hub 用一个跨运行事务检查节点容量、冷却和已占槽位，活跃请求重试返回原 ID |
| `POST /v1/slots/release` | `{reservation_id,stopped?}` → `{released:true}`。严格模式需要该节点监管器的 `stopped:{cleanup_status:"verified_empty",containment_level:...}` |
| `POST /v1/receipts` | `{reservation_id,receipt}` 或 `{reservation_id,bundle_digest}` → `{registered:true}`。只接收该节点与槽位绑定的登记，同一内容可重放，冲突重放被拒绝 |
| `POST /v1/jobs/poll` | `{}` → `{"job": RemoteJobAssignment | null}`。仅拉取分派给当前认证节点且未认领的排队作业，返回绑定租约的 `claim_token` 与完整 `RemoteJobSpec` |
| `GET /v1/jobs/<job_id>/snapshot` | 携带 `X-Qiao-Claim-Token` → 返回脱敏孤儿基线 `snapshot.bundle` 原始字节（`application/octet-stream`） |
| `POST /v1/jobs/<job_id>/heartbeat` | `{claim_token,hb_seq}` → `{lease_remaining_ms,cancel_requested,guidance}`。续租并下发取消标记与增量人工指导 |
| `POST /v1/jobs/<job_id>/activity` | `{claim_token,observations}` → `{recorded}`。批量上报远端实时观测事件与 token 用量 |
| `POST /v1/jobs/<job_id>/bundle` | 携带 `X-Qiao-Claim-Token` 与原始 Git delta bundle 字节 → `{bundle_sha256}`。按租约校验并原子持久化 `delta.bundle` |
| `POST /v1/jobs/<job_id>/complete` | `{claim_token,result}` → `{accepted:true,replayed}`。提交最终 `RemoteJobResult`（含输出、候选提交/SHA、可选 `CheckReceipt` 及日志），支持幂等重放，冲突重放返回 409 |
| `POST /v1/jobs/<job_id>/stopped` | `{claim_token,cleanup_status,containment_level}` → `{stopped:true}`。取消或租约超时后的清理确认，用于 `require_verified_stop` 严格模式释放槽位 |

预留独立于工作机当前进程，Hub 重启后从私有 SQLite 账本读取。心跳只为明确上报且仍有效的预留续租。`fenced_lease` 在过期后释放容量。`require_verified_stop` 在到期后停止接收新结果，继续占用容量直至收到对应旧预留的严格停机确认。预留仅表示容量。运行服务授权、任务 claim 和审查批准各有自己的凭据与校验。

`CheckReceipt` 包含 `candidate_commit_oid,review_revision,exported_test_tree_oid,export_policy_digest,check_spec_digest,worker_node_id,os,arch,containment_level,exit_code,log_sha256`。登记表示收到了节点报告。要判定检查通过，控制端用 `verify_check_receipt` 对照自己冻结的合并提交、版本、测试树、策略、检查命令、节点、平台及监管等级，再核对实际日志字节和退出码。非零退出码保留为失败证据。

候选 Bundle 使用冻结孤儿提交作为唯一前置，唯一候选引用为 `refs/heads/qiao-candidate`。`verify_quarantined_bundle` 先检查 64 MiB 压缩边界、50,000 个对象和 256 MiB 解压/重建边界，控制主机使用系统 zlib 预检对象，再由 Git 在私有临时对象库中解包。三树检查以真实基线为底，仅叠加冻结清单允许的改动。省略项和经脱敏的只读项须保留原模式及对象 ID。路径大小写冲突与文件/目录替换均被拒绝。对于不能原生保存执行位的文件系统，审计调用方传入 `FileModes::Inherit` 和显式模式改动。已有普通文件默认继承真实基线的执行位。校验返回对象清单，原仓库的引用和工作树保持原值。

运行调度器已打通端到端远端执行：当任务放置条件命中在线远端节点时，控制端自动导出脱敏孤儿基线 `S_base` 并入队到 Hub，远端 `worker connect` 认领后在隔离链接 worktree 中执行原生编码/审查工具或受监管检查命令、实时回传活动与人工指导、上传增量 Bundle 与 `CheckReceipt`；控制端在隔离区审计并物化为真实基线上的 `T_cand`，校验 `C_merged` 检查收据并将远端节点与收据信息写入快照的 `Task.remote_worker`（运行库 `qiao_remote_attempts`）。审查节点在配置 `runs_on` 时也可声明 `checks`，用于跨平台验证门禁（如 `cross-platform-gate`）。

## 仓库配方

```sh
qiao recipes list
qiao recipes list --project "$REPO"
qiao recipes validate --project "$REPO"
qiao recipes show feature-duo --project "$REPO"
```

内置 ID 为 `feature-duo`、`bug-detective`、`contract-refactor`、`adversarial-heal` 和 `cross-platform-gate`。给定项目后，按 ID 排序合并内置配方和 `.qiao/recipes/*.json`。省略项目时只列内置配方。以下 JSON 可保存为 `.qiao/recipes/review.json`。

```json
{
  "id":"repo-review","name":"项目审查","description":"检查本次接口修改。",
  "tags":["review"],"source":"repo",
  "pipeline":{"nodes":[{"id":"review","agent":"codex","role":"review","instruction":"Review the public API changes."}]},
  "recommended_check":["cargo","test","--locked","--offline"]
}
```

`recommended_check` 是可选的 argv 建议，发现或查看配方时不会执行。列表返回完整配方，`show` 返回单个对象，`validate` 成功返回 `{"valid":true,"count":N}`。无效管线、重复 ID、伪造来源、非普通文件或目录/文件符号链接会使操作失败。每个文件最多 256 KiB，最多 128 个仓库配方，合计最多 1 MiB。
