# 跨平台异构节点并发驱动需求说明（macOS 控制面 + Windows / Linux 执行节点）

- **状态**：需求定义（待架构设计）
- **记录日期**：2026-11-23
- **适用基线**：`qiao` SQLite v5 服务契约基线（见 `docs/implementation-plan.md`、`docs/service-phase1-acceptance.md`）

---

## 1. 背景与一句话需求定义

当前 Qiao 将控制面（SQLite 运行账本、DAG 调度、Git worktree 管理、审批合入）与原生 CLI 执行面（`codex`、`claude` 子进程）耦合在同一台宿主机上。

**核心需求**：支持**跨平台异构节点同时驱动**——操作者在 **macOS**（CLI 或 `apps/macos` 桌面端）统一下派和管控整条协作管线，管线中的 `codex`（及后续可扩展的原生编码节点）可以同时在远端 **Windows** 或 **Linux** 机器上并行执行，并将代码改动、实时活动日志、Token 用量与执行状态回传至 macOS 控制面完成集成测试、汇报与审批合入。

---

## 2. 核心目标场景

### 场景 A：macOS 编排 + 单远端平台卸载执行
1. 用户在 macOS 上对本地 Git 仓库提交管线需求；
2. `agy` 在 macOS 上完成拆单规划（`plan`）；
3. `claude` 在 macOS 本地执行前端任务，同时 `codex` 节点被调度到一台 **Linux** 或 **Windows** 工作机上执行后端/系统层任务；
4. 远端 `codex` 完成后，改动回到控制面与另一侧提交合并，进入 `integrator` 测试与 `agy` 汇报，最终由用户在 macOS 上 `review` 并 `approve` 快进合入。

### 场景 B：单次运行内多平台同时驱动（macOS + Windows + Linux 并行）
1. 针对跨平台软件项目，AGY 拆出并行开发任务（例如：节点 1 在 Windows 上实现并自测 Windows 适配层，节点 2 在 Linux 上实现并自测 Linux 适配层，或两个通用 `codex` 任务分摊到两台不同系统的算力机）；
2. macOS 控制面在同一运行（同一个 `run.sqlite`）中**同时驱动** Windows 上的 `codex` 与 Linux 上的 `codex`；
3. 任意一侧的执行进度（`activity`）、模型信息、失败原因互不阻塞；两侧均成功交付候选改动后触发下游节点。

### 场景 C：单边重试、定向返工（Revise）与运行取消（Cancel）
1. 若 Windows 上的 `codex` 失败，而 Linux/macOS 分支已成功：用户可在 macOS 执行 `retry`（含切换模型），保留已成功分支提交，仅重跑失败的远端节点；
2. 用户在 `review` 阶段对远端 `codex` 节点发起 `revise` 时，远端新一次尝试必须从该节点上一轮已完成提交继续修改，而非退回初始基线；
3. 用户在 macOS 执行 `cancel` 或触发硬超时（`max_wall_time_secs`）时，远端 Windows / Linux 上的 Worker 必须可靠终止对应的 `codex` 及其全部后代子进程，且在确认旧执行者停止前拒绝破坏性的重复重派。

---

## 3. 明确拆解的功能与非功能需求

### R1. 控制面与执行面解耦（Single Control Plane, Heterogeneous Workers）
- **唯一真相源**：`run.sqlite`、任务图状态机、事件游标、审查版本号（`review_revision`）以及最终更新用户分支的 `approve.lock` 唯一驻留在 **macOS 控制端**。
- **无共享磁盘假设**：严禁依赖 SMB / NFS / 同步网盘跨机器共享同一个 SQLite 文件或同一个 Git 工作目录。跨机器交互必须通过显式的网络传输协议与契约完成。
- **向后兼容本机模式**：未配置远端节点时，macOS 单机本地运行 `codex` / `claude` 的现有体验与测试契约保持不变。

