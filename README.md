# Qiao 本地多 Agent 工作台

## 快速上手（普通用户）

1. 在 Mac 上打开 `Qiao.app`，按 ⌘N 打开「新建运行」。第一次用，先按[入门指南](docs/getting-started.md)安装并登录要用的助手。
2. 把要修改的文件夹从访达拖到「项目文件夹」一栏，或点「选择…」。普通文件夹和 Git 项目都可以。
3. 用自己的话说想改什么，例如「让首页在手机上能看清，电话号码可以点」。保留「自主编排」，点「自主编排并运行」。

标准模式会用日常语言显示进度。完成后点「查看交付报告」读「人话总结」，按里面的步骤验收，再决定是否保存。「专业报告」列出改动和检查详情。点「复制给 Gemini 解读」，再去自己的 Gemini 聊天粘贴并发送。需要看分支或测试命令时，可在「设置 → 常规」打开「开发者模式」。[文件备份、撤销与常见问题](docs/getting-started.md)

Qiao 可以在普通文件夹或 Git 仓库上工作。默认由 Antigravity CLI（AGY）规划，按任务选择 Codex 或其他获准的 Agent 实现。Qiao 在隔离副本中合并并检查改动，AGY 给出人话总结和专业技术报告。三个 CLI 共用同一执行器，都可以规划、派工、编码、审查或汇报。编译、派单和测试都可在没有 hcom 和 Magpie 服务的环境中进行。

## 在 Qiao 直接派给桌面助手

首次连接支持 Sidecars 的 Antigravity App 后，选择「AGY 桌面」即可让 Qiao 自动开启对话、交付任务并收回结果。无需在宿主再发一次领取消息。可让桌面助手负责整项工作，也可保留 CLI 编码，在合并后单独安排浏览器验收。工具可用性和授权由宿主管理。Codex 和 Claude 桌面接单目前需要另配触发器。

[首次连接、接单测试与返工](docs/desktop-agents.md) · [桌面编码及浏览器验收模板](examples/agy-app.json) · [可选的 Codex 事件服务](plugins/qiao-events/README.md)

## 构建

需要 Rust、Cargo 和 Git。首发目标为 macOS。原生模型任务使用操作者已配置的 CLI 和额度，自动化测试只使用本地测试进程和临时仓库。

```sh
cargo build --locked
cargo test --locked --workspace
./target/debug/qiao doctor
```

