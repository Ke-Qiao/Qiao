# Qiao Windows 客户端

## 启动桌面版

在 Windows x64 上安装 .NET 8 Desktop Runtime。完整解压 `Qiao-Windows-x64.zip`，双击 `Qiao.Desktop.exe`。保留同目录的 `qiao.exe`、DLL 和两个 JSON 文件。

1. 在「设置 → 助手」检查 Git 和至少一个已登录的助手。支持 Codex、Claude、AGY CLI。自动检测优先使用 PATH，也会查找常见的 Windows Git 安装目录和 Codex 桌面应用附带的工具。可手动选择程序，按 F5 重新检测。检测到程序只表示找到了文件，实际任务会使用该助手的本机账户和额度。
2. 在主页描述目标，选择或拖入普通文件夹或 Git 仓库。没有项目时只生成文本。需要逐项指定助手时，点「自定义编排…」，选中编码节点后可添加并行分支。
3. 编码节点在单独的项目副本内工作。自动检查会验证 Git 差异和副本状态。要运行项目测试，在「验证选项」填写自定义命令。命令会以当前用户身份运行，请只对信任的项目使用。
4. 在「变更」里审阅补丁，点「保存到项目…」并确认后才会写回。若目标文件自创建副本以来已变更，客户端会停止保存。原文件备份保存在运行目录的 `backup-*` 下，Git 项目的暂存区和提交历史保持不变。

设置和运行记录保存在 `%LOCALAPPDATA%\Qiao\Desktop`。主页的最近会话来自该运行库，不导入外部助手的聊天记录。运行目录包含项目副本、日志和补丁，可在「设置 → 会话发现」中打开。

## 桌面助手自动接单

正常退出旧版后，再启动验收目录的 `Qiao.Desktop.exe`。打开「设置 → 助手 → 桌面接单」配置 AGY 桌面，重启 Antigravity App 后刷新状态。依次测试接单、浏览器和桌面操作。新建运行时点「桌面助手」选择接单方，或在「验证选项」单独指定浏览器验收助手。使用真实助手会消耗宿主额度。

详见[接单与验收指南](../../docs/desktop-agents.md)，发布包内也有同一份 `Desktop-Agents.md`。Codex 和 Claude 需要额外的触发器。

## 从源码构建

需要 Windows x64、.NET 8 SDK、Rust 工具链和 Git。从仓库根目录运行以下 PowerShell 命令。

~~~powershell
.\apps\windows\build.ps1 -Test
.\apps\windows\dist\Desktop\Qiao.Desktop.exe
~~~

脚本编译 Rust CLI、发布 WPF 应用、核对后端文件哈希并调用 `desktop` 检测接口。压缩包位于 `apps\windows\dist\Qiao-Windows-x64.zip`。已缓存 Cargo 依赖时可加 `-Offline`。脚本优先使用仓库内的 `.qiao\toolchain` 和 `.qiao\dotnet`，没有本地工具链时使用 PATH。

`-Acceptance` 单独发布到 `dist\Acceptance` 和 `dist\Qiao-Windows-x64-Acceptance.zip`，避免覆盖日常使用的程序。

`-Test` 会运行 Windows 可用的 Rust 组件测试、离屏 WPF 界面检查和端到端测试。后者使用临时项目、真实 Git 和 Rust CLI、本地模拟助手以及只监听回环地址的测试控制端，验证规划、并行修改、检查、取消、保存、配对、心跳和任务回传。桌面接单测试覆盖模拟 agentapi、真实 MCP stdio、重复领取、断开重连、返工、网页和窗口验收。测试不调用在线模型。

## 无界面测试

只测试任务引擎和接单协议时，在仓库根目录执行以下命令。需要 Windows x64、.NET 8 SDK、Rust 和 Git。测试使用临时项目，模拟厂商的助手和 AGY 的 `agentapi`，并运行真实的 Qiao、Git、MCP 和本机 HTTP 服务。它不创建 WPF 窗口，不调用 Computer Use 或在线模型。HTTP 测试只验证页面协议和验证码，无法证明宿主的内置浏览器能操作页面。

~~~powershell
cargo build --locked --release -p qiao
dotnet build .\apps\windows\Tests\Qiao.Tests.csproj -c Release "-p:RestoreConfigFile=$PWD\apps\windows\NuGet.Config" -p:PreviewOnly=false
dotnet .\apps\windows\Tests\bin\Release\net8.0-windows\Qiao.Tests.dll --headless
~~~

