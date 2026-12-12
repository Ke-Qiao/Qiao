# Qiao macOS 原生客户端

## 快速上手（普通用户）

1. 在 Mac 上打开 `Qiao.app`，按 ⌘N 打开「新建运行」。首次使用可照[安装与登录指南](../../docs/getting-started.md)准备助手。
2. 从访达把普通文件夹或 Git 项目拖到「项目文件夹」一栏。也可以点右边的「选择…」。
3. 写下想看到的结果，例如「把价目表里的价格排齐，让我在手机上也能读」。保留「自主编排」，点「自主编排并运行」。

默认使用标准模式。完成后点「查看交付报告」，先读「人话总结」里的验收步骤，再决定是否保存。切到「专业报告」可以看实际改了哪些文件、做过哪些检查。点「复制给 Gemini 解读」，再到 Gemini 粘贴并发送，就能继续提问。想查看分支和测试命令，可在「设置 → 常规」打开「开发者模式」。[普通文件夹的备份、撤销与常见问题](../../docs/getting-started.md)

基于 Swift 6 与 SwiftUI 构建的 macOS 15+ 原生客户端。运行控制通过 `qiao --db <路径> api` 本地 JSON 协议完成。主页以只读方式发现本机 Agent 的项目和会话。

## 桌面接单

在设置中搜索「桌面接单」，可注册 Antigravity App 的接单服务并测试自动领取和浏览器交互。在新建运行中选择「AGY 桌面」，或在自定义编排里为单个桌面节点指定所需的宿主工具。旧模板的 `agy` 保留原聊天流程。Codex 和 Claude 桌面另需接单触发器。详见[连接与验收指南](../../docs/desktop-agents.md)。

## 环境要求

- macOS 15.0 (Sequoia) 或更高版本
- Swift 6.0+（Command Line Tools 或 Xcode 16+）
- 已构建的 `qiao` Rust 可执行文件

## 开发构建与测试

在仓库根目录先构建后端 CLI，再构建或测试 macOS 客户端：

```sh
cargo build --locked
swift build --package-path apps/macos
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer QIAO_BIN="$PWD/target/debug/qiao" xcrun swift test --package-path apps/macos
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

- **侧栏**默认自动加入 `~/Library/Application Support/Qiao/Runs` 中的 CLI 运行。首次出现的项目和独立收件箱也会显示。在「设置 → 会话发现」关闭「自动导入运行到侧栏」后，可从项目旁的「未导入」列表手动选择。忽略或从侧栏移除的运行会保留这个选择。`⌘O` 可打开外部数据库。
- **Worker 代理**在「设置 → 代理与服务」中配置。可以跟随环境、显式直连，或填写代理 URL 和可选的 `NO_PROXY`。设置应用到新启动的后台进程。选择「恢复默认」后，后端读取自身的环境与操作者的 `config.toml`。
- **流程**从左到右显示 Git 基线、执行阶段与合入闸口。同一阶段的并行任务上下排列。方向键左右切换阶段，上下切换分支。
- **活动**：把事件流写成一句句人话的时间线。
- **检查器**：按「需要你处理的事 → 结果 → 指令 → 请求修改」排序；变更页内含差异与测试日志，可在独立窗口查看完整差异。
- **新建运行**默认选中「自主编排」。选好仓库后，AGY CLI 负责拆任务和汇报，默认可向 Codex、Claude Code 和 AGY CLI 派出最多 3 项编码子任务。在新建运行或主页展开「派发设置」，即可限制本次的编码助手和子任务数。没有仓库时，AGY CLI 直接交付文本。需要手动安排阶段或导入管线时，选择「自定义编排」。有集成节点且立即启动时需提供集成检查。在原聊天领单时选择「AGY 原聊天」。
- **存为管线模板**会取回新运行最初提交的配置。旧运行根据已有任务记录还原，复用前请核对服务配置、模型和派单规则。
- **主页和侧栏**提供原会话入口。Codex 和 Claude Code 使用会话编号继续。AGY 会复制会话标题并打开桌面应用，按 `⌘K` 后粘贴标题即可查找。也可以通过会话的右键菜单在 Qiao 新建运行。

## 在原运行里继续工作

- 在独立收件箱的运行菜单中选「追加任务」，可以把新任务交给另一个 MCP 角色。已取消的运行和已经提交的管线会关闭此入口。
- 从设置中选择模型目录来源，可沿用环境配置、使用原生 CLI、选择本机 Magpie 或指定 JSON 文件。检查器按角色显示可选模型。重试可以沿用上一次选择，也可以换模型。
- 回收中断任务前，在检查器核对该次尝试的工作目录、提交和已记录的进程。后台会重新检查进程身份。只有核对过的尝试可以重派。如果任务已经重新排队、后台启动失败，可在同一运行里恢复后台。
- 打开外部 SQLite 运行后，从侧栏移除它会保留原数据库和任务。托管运行若在本地任务执行中被取消，无法确认进程已退出时，工作台会保留工作目录，并提示归档。