`doctor` 检查 Git、AGY（`agy-cli` / `agy`）、Claude、Codex 和运行库的 `0700` 权限。可用 `QIAO_AGY_BIN`、`QIAO_CODEX_BIN`、`QIAO_CLAUDE_BIN` 指定对应 CLI 的绝对路径。`--check-auth` 使用 Codex 和 Claude 的本地登录状态命令；AGY 原生任务需要官方 Antigravity CLI 1.5.18 或更新版本，以使用其文件和工具权限控制，登录由官方 CLI 与宿主管理。用 `qiao setup cursor --dry-run` 预览统一 MCP 配置，用 `--write` 写入宿主。[官方安装说明](https://antigravity.google/docs/getting-started?tab=cli) · [第三方调用政策](https://antigravity.google/terms) · [运行库、插件和四种宿主的接入方式](docs/plugin.md)

macOS 原生客户端单独构建，见[macOS 客户端说明](apps/macos/README.md)。

**在 AGY 原聊天里做前端或后端。** 将实现节点的 Agent 设为 `agy`（原聊天），角色设为编码（`"role":"code"`），给节点起一个好认的名字，例如 `backend`。在官方 AGY 聊天里点名这次运行和节点后，AGY 通过 MCP 拿到独立 Git 工作目录，改代码、测试并交回实际变更。原聊天可用同一张领取凭据调用 `code_status`，确认交付是否入库，并查看 Qiao 独立复测的状态和提交号。[编码模板](examples/agy-code.json) · [连接与点名示例](docs/plugin.md#在原聊天中完成编码任务)

### Windows 桌面客户端

在 Windows x64 上安装 .NET 8 SDK、Rust 和 Git 后，从仓库根目录运行以下 PowerShell 命令。

~~~powershell
.\apps\windows\build.ps1 -Test
.\apps\windows\dist\Desktop\Qiao.Desktop.exe
~~~

桌面版可在本机运行助手、审阅差异并保存到项目。需要接受其他机器的任务时，打开「设置 → 算力节点 → 开启协作待机」。[Windows 客户端说明](apps/windows/README.md)介绍了发布包、命令行工具配置、配对和离线构建。

### 交叉编译 Linux 和 Windows 后端

在 macOS 上可构建两个 Linux 完整后端（CLI、Hub、Worker）和一个 Windows x86-64 Worker。已验证的工具组合是 Rust 1.94.1、Zig 0.17.1 和 cargo-zigbuild 0.24.1。离线构建需要预先缓存 `Cargo.lock` 中的依赖。

```sh
# 准备工具链时运行一次
rustup target add x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu x86_64-pc-windows-gnu

scripts/build-cross.sh --offline
(cd "${CARGO_TARGET_DIR:-target}/dist" && shasum -a 256 -c SHA256SUMS.txt)
```

脚本将 Zig 缓存和临时文件放在 Cargo 构建目录的 `.zig-cache/` 下，按目标生成 `<目标>/qiao` 或 `<目标>/qiao.exe`，用 `file` 核对格式后写入校验清单。用 `--targets` 指定逗号分隔的目标，用 `--out-dir` 更改交付目录。安装 `x86_64-pc-windows-msvc` 后可加 `--check-msvc` 检查 MSVC 编译。

Linux 构建指定 glibc 2.28，内置 SQLite。Linux 上验证 Git 包需要系统提供 zlib 1.2.9 或更新版本（`libz.so.1`），Hub 的 TLS 连接使用 OpenSSL 3（`libssl.so.3`）。

### 零命令连接局域网 / 跨网工作机

在另一台 macOS、Linux 或 Windows 工作机上无需手动复制配对 URI，直接启动：

```sh
# 同 Wi-Fi 自动发现 + 生成直连协助码（Windows 运行 qiao.exe worker up）
qiao worker up --name win-build --labels msvc

# 控制端扫描并连接（也可在 macOS Qiao.app 的「设置 → 工作机」一键扫描连接）
qiao hub scan
qiao hub connect-lan <IP> <OFFER_PORT>

# 跨网 / NAT 穿透：部署零信任盲中继（中继永不解密 TLS，不接触明文安全码）
qiao relay start --bind 0.0.0.0:7445 --background
qiao hub start --bind 0.0.0.0:7443 --relay <RELAY_HOST:7445> --background
qiao worker up --relay <RELAY_HOST:7445>
qiao hub connect-assist QIAO-482917305-K7M4P9 --relay <RELAY_HOST:7445>
```

桌面客户端集成可使用 `qiao worker up --json-events`（通过 stdout 输出 NDJSON 生命周期事件、通过 stdin 确认或拒绝配对）。完整接口说明见[工作节点与中继接口](docs/backend-api.md#配对轮换和节点清单)。

## 先接一项任务

下面的例子直接启动官方 AGY 做一个文本任务。Qiao 在临时空目录里执行，无需 Git 项目。用 `agy-cli` 指定原生执行器，旧模板的 `agy` 继续投递到原聊天。[原聊天 MCP 接入说明](docs/plugin.md)

```sh
QIAO="$PWD/target/debug/qiao"
RUN_DIR="$(mktemp -d)"
"$QIAO" --db "$RUN_DIR/run.sqlite" submit --agent agy-cli "请给服务状态页写两条验收条件"
"$QIAO" --db "$RUN_DIR/run.sqlite" drive --work-dir "$RUN_DIR/work"
```

## 运行一个协作项目

把 `PROJECT` 换成项目文件夹的绝对路径。普通文件夹也可以直接选用。每次运行使用新的数据库，数据库和工作副本放在项目之外。

```sh
QIAO="$PWD/target/debug/qiao"
PROJECT=/absolute/path/to/project
RUN_DIR="$(mktemp -d)"
DB="$RUN_DIR/run.sqlite"

"$QIAO" --db "$DB" submit-auto --project "$PROJECT" "实现服务状态页"
"$QIAO" --db "$DB" start
```

启动后，后台自动派工并识别项目测试。没有测试配置时，集成器检查合并和文件完整性，并把结果交给 AGY 汇报。关闭终端后仍会继续运行。普通文件夹在批准交付时才会更新，也可将结果导出到新文件夹。[检查方式、交付与备份](docs/backend-api.md#普通文件夹与自动检查)

```sh
"$QIAO" --db "$DB" snapshot
"$QIAO" --db "$DB" events --after 0 --limit 100
"$QIAO" --db "$DB" attempts 2
```

编码任务还在执行时就可以查询它的进度。以下示例使用任务 2 的第一次尝试；实际编号由本次管线返回。`activity` 的 `next_cursor` 可作为下次查询的 `--after`，关闭客户端再打开也能接着读。`usage` 按 Agent 汇总各次尝试实际报告的 token，缺失值显示为 `null`。

```sh
"$QIAO" --db "$DB" activity 2 --attempt 1
"$QIAO" --db "$DB" usage
```

集成测试进行中或失败后，执行 `qiao --db "$DB" check-log "$TEST_TASK" --attempt 1 --raw` 可直接看到第一页测试输出。省略 `--raw` 可取得下一页的字节位置，传入 `--offset` 接着读。重试后的输出使用新的尝试编号，第一次失败的日志仍可独立查看。[活动、用量与日志接口](docs/backend-api.md#排查一次运行)

同一个项目有多个运行时，下面的命令从指定目录列出它们的任务状态、后台状态、在线 MCP 会话数和用量。目录可以是桌面客户端的 `Runs`，也可以是你自己保存运行数据库的父目录。

```sh
"$QIAO" project-runs --project "$PROJECT" --library "$RUNS_DIR"
```

未指定数据库路径时，Qiao 在当前仓库的 Git 管理目录中使用 `qiao/run.sqlite`，普通文件夹则使用 Qiao 私有的运行库。跨进程和桌面插件推荐传入同一个绝对路径。

默认模板提交时会返回节点名称与编号的对应表。整次运行完成后，用 `review <集成节点编号>` 查看补丁和测试日志。下面的 `--expect` 和 `--review-revision` 必须分别取自**同一份审查回复**的 `commit` 和 `review_revision`；若版本为 `null`，该结果还不能批准。

```sh
"$QIAO" --db "$DB" approve --project "$PROJECT" --task <集成节点编号> --expect <完整候选提交号> --review-revision <审查版本号>
```

## 失败时如何继续

- `status <编号>` 显示失败原因。同一运行中只需重试失败的任务。另一边的提交会保留，集成节点等两边都成功后再运行。重排后执行 `qiao --db "$DB" resume`，后台会沿用上次的工作目录和测试命令。若后台仍在执行，这条命令返回当前进程。
- 想换模型时，先用 `qiao models agy-cli`、`qiao models claude` 或 `qiao models codex` 查看对应执行器的选项。从 `attempts` 读取失败尝试编号，例如 `qiao --db "$DB" retry 5 --expected-attempt 1 --model "$CHOSEN_MODEL"`。用 `--default-model` 可以改回原生默认值。
- 如果 `driver` 显示 `interrupted`，对原库执行 `qiao --db "$DB" resume`。若提示任务失去执行者，用 `attempts <编号>` 找到旧工作目录，核对 Git 现场。决定重做时执行 `retry <编号> --abandon-claim --expected-attempt <尝试编号>`。后端会核对原生 CLI 和子进程。旧进程仍在运行或身份无法核实时，原领取继续有效。重试获准后再 `resume`，成功一侧保留原提交。[仅后台退出](docs/driver-crash-recovery.md) · [核对半成品](docs/lost-worker-recovery.md) · [存活子进程阻止重派](docs/native-retry-guard.md)
- Git 或测试失败时，保留工作目录与已有日志供检查。合入要求当前目标分支、基线、候选提交和测试记录一致，并且用户工作区干净。
- 数据库和工作目录属于运行保留物，直到操作者自行清理。运行 `cancel` 可取消尚未完成的工作。`drive` 仍可在前台执行，与后台执行器相互排他。其他 Agent 会话由其 MCP 宿主主动领取任务。

审查时也可以只退回一个已完成的开发任务。先用 `review` 取得它的尝试编号，再执行下面两条命令。集成和 AGY 汇报会针对新提交重新进行，批准时使用新审查回复的完整提交号和版本，即使提交号没有变化。

```sh
"$QIAO" --db "$DB" revise "$TASK" --expected-attempt "$ATTEMPT" "$FEEDBACK"
"$QIAO" --db "$DB" resume
```

要给这次返工换模型，可在 `revise` 上同时传 `--model "$MODEL"` 或 `--default-model`。反馈和选模一起生效，即使后台正在运行，工作进程也会领取到这次选定的模型。[两次真实返工的提交和测试结果](docs/resumed-revisions.md)

用 `run-config` 可查看该运行保存的项目、工作目录与完整测试参数。旧版本创建的运行、仅在前台执行过的运行或复制到新文件的数据库，需要先用显式 `start` 建立自己的后台配置。

客户端通过本地 JSON 协议提交、启动、查询、退回和批准，接口示例见[后端接口 v1](docs/backend-api.md)。

**运行时选模型。** 如果想逐个选择原生任务使用的模型，提交管线后先运行 `qiao --db "$DB" model-policy manual`，再启动后台。用 `model-policy` 查看待选任务，然后执行 `select-model <任务编号> --expected-attempt <尝试编号> --model "$CHOSEN_MODEL"`。为 Codex 或 Claude 使用 Magpie 模型组时，可将控制客户端和执行器的 `QIAO_MAGPIE_BIN` 指向已有 Magpie CLI。每个 Agent 获取各自的可见选项。[接口与目录来源](docs/backend-api.md) · [真实单边重试验收](docs/failed-branch-retry.md)

`submit-auto` 使用 `examples/dispatch.json`。例如，纯后端修复可以只生成一个 Codex 任务。用 `snapshot` 查看新节点和依赖，用 `inventory` 查看当前运行的任务、已连接的 MCP 宿主和本机工具。[动态派单示例](examples/dispatch.json)

[真实运行验收记录](docs/acceptance.md) · [施工方案](docs/implementation-plan.md) · [示例管线](examples/team.json) · [源码复用与许可](docs/upstream.md)
