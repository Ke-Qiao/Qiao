# 在 Qiao 发起桌面任务

第一次建议用 **AGY 桌面**。在 Qiao 点击运行后，接单服务会请 Antigravity App 开启会话，助手自行领取任务并交回结果。每项任务都从 Qiao 发起，无需另开聊天催它领取。宿主仍可要求登录、授予工具权限或确认敏感操作。真实验收会使用宿主额度。

## Windows 首次验收

1. 完整解压验收包，放在以后能保留的位置。正常退出旧版 Qiao，再打开 `Qiao.Desktop.exe`。两个版本共用单实例锁、偏好和本机运行记录。运行需要 .NET 8 Desktop Runtime，项目任务还需要 Git。
2. 准备一个支持 [Sidecars](https://antigravity.google/docs/sidecars/) 的 **Antigravity App**，先登录并选好可信的接单项目。需要它的实际 `projectId`。项目名、项目路径、Google Cloud 项目号及示例占位符都不能代替。仅装旧版 IDE 或 CLI 无法验证此链路。如果当前版本没有 Sidecars 或无法取得 ID，先记录版本和卡住的界面，不要猜 ID。
3. 在 Qiao 进入「设置 → 助手 → 桌面接单 → AGY 桌面」。点「选择项目」，核对名称与 ID，或手动输入实际 ID。Qiao 按需读取本机 `~/.gemini/config/projects` 下的项目记录和已有 Sidecar 绑定，过滤内置的 Swarm 看板。首次使用可以先在 Antigravity App 新建一个独立的测试项目。点「配置接单服务」，核对弹窗中的文件后确认。重启 Antigravity App，保持应用打开，在 Qiao 刷新状态。应显示「接单服务在线」。MCP 可在第一次用到时才启动。
4. 点「检查权限」。Antigravity App 2.40 可能为接单服务创建专用项目。若希望它无人值守地领取并回传任务，可点「允许接单」，核对项目和两项权限后确认。若未创建专用项目，Qiao 会保持原项目权限不变。一次性配置完成后无需为每个任务发送领取消息。
5. **只在 Qiao** 先发起「测试接单」，通过后再按需验证相应工具。测试期间可以响应宿主的权限请求，别替助手发消息、点验收按钮或抄回验证码。任一工具不可用时保留失败原因即可。

Windows 版 Antigravity App 2.40 通过 `agentapi.bat` 启动会话，并可能为服务生成单独的 `qiao-desktop` 项目。可以在 App 内搜索 Qiao 查看该服务的会话。若 Qiao 一直在等待领取，请检查宿主是否要求批准 `claim_job`，以及模型、登录和额度状态。仅看到新会话或 MCP 在线还无法确认任务已被领取。超时后旧票据失效，请先核对原会话，再决定是否重新测试。

| 测试 | 通过条件 | 另需在宿主活动里核对 |
| --- | --- | --- |
| 测试接单 | 自动开启会话，Qiao 显示已领取并收到正确的随机值 | 看到 Qiao 的 `claim_job` 和 `finish_job`，没有额外的用户消息 |
| 测试浏览器 | 助手打开本机临时页面，点击「显示验收码」，回传正确的码和浏览器记录 | 实际调用了预期的浏览器，点击发生在指定页面 |
| 测试桌面操作 | 保持本机的「Qiao · 桌面验收」小窗口可见，助手点击按钮并回传生成的 12 位码和操作记录 | 使用了 Computer Use 操作原生控件，未借助脚本或浏览器替代 |

接单、浏览器和桌面操作分别验收。Qiao 会核对交互、验证码和所需的操作记录，工具名称由助手自报，实际使用的工具以宿主活动为准。宿主只支持其中一项时请分别记录结果。[Antigravity 浏览器](https://antigravity.google/docs/browser/)可能要求允许访问本次测试的 `127.0.0.1` 地址。浏览器小页只在测试期间监听随机本机端口，不提供队列、项目或文件访问。

## 试一次编码和返工

- 准备一个可丢弃的文件夹，放一个只写着「初稿」的 `demo.txt`。新建运行，选择「自定义编排」，留一个编码节点，在「桌面助手」选择「AGY 桌面」。要求「在 demo.txt 末尾新起一行写入 第一版，保留原文」。运行到「待保存」，在变更里确认两行内容。原文件此时仍应只有初稿。
- Windows 下点已完成的桌面编码节点，输入「把 第一版 改为 第二版，保留初稿」，点「在新副本中返工」。Qiao 会校验并恢复上一轮完整补丁，另开一次运行。确认新差异、旧运行和原文件，最后再决定是否「保存到项目」。如果上轮返回可辨认的会话 ID，返工会优先发到原会话。没有可靠 ID 时会另开对话，仍会带入上一轮改动。
- 选择「自主编排」时，选桌面规划助手会默认把编码也交给它。可在派发设置明确选择其他助手，也可在「设置 → 助手」更改默认规划助手。旧配置仍用原来的 CLI。选定的桌面任务不会因掉线静默改交 CLI。
- 想让 CLI 写代码、桌面助手验收，可在 Windows「验证选项 → 浏览器验收」选助手并写明可访问的测试网址、操作和预期结果。此步骤在合并和项目检查后执行。**请核对网址指向本次候选版本**。Qiao 不会自动启动或部署项目的网页服务。自定义节点也可单独要求「宿主浏览器」或「Computer Use」，两项都选时需分别交回记录。

macOS 在设置中搜索「桌面接单」，可配置、刷新、测试接单和浏览器。原生小窗口测试和上述返工按钮为 Windows 功能。macOS 可用自定义节点请求 Computer Use。宿主的实际工具集、模型选择和工作区授权由宿主决定。只授权本次任务所需的目录和工具。

## 配置、诊断和移除

在安装目录运行同包的 `qiao`，PowerShell 请用 `.\qiao.exe`。下面各条是可分别选择的操作，界面已配置时无需再次写入。

```sh
# 查询项目 ID 和现有绑定。需要显示本地项目名时加 --with-names
qiao app --host agy projects
# 预览配置，不写文件
qiao app --host agy setup --project-id "替换为实际项目ID"
# 确认后写入
qiao app --host agy setup --project-id "替换为实际项目ID" --write
# 重启宿主后检查连接
qiao app --host agy status
# 只读检查专用项目的接单授权，使用原项目 ID
qiao app --host agy access --project-id "替换为实际项目ID"
# 仅当你同意持续允许领取任务和回传结果时执行
qiao app --host agy access --project-id "替换为实际项目ID" --grant
# 两项独立的真实测试
qiao app --host agy probe
qiao app --host agy probe --browser
```

- `setup` 在 `~/.gemini/config` 下注册 [MCP](https://antigravity.google/docs/mcp/) 的 `mcp_config.json → mcpServers.qiao_desktop`，接单程序的 `sidecars/qiao-desktop/sidecar.json` 和 `config.json → sidecars.qiao-desktop`。只在明确确认后写入。JSON 排版可能变化。同名冲突、重复键或文件损坏时拒绝覆盖。预览只显示拟用配置，写入时才检查冲突。
- 为让新会话直接看到接单工具，AGY 注册会为 `claim_job` 和 `finish_job` 设置 `eager: true`，工具审批仍由宿主管理。旧版用户在原安装目录更新程序后，再点一次「配置接单服务」，完全退出并重新打开 Antigravity App。仅包含相同程序路径和参数的旧版 Qiao 配置可直接升级。如果手动改过同名配置，请先核对差异。
- 「允许接单」仅给该安装对应的 `qiao-desktop` 专用项目增加两条[工具许可](https://antigravity.google/docs/agent-permissions/)，即 `mcp(qiao_desktop/claim_job)` 和 `mcp(qiao_desktop/finish_job)`。前者读取指定任务及工作副本路径，后者交付其结果。不会给其他工具授权，也不会修改原项目或全局设置。检查结果只反映项目里的这两条规则。宿主的询问、拒绝、管理员策略仍可能阻止调用。
- 若要撤销，在移除或切换项目之前点「撤销」，或运行 `qiao app --host agy access --project-id "原项目ID" --revoke`。它只删除专用项目中这两个精确的允许项，其他范围更广的授权仍按宿主规则生效。
- 要停用，在相同安装目录执行 `qiao app --host agy setup --remove` 或点「移除配置」，然后重启宿主。移动或删除程序前先移除注册，注册使用可执行文件的绝对路径。移除配置不会删除项目授权、运行记录或宿主会话。
- 主程序与接单程序须位于同一台电脑、同一系统账户。默认队列为 Windows `%LOCALAPPDATA%\Qiao\DesktopAgents`、macOS `~/Library/Application Support/Qiao/DesktopAgents`、Linux `$XDG_STATE_HOME/qiao/DesktopAgents`（默认 `~/.local/state/qiao/DesktopAgents`），按宿主分开。如需隔离测试，在启动 Qiao 前设定绝对路径 `QIAO_APP_HOME`，配置和执行全程保持一致。也可在 `app` 的子命令前指定 `--state-dir`，仅覆盖本次命令的队列父目录。`setup --config-dir` 可指向独立的测试配置目录。
- 接单通知仅包含一次性票据和领取说明。领取后，宿主能读到任务内容、上下文和工作副本路径。Qiao 只在隔离副本中收集项目改动。桌面工具自身仍有宿主授予的权限，这个目录约定无法隔离整个桌面。不要把不可信任务交给拥有敏感访问权限的会话。
- 运行结束时清理队列正文，异常退出后在后续清理时回收。为判重保留回执摘要约 24 小时，AGY 会话映射闲置约 30 天后清理。运行库和宿主各自有记录。分享故障信息时只需平台与版本、状态、卡在哪一步和脱敏错误。不要发送凭据、票据、完整日志或私人配置。

| 现象 | 排查 |
| --- | --- |
| 接单服务未连接 | 确认是支持 Sidecars 的 App，项目 ID 正确，应用已重启。查看 `~/.gemini/antigravity/sidecar_data/qiao-desktop/logs/`。只有宿主启动的 Sidecar 才有预期的 `agentapi` 环境。 |
| 开了对话但没领取 | 确认同一宿主配置中有 `qiao_desktop`，检查 MCP、项目及工具授权。若助手说看不到工具，核对这两个工具是否启用预加载，更新配置后重启 App。AGY 领取期限最多 3 分钟，其他宿主最多 15 分钟，总超时更短时按总超时。界面测试总时限 5 分钟。 |
| 宿主报告拒绝 `claim_job` 或 `finish_job` | 用「检查权限」核对专用项目。若权限已保存但新会话仍未加载，完全退出再重启 App，核对是否有优先的询问或拒绝规则。不要为了接单开启所有 MCP 工具或放宽全局审批。 |
| 领到后掉线 | 在本次时限内等待原凭据回传，可以恢复 MCP 连接。Qiao 不会因通知结果不明确就再发一份。取消、超时或派发进程退出后拒收迟到结果。取消不能保证宿主立即停止，重试前先查看原会话和副本。 |
| 浏览器或桌面验收失败 | 先确认纯接单通过，再检查目标页面、浏览器站点权限、原生窗口可见性、Computer Use 支持情况和宿主的失败记录。工具缺失时应明确失败。 |

## Codex 与 Claude 的实验接入

这两种模式需要**一次性另配触发器**。在设置页点「配置 MCP」仅注册本地 stdio 工具。可用 `qiao app --host codex setup` 或 `qiao app --host claude setup` 预览，分别指向 Codex 的 `config.toml` 和 Claude Desktop 的 `claude_desktop_config.json`。加 `--write` 写入，`--remove` 移除。移除时另行停用已设置的外部触发器。

1. 如宿主支持能使用本机 MCP 的[本地 Codex 自动化](https://learn.chatgpt.com/docs/automations)或 [Claude Desktop 本地计划任务](https://code.claude.com/docs/en/desktop-scheduled-tasks)，可给专用接单会话设置以下指令。触发间隔应短于领取时限。每次触发可能产生额度消耗，即使没有待办。普通 MCP 连接不会自己启动模型。
2. 需要 Codex 事件触发时，仓库的 `plugins/qiao-events/README.md` 说明如何部署可选的 [MCP Events](https://developers.openai.com/plugins/build/mcp-events) 服务。需要支持 Dot、获授权的联网电脑和 HTTPS 网关。收到事件后仍需验证本机助手能使用 Qiao MCP 和目标工具。
3. Claude Code 的 [Channels](https://code.claude.com/docs/en/channels-reference) 可选推送模式由 `qiao app --host claude setup --channel` 输出配置预览。只将输出的 `mcpServers.qiao_desktop` 加入受信任的 Claude Code 配置，按宿主版本和工作区规则启用该频道，保持专用会话在线。该命令不改配置。自定义频道在预览期可能受限。Claude Code 与 Claude Desktop 可用的工具可能不同。
4. 同一宿主建议只启用一种触发器。定时检查之间界面可能显示「等待接单程序」。验证时仍以自动领取和回传成功为准。命令行可在 `probe` 后用 `--timeout-secs 900` 延长测试等待。

可供本地定时接单使用的指令如下。

> 只调用本机 qiao_desktop 的 wait_for_job，wait_seconds 设为 0。ticket 为空就结束。否则仅对该 ticket 调用一次 claim_job，领取失败即结束。遵照返回的 scope 和 task.instruction，只在 task.cwd 工作。需要浏览器或 Computer Use 时使用宿主相应工具并分别提交 browser_evidence 或 computer_evidence。停止修改后用原 ticket、token 和 result 调用 finish_job，遇到阻碍设置 failed=true 并说明原因。不要在消息、日志、文件或结果中复述 token。只处理这一项。

## macOS 与 Linux 的管线示例

在支持完整后端的系统中，`agy-app`、`codex-app`、`claude-app` 是专用桌面角色。`agy` 保留原聊天点名流程，`agy-cli` 仍走 CLI。下列两种方式分别演示自动编排和显式的浏览器验收模板。

```sh
qiao run --project /absolute/project --auto --planner agy-app --follow "完善空状态提示"
qiao run --project /absolute/project --template agy-app --follow "更新首页标题，并在指定的候选版本网址验收标题"
```

第二条命令要在需求里补上实际的候选版本网址和预期值。模板见仓库的 `examples/agy-app.json`。桌面节点只在本机执行，不能指定 CLI 模型、推理深度或远程工作机。
