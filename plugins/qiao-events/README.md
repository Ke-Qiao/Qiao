# Qiao 的 Codex 事件接入（实验性）

适合已经能使用 [MCP Events](https://developers.openai.com/plugins/build/mcp-events) 和 [Dot 连接电脑](https://learn.chatgpt.com/docs/dots/computers-and-apps) 的单用户环境。目标是让 Qiao 发布事件，由已授权的 Dot 把通知转到这台电脑。事件服务可发布、验签测试和取消订阅。具体账号能否把事件转成本机 Codex 任务、调用 stdio MCP 和目标桌面工具，需要逐项实测。

仅需本机桌面派单时，可先按[桌面接单指南](../../docs/desktop-agents.md)测试 AGY，无需部署此组件。

## 数据流

1. 操作员在本机注册 `qiao app --host codex mcp`，可用 `qiao app --host codex setup` 预览，确认后使用 `--write` 并重启宿主。
2. 远端订阅 `qiao.job.ready` 并通过签名回调挑战后，Node 启动本地 `qiao app --host codex events`。只有实时订阅会占用此事件源。
3. Qiao 发起一项 `codex-app` 任务。本机进程输出单向通知，发送到远端的事件数据仅含 `{"notice_id":"<64位十六进制摘要>"}`。事件封装还含固定事件名、稳定的事件 ID 和发生时间。通知中不含任务、目录、票据或领取凭据。
4. Dot 将摘要交给指定电脑上的本地 Codex。由该电脑调用 `qiao_desktop.wait_for_job` 并传入该 `notice_id`，再在本机领取、执行、回传。不能匹配时立即停止。没有触发本机助手，Qiao 就不会收到结果。
5. 任务正文和结果会对执行它的本地助手及其模型服务可见。应检查宿主权限和数据处理设置。公网接口没有本机的接单、交付和执行工具。

## 部署边界

- 需要 Node.js 24 和同机的 `qiao`，使用 Node 内置模块。服务只监听 `127.0.0.1`，默认端口 8769。支持有 `initialize` 握手的 Streamable HTTP JSON-RPC，入口为 `POST /mcp`。
- **必须自备 HTTPS 与 OAuth 网关**，在此电脑上将已验证的一个授权主体映射到这一个上游实例。校验发行方、受众、有效期和用户授权，拒绝其他用户。网关应覆盖传入的 Authorization，向本机上游提供 `Authorization: Bearer <本机随机密钥>`。不要公开上游端口、密钥、本地队列或 stdio 工具。不要记录认证头、回调地址和订阅正文。
- 只允许一个已核实的外部回调域名。发送时只支持 HTTPS 默认端口，要求解析结果全为公网 IPv4，固定本次 IP，按原域名验证 TLS，不跟随重定向。域名以实际受信的订阅服务为准，不接受通配符。
- 按账户隔离运行。使用只允许当前用户访问的专用本机目录，预先创建并保护密钥文件。状态由同一随机密钥派生的 AES-256-GCM 密钥加密。Windows 上还须通过系统目录权限保护这两个文件。更新网关密钥前先取消订阅，保留旧密钥直至完成迁移。不要把密钥写进源码、命令行参数或仓库。

| 环境变量 | 要求 |
| --- | --- |
| `QIAO_BIN` | 本机 qiao 可执行文件的绝对路径 |
| `QIAO_EVENTS_KEY_FILE` | 文件的绝对路径，内容为 32 个密码学随机字节的 64 位小写十六进制文本，与网关一致 |
| `QIAO_EVENTS_STATE` | 专用目录内的加密状态文件绝对路径，首次启动前应不存在，与密钥文件分开 |
| `QIAO_EVENTS_CALLBACK_HOST` | 经核实的回调主机名，小写，不含协议、路径或端口 |
| `QIAO_EVENTS_PORT` | 可选，本机监听端口 |
| `QIAO_APP_HOME` | 可选，须与本机 Qiao 主程序、MCP 使用同一个队列父目录 |

配置好环境与网关后，从仓库根目录启动 `node plugins/qiao-events/server.mjs`。不要把该程序直接作为本地 stdio MCP 注册。然后通过工作区允许的方式连接远程 MCP，在插件页确认有事件 `qiao.job.ready` 和唯一的只读工具 `qiao_subscription_status`。

## 联调与停用

为这台电脑建立一次订阅，参数为空对象。可给支持该流程的 Dot 以下处理说明。

> 每次收到 qiao.job.ready，仅把 data.notice_id 交给我指定的已连接电脑上的本机 Codex。要求它在本机通过 qiao_desktop.wait_for_job 传入该 notice_id 和 wait_seconds=0。没有对应票据就结束。只领取匹配的任务，在本机按 scope、task.cwd 和 task.instruction 执行，按要求提交证据并用原凭据 finish_job。失败时提交 failed=true。不要把任务正文、凭据、票据或项目路径发送到事件服务或转述到远端会话。无法调用这台电脑时报告阻碍。

- 观察 `events/list`、`events/subscribe`、签名挑战和 `qiao_subscription_status` 的 `subscribed` 状态。用 `qiao app --host codex status` 确认 `events` 为 true，再从 Qiao 发起「测试接单」。
- 回调 2xx 只代表收到事件。通过标准是 Qiao 收到本地助手返回的正确结果。浏览器和 Computer Use 需另行测试。先停用其他接单方式，以免误把轮询领取当作事件触发。
- 同一授权主体每个实例只保留一个订阅。有效期最多一天，允许续订，支持密钥轮换时一分钟双签。无历史回放，使用稳定事件 ID 去重，瞬时故障最多尝试四次。回调 410 清除订阅，413 不重试。取消或过期后的本机票据无法领取。
- 在订阅端停止监听，确认收到 `events/unsubscribe`、状态变为 `inactive`，本地事件源结束。按需停止 Node、关闭网关映射并移除本机 MCP。不要把关闭窗口当作已取消远程订阅。

## 离线测试

在仓库根目录运行。第一条不要求 Rust 程序，会跳过跨进程测试。第二种传入本机构建，同步验证事件源、模拟签名回调、精确匹配、MCP 和原任务回传。不访问真实账号或远端回调。

```sh
node plugins/qiao-events/test.mjs
QIAO_TEST_BIN="$PWD/target/release/qiao" node plugins/qiao-events/test.mjs
```

```powershell
$env:QIAO_TEST_BIN = "$PWD\target\release\qiao.exe"
node plugins/qiao-events/test.mjs
```