安装 Node.js 24 和 Codex 后，还可以在临时用户目录中运行 Codex App Server。第一条 Node 命令直接验证 MCP 工具，后面三种情况用回环地址上的模拟模型测试授权行为。脚本模拟触发器投递通知，不访问真实 Dot。临时授权只作用于该测试进程，用户的 Codex 配置保持原样。

~~~powershell
$helper = (Resolve-Path .\target\release\qiao.exe).Path
$codex = (Get-Command codex.exe).Source
node .\scripts\test-codex-host.mjs $helper $codex
foreach ($mode in 'default', 'claim', 'both') {
    node .\scripts\test-codex-host.mjs $helper $codex $mode
    if ($LASTEXITCODE) { throw "Codex test failed ($mode)" }
}
~~~

| 模式 | 预期行为 |
| --- | --- |
| `default` | 领取时请求授权。测试拒绝交互，Qiao 不得显示成功。 |
| `claim` | 已授权领取，交付时仍请求授权。拒绝后不得产生成功回执。 |
| `both` | 仅预先允许领取和交付，自动完成通知匹配、领取与验证码回传。 |

## 仅预览界面

预览只需要 Windows 版 .NET 8 SDK 即可构建。

~~~powershell
.\apps\windows\build-preview.ps1 -Test
.\apps\windows\dist\Preview\Qiao.Preview.exe
~~~

- 主页展示示例项目和会话。选择「自定义编排」，选中编码节点，点击「并行分支」。左右键在阶段间切换，上下键在并行任务间切换。
- 在「新建运行」填写目标，选择自主编排、自定义编排或单项任务，点击「预览流程」。预览只生成画布，关闭窗口后清空。
- 在侧栏选择「为服务添加 /ready 就绪探针」，点击节点打开检查器。在顶部切换流程、活动、交付报告和变更。
- 左下角进入设置，选择跟随系统、浅色或深色。使用 Ctrl+N 新建运行、Ctrl+F 搜索、Ctrl+B 切换侧栏、Ctrl+, 打开设置、Esc 返回。
- 在「设置 → 算力节点」中查看零命令行跨设备协作面板：包含节点名称、可选中继服务器地址、同一 Wi-Fi 局域网发现状态、跨网协助码卡片（9 位协助码 + 6 位安全码，一键复制 `QIAO-482917305-K7M4P9`）以及折叠式旧版 `qiao-pair://` 手动配对入口。

## 跨设备协作

本机运行任务无需开启待机。要接收其他机器派发的任务，在桌面版「设置 → 算力节点」中点击「开启协作待机」。客户端会启动同目录下的 `qiao.exe worker up --json-events`。Windows 支持作为工作机，Hub 控制端运行在 macOS 或 Linux 上。

- **同一 Wi-Fi** 下，在 macOS 控制端「工作机 → 扫描附近机器」中选择本机。核对控制端名称、地址和两端显示的 6 位核对码，确认一致后再同意。取消或核对码格式无效时，客户端会拒绝邀请。
- **跨网协助** 需要可用的 `qiao relay` 服务。填写中继地址 `host:port` 或设置 `QIAO_RELAY_ADDR`。待机后复制包含 9 位协助码和 6 位安全码的完整代码，发给信任的控制端。代码失效后停止协作再重新开启即可获取新码。
- **直连协助** 支持同一局域网、VPN 或 Tailscale。无可用中继码时可复制 `QIAO-D1-...` 直连码。持有完整协助码的控制端可以发起配对，请勿公开代码。
- **重新配对** 可用于切换控制端。也可展开「手动配对链接」使用一次性 `qiao-pair://` 链接。已有凭据时开启待机会自动重连。凭据保存在 `%LOCALAPPDATA%\Qiao\Worker`。

连接后，面板显示连接方式、延迟、执行中的任务数和本次待机的成功、失败计数。点击「停止协作」或退出客户端会停止 Worker。

## 当前边界

这是以 apps/macos 的 SwiftUI 源码和 SnapshotBaselines 为参考的 Windows 原生 WPF 前端。Qiao.ico 封装了仓库 AppIcon.icns 中已有的 PNG 图层。预览程序（`Qiao.Preview.exe` 或 `--preview`）始终加载 Examples.cs 的样例，不启动 `qiao.exe`、不读取真实助手会话、不调用模型、不连接网络或写回项目；算力节点页仅展示局域网发现与示例协助码布局。

预览脚本的 `-Test` 仅执行界面检查，无需 Rust 或助手账户。截图写入 `dist\Screenshots`，包括 1320 × 860 和 960 × 640 两种尺寸。
