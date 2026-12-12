# Qiao Windows 界面预览

从仓库根目录运行以下命令。预览包需要 .NET 8 Desktop Runtime，重建需要 Windows 版 .NET 8 SDK。

~~~powershell
.\apps\windows\build-preview.ps1 -Test
.\apps\windows\dist\Preview\Qiao.Preview.exe
~~~

脚本优先使用仓库内的 .qiao\dotnet，也可以使用 PATH 上的 dotnet。构建仅使用 SDK 自带的 WPF 框架。程序和同目录下的 DLL、JSON 文件需一起保留。

## 体验界面

- 主页展示示例项目和会话。选择「自定义编排」，选中编码节点，点击「并行分支」。左右键在阶段间切换，上下键在并行任务间切换。
- 在「新建运行」填写目标，选择自主编排、自定义编排或单项任务，点击「预览流程」。预览只生成画布，关闭窗口后清空。
- 在侧栏选择「为服务添加 /ready 就绪探针」，点击节点打开检查器。在顶部切换流程、活动、交付报告和变更。
- 左下角进入设置，选择跟随系统、浅色或深色。使用 Ctrl+N 新建运行、Ctrl+F 搜索、Ctrl+B 切换侧栏、Ctrl+, 打开设置、Esc 返回。
- 在「设置 → 算力节点」中查看零命令行跨设备协作面板：包含节点名称、可选中继服务器地址、同一 Wi-Fi 局域网发现状态、跨网协助码卡片（9 位协助码 + 6 位安全码，一键复制 `QIAO-482917305-K7M4P9`）以及折叠式旧版 `qiao-pair://` 手动配对入口。

## 跨设备协作（局域网发现 & 协助码）

完整构建下，「设置 → 算力节点」直接驱动同目录下的 `qiao.exe worker up --json-events`（通过 stdin/stdout NDJSON 协议交互，无需终端窗口）：

- **同一 Wi-Fi 自动发现**：点击「开启协作待机」后自动广播局域网 Beacon。macOS 控制端在「工作机 → 扫描附近机器」选择本机发起连接时，Windows 端会弹出原生 WPF 确认框展示控制端名称、地址与 **6 位核对码**，用户确认后写回 stdin 审批结果（取消或异常默认 fail-closed 拒绝）。
- **跨网协助码（Relay）**：填写可选的 `qiao relay` 中继地址（`host:port`，持久化于设置）后，面板显示 9 位协助码与 6 位安全码，支持一键复制 `QIAO-482917305-K7M4P9` 供 macOS 控制端粘贴自动拆分，并在直连不可达时自动切换至中继加密隧道。
- **直连协助码**：未配置中继时，待机后自动展示 `QIAO-D1-...` 直连协助码，用于同一局域网、VPN 或 Tailscale 直连配对。
- **重新配对与旧版兼容**：已配对节点可点击「重新配对」执行 `--re-pair` 切换控制端；折叠卡片保留原有 `qiao-pair://` 一次性链接配对流程。

## 当前边界

这是以 apps/macos 的 SwiftUI 源码和 SnapshotBaselines 为参考的 Windows 原生 WPF 前端。Qiao.ico 封装了仓库 AppIcon.icns 中已有的 PNG 图层。预览程序（`Qiao.Preview.exe` 或 `--preview`）始终加载 Examples.cs 的样例，不启动 `qiao.exe`、不读取真实助手会话、不调用模型、不连接网络或写回项目；算力节点页仅展示局域网发现与示例协助码布局。

## 界面检查

带 -Test 时，Tests/Qiao.Tests.csproj 在离屏窗口中操作实际控件，检查筛选、编排、导航、深色外观、算力节点局域网/协助码预览卡片、NDJSON 事件解析、设置关键词搜索和预览数据隔离。窗口截图写入 dist/Screenshots，包括 1320 × 860 和 960 × 640 两种尺寸。测试不需要 Rust、Hub、API 密钥或助手账户。
