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

## 当前边界

这是以 apps/macos 的 SwiftUI 源码和 SnapshotBaselines 为参考的 Windows 原生 WPF 前端。Qiao.ico 封装了仓库 AppIcon.icns 中已有的 PNG 图层。预览程序始终加载 Examples.cs 的样例，不读取真实助手会话、调用模型、连接 Hub 或写回项目。算力节点页仅供检查布局。

后端对接已暂停。普通构建中的本地执行、差异交付和 Worker 连接逻辑尚未完成联调。请使用上面的预览构建检查前端，后续再按新的后端接口验证真实运行。

## 界面检查

带 -Test 时，Tests/Qiao.Tests.csproj 在离屏窗口中操作实际控件，检查筛选、编排、导航、深色外观和预览数据隔离。窗口截图写入 dist/Screenshots，包括 1320 × 860 和 960 × 640 两种尺寸。测试不需要 Rust、Hub、API 密钥或助手账户。
