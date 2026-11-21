# Qiao 桌面查看器

在 macOS 上打开已有 Qiao 运行数据库，查看节点间的依赖、当前状态、原始指令与执行结果。点击任务卡片查看详情，点击上游任务编号可返回该任务。刷新按钮重新读取数据库。查看器以 SQLite 只读连接打开文件。

## 运行

在项目根目录执行以下命令。首次构建需要 Rust、Xcode Command Line Tools 以及下载 Cargo 依赖的网络连接。

```sh
cargo run --locked --manifest-path apps/desktop/src-tauri/Cargo.toml
```

在窗口点“打开数据库”，或在启动时指定路径。

```sh
cargo run --locked --manifest-path apps/desktop/src-tauri/Cargo.toml -- --db /absolute/path/to/run.sqlite
```

界面与字体回退均在本机提供。桌面应用使用独立 Cargo 锁文件，HTML、CSS 和 JavaScript 编译时直接嵌入应用。已缓存依赖后可加 `--offline` 构建。可执行文件位于 `apps/desktop/src-tauri/target/debug/qiao-desktop`。

## 生成可双击的 macOS 应用

从项目根目录进入桌面目录，用官方 Tauri CLI 生成 app bundle，再用 macOS 自带的 codesign 为这份本机调试包做临时签名。

```sh
cd apps/desktop
npx --yes @tauri-apps/cli@2 build --debug --bundles app
codesign --force --sign - src-tauri/target/debug/bundle/macos/Qiao.app
codesign --verify --strict src-tauri/target/debug/bundle/macos/Qiao.app
open src-tauri/target/debug/bundle/macos/Qiao.app
```

该签名只用于本机运行。对外分发的开发者签名、公证及安装包尚待制作。

## 首版范围

当前界面用于查看与手动刷新。创建或编辑管线、执行工作器、跑集成检查及批准合入使用主项目的 `qiao` 命令行。每个节点显示数据库保存的内容，模型终端实时输出和用量统计尚未接入。窗口启动不会自动打开上次的数据库。

## 验证

```sh
cargo test --locked --manifest-path apps/desktop/src-tauri/Cargo.toml
```

测试用临时 Qiao 数据库提交有依赖的两节点管线，领取并完成第一项任务，检查查看器读取到的依赖、状态、结果与领取凭据的隐藏行为。