### R2. 节点注册、平台能力声明与任务路由（Platform-Aware Routing）
- **节点元数据声明**：每个执行节点（本地或远端 Worker）需上报稳定的节点标识（`node_id`/`host_id`）、操作系统与架构（`macos` / `linux` / `windows` + `aarch64` / `x86_64`）、已发现的可执行 Agent（如 `codex`）、可选标签（labels）及当前在线/负载状态。
- **两种派单匹配模式**：
  1. **平台无关派单**：节点仅声明 `"agent": "codex"`，可由任意在线且满足权限的本机或远端 `codex` Worker 领取；
  2. **平台/节点亲和派单**：静态管线模板（如 `examples/team.json`）及动态规划输出（`examples/dispatch.json`）支持声明执行约束（例如要求 `os = "windows"`、`os = "linux"` 或指定特定节点标签），防止需要特定系统编译环境的任务被错误操作系统领取。
- **可诊断性**：`qiao doctor` / `qiao inventory` 及 `apps/macos` 界面能够清晰列出已连接的远端 Worker 节点、所属平台、可用 Agent 与会话健康状态。

### R3. 远端工作区物化与跨平台 Git 产物回传（Workspace & Git Fidelity）
- **真实本地工作目录**：与纯云端补丁型 Agent 不同，原生 `codex exec --sandbox workspace-write` 需要一个真实的本地文件系统目录来读取代码、修改文件并在沙箱内运行本地检查命令。远端 Windows / Linux Worker 必须在各自本机临时目录为每次 `(task_id, attempt)` 物化隔离工作区。
- **精确基线绑定**：物化的工作区必须严格对齐本次任务契约绑定的 `origin_base_commit_oid`（或在 `revise` 时对齐上一轮尝试的候选提交），并遵守 `ExportPolicy` 敏感文件过滤规则（`DEFAULT_EXPORT_POLICY_TOML`）。
- **跨平台 Git 一致性保护**：
  - 严防 Windows `core.autocrlf` 导致全仓 CRLF/LF 换行符污染 diff；
  - 妥善处理 Windows 文件系统缺失 POSIX 可执行位（`100755` -> `100644`）与符号链接差异，避免未改动文件的权限位被意外改写；
  - 妥善处理 Windows / macOS 默认大小写不敏感与 Linux 大小写敏感带来的路径冲突，以及路径分隔符（`\` vs `/`）归一化；
  - 回传产物在 macOS 控制端落地为可验证的 `GitCandidate`（完整候选提交 OID 或经 `frozen_git` 校验生成的提交），无缝衔接现有的 `integrator` 三方合并与 `review` 流程。

### R4. 跨平台进程监管、租约续期与故障恢复（Liveness, Lease & Process Tree）
- **双层存活模型**：
  - **跨机层（控制面 <-> Worker）**：复用并对接 `qiao-core` 已有的单调租约与两阶段提交机制（`ClaimedLeaseView`、`claim_seq`、`lease_ttl_secs`、`deadline_at_ms`、`HeartbeatOwner::SessionSupervisor`、F1–F5 恢复不变量）；网络中断且租约过期后，控制面确保旧租约无法再晚到覆盖（stale write fencing）。
  - **本机层（Worker 内部）**：
    - **Linux**：沿用现有的独立 Session（`setsid`）+ PGID + `/proc` 进程树核验与清理；
    - **Windows**：实现基于 **Windows Job Object**（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）的进程树强绑定与原子清理，并结合 `(PID, ProcessCreationTime, HostBootId)` 防止 PID 复用误判；同时兼容 Windows 上 `codex` 的实际安装形态（如 npm 生成的 `codex.cmd` 包装脚本、原生 `.exe` 或指定路径覆盖 `QIAO_CODEX_BIN`）。

### R5. 实时活动流、模型控制与桌面端体验对齐（Observability & Model Parity）
- **实时活动与用量**：远端 `codex` 标准输出产生的 JSONL 事件流需准实时回传至控制面，驱动现有的 `activity` 游标读取与 `usage` Token 汇总，断线重连后不丢已落盘进度且不破坏幂等性。
- **远端模型目录与选模校验**：`models codex`、`model-policy manual`、`select-model` 与 `retry --model` 需能针对目标远端 Worker 校验模型可用性（或汇总各节点可见模型目录），避免 macOS 本机未装 Codex 时无法给远端 Windows/Linux 节点选模。

### R6. 安全与凭证边界（Security & Credential Isolation）
- **执行鉴权**：远端 Worker 接入控制面必须使用可吊销的服务凭证（对接 `qiao-core` 的 `service_token` + 每次领取绑定的 `claim_token`），遵循最小权限交集（`OperatorCeiling ∩ Capability ∩ Grant ∩ TaskContract`）。
- **密钥不跨机裸奔**：OpenAI / Codex 登录态、API Key 或本地代理配置保留在 Windows / Linux Worker 本机环境中；macOS 控制面只下发任务指令、选定模型标识与脱敏代码快照/Git 对象，不下发模型厂商密钥。

---

## 4. 现有代码库基线与待解耦点（供设计 Agent 参考）

### 4.1 已具备、应直接复用的底座
1. **四层服务契约与权限交集**（`crates/core/src/contracts.rs`）：已定义 `ServiceCapability`、`AdapterBinding`（含 `ExecutionLocus`、`TransportKind`、`WakeupMode`、`HeartbeatOwner`、`ModelControl`）、`OperatorCeiling`、`RunAuthorization` 与 `TaskContract`。
2. **SQLite v5 租约与两阶段提交状态机**（`crates/core/src/state_machine.rs`、`docs/service-phase1-acceptance.md`）：已实现并验收 F1–F8（单调 `claim_seq`、硬截止时间、终态收据重放、两阶段提交恢复、版本固定审批）。
3. **无索引对象级 Git 操作与导出策略**（`crates/core/src/frozen_git.rs`、`crates/core/src/export.rs`）：已具备脱离宿主工作区索引的 Git 树读取、补丁校验与敏感文件脱敏能力。

### 4.2 当前阻塞跨平台驱动的硬耦合点
1. **Codex 服务契约写死本机直起**（`crates/core/src/contracts.rs` 中 `spec_codex()`）：固定为 `ExecutionLocus::LocalProcess` + `TransportKind::NativeCli` + `HeartbeatOwner::None`，且 `RegisteredService::validate()` 限制 `NativeCli` 只能走无租约的本机 `NativeLineage`。
2. **调度器直接打开本地 SQLite 与本地目录**（`crates/cli/src/runner.rs`、`crates/cli/src/background.rs`、`crates/cli/src/git.rs`）：`runner::native()` 假设自己与 SQLite 数据库、目标 Git 仓库、worktree 在同一文件系统内。
3. **Agent 执行层强依赖 Unix 系统调用**（`crates/agents/src/process.rs`、`crates/agents/src/discovery.rs`）：直接使用 `nix::sys::signal::killpg`、`setsid`、`std::os::unix::fs::PermissionsExt`，无法在 `windows-msvc` 目标下编译，也未处理 Windows 的 `PATHEXT`（`.exe`/`.cmd`）。
4. **核心库与 CLI 中的 Unix 文件/路径假设**（`crates/core/src/state_machine.rs`、`crates/core/src/frozen_git.rs`、`crates/cli/src/process_tree.rs`）：存在 `std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt}`、`frozen_git.rs` 硬编码 Unix `PATH` 与 `/dev/null`，以及 `process_tree` 仅实现了 `macos` 和 `linux` 模块。
5. **模板与规划协议缺少平台/节点亲和字段**（`crates/core/src/pipeline.rs`、`crates/core/src/dispatch.rs`）：节点仅有 `agent` 角色名，尚无法区分“任意平台的 `codex`”与“必须在 Windows / Linux 上运行的 `codex`”。

---

## 5. 明确的非目标（V1 不做，避免过度设计）

1. **不做分布式多主控制面**：不引入外部数据库（PostgreSQL/Redis）或分布式共识协议；每次运行的控制面仍然是发起任务的 macOS 实例上的单个 SQLite 库。
2. **不做 Windows / Linux 桌面 GUI**：`apps/macos` 保持 macOS 原生客户端定位；Windows 与 Linux 仅需编译和运行无界面 Rust 二进制（如 `qiao-worker` 或 `qiao worker ...` 子命令）。
3. **不强求跨机进程热迁移**：节点在执行中途宕机时，通过租约超时/回收并在原节点或兼容节点发起新 `attempt` 恢复，不做运行中内存/容器状态迁移。

---

## 6. 交给架构设计 Agent 重点拍板的决策项

请架构设计 Agent 在输出架构方案时，对以下四个核心问题给出明确选型、权衡依据与协议设计：

1. **跨机通信拓扑与传输协议（Transport & Discovery）**
   - 方案对比：**Worker 主动连入 macOS 控制端暴露的受控 HTTP / WebSocket / MCP Streamable HTTP 端点** vs. **macOS 控制端通过 SSH 按需连接并驱动远端 `qiao worker stdio`**（特别是在 Windows 作为被控端时，OpenSSH / 局域网直连 / Tailscale 组网的易用性与防火墙穿透权衡）。
2. **远端代码工作区同步协议（Workspace Sync & Candidate Transport）**
   - 方案对比：**Git Bundle / 受控 Git Fetch + Push（完整携带基础树与提交对象，天然保留文件模式与历史，便于远端 Codex 运行 `git diff`/`git status`）** vs. **快照压缩流下发 + Unified Diff (`GitPatch`) 回传**，以及在 Windows 上强制注入哪些 Git 配置（如 `-c core.autocrlf=false -c core.filemode=false`）。
3. **节点路由与服务建模方式（Service Identity vs. Node Selector）**
   - 方案对比：是将不同机器建模为**带平台属性的工作节点池（同一逻辑服务 `codex` + 任务级 `platform`/`selector` 约束）**，还是建模为**独立命名的注册服务实例（如 `codex-win`、`codex-linux`）**，抑或底层统一为“服务 + 节点标签选择器”？
4. **集成测试（`integrator`）与 Windows Codex 宿主形态边界**
   - V1 中 `integrator` 是否仍固定在 macOS 控制端执行，还是同步支持将集成验证命令派发到指定平台节点运行（当代码必须在 Windows/Linux 编译测试时尤为关键）？
   - Windows 端原生支持范围：优先支持 **Windows 原生环境（PowerShell/CMD 下的 `codex` + Job Object）**、**WSL2**，还是两者同时作为一等公民？

---

## 7. 架构验收标准（Definition of Done for Design）

架构设计输出应至少包含：
1. **Workspace / Crate 拆分与跨平台编译边界**：明确哪些 crate（如 `qiao-agents`、新增 `qiao-worker` 或协议 crate）必须在 `aarch64-apple-darwin`、`x86_64-unknown-linux-gnu`、`aarch64-unknown-linux-gnu`、`x86_64-pc-windows-msvc` 下零警告通过编译。
2. **协议与状态机时序图**：覆盖 Worker 注册握手 -> 领取任务与物化工作区 -> 心跳续租与实时 `activity` 流上报 -> 两阶段提交候选 Git 改动 -> 取消/断线/超时恢复的完整时序。
3. **数据模型与配置变更清单**：SQLite schema 演进、管线模板 JSON 扩展字段（向后兼容旧模板）、CLI 与 `docs/backend-api.md` 新增/扩展接口。
4. **分阶段施工拆解（Phased Rollout）**：给出可独立编译、独立自动化测试验收的迭代切片（例如：先完成跨平台编译解耦与本地 Loopback Worker 回环测试，再接入 Linux/Windows 实机端到端验收）。
