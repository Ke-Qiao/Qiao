# Qiao macOS 原生客户端

基于 Swift 6 与 SwiftUI 构建的 macOS 15+ 原生客户端，遵循 Apple Human Interface Guidelines 并采用系统标准控件样式。客户端不直接读写 SQLite 或管理工作进程信号，全部操作通过 `qiao --db <路径> api` 本地行分隔 JSON 协议（v1）完成。

## 环境要求

- macOS 15.0 (Sequoia) 或更高版本
- Swift 6.0+（Command Line Tools 或 Xcode 16+）
- 已构建的 `qiao` Rust 可执行文件

## 开发构建与测试

在仓库根目录先构建后端 CLI，再构建或测试 macOS 客户端：

```sh
cargo build --locked
swift build --package-path apps/macos
swift test --package-path apps/macos
```

开发调试可直接启动可执行程序（会自动定位工作区 `target/release/qiao` 或 `target/debug/qiao`）：

```sh
swift run --package-path apps/macos Qiao
```

也可直接在 Xcode 中打开 `apps/macos/Package.swift`。

## 界面快照

`qiao-snapshots` 用内置的演示运行离屏渲染真实窗口，生成浅色与深色两套 PNG，便于在改动界面后直接对比效果，无需启动真实运行：

```sh
swift run --package-path apps/macos qiao-snapshots /tmp/qiao-snapshots
```

演示数据位于 `Sources/QiaoUI/DemoData.swift`，与线上客户端使用同一套协议模型解码。

## 打包独立应用 (`Qiao.app`)

执行打包脚本会编译 Release 版 `qiao` 与 Swift 客户端，将后端内嵌至 `Qiao.app/Contents/Helpers/qiao`，并完成本机签名与严格校验：

```sh
./apps/macos/scripts/build-app.sh
open apps/macos/dist/Qiao.app
```

## 界面结构

- **侧栏**按项目列出运行，也可置顶、归档、左右分栏或在独立窗口打开。托管运行存放在 `~/Library/Application Support/Qiao/Runs`，`⌘O` 可打开外部 `.sqlite`。
- **流程**：一条纵向的桥。顶部是 Git 基线，中间是规划、并行编码、集成与汇报，底部是合入闸口。动态派发尚未展开时显示虚线占位；返工预览时受影响的节点以橙色虚线标出。测试通过后，底部浮出合入栏。
- **活动**：把事件流写成一句句人话的时间线。
- **检查器**：按「需要你处理的事 → 结果 → 指令 → 请求修改」排序；变更页内含差异与测试日志，可在独立窗口查看完整差异。
- **新建运行**：一个大输入框写需求，三种编排方式以卡片选择，仓库支持拖放，其余选项折叠在「更多选项」里。

## 在原运行里继续工作

- 在独立收件箱的运行菜单中选「追加任务」，可以把新任务交给另一个 MCP 角色。已取消的运行和已经提交的管线会关闭此入口。
- 从设置中选择模型目录来源，可沿用环境配置、使用原生 CLI、选择本机 Magpie 或指定 JSON 文件。检查器按角色显示可选模型。重试可以沿用上一次选择，也可以换模型。
- 回收中断任务前，在检查器核对该次尝试的工作目录、提交和已记录的进程。后台会重新检查进程身份。只有核对过的尝试可以重派。如果任务已经重新排队、后台启动失败，可在同一运行里恢复后台。
- 打开外部 SQLite 运行后，从侧栏移除它会保留原数据库和任务。托管运行若在本地任务执行中被取消，无法确认进程已退出时，工作台会保留工作目录，并提示归档。
