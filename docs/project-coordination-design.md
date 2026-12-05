# Qiao 项目级并行协作与冲突管理系统架构设计（RFC v1.2 定稿）

- **状态**：RFC v1.2（全部开放策略已拍板冻结，作为 Phase 1–4 实施契约基线）
- **适用范围**：多 Agent 发单准入与工单排程、单 Run 内多 Agent 并行协作、同仓库多 Run 并行协作、以及后续向多机 Worker 池的演进边界
- **对齐代码基线**：
  - 单 Run 引擎与 SQLite v5 状态机：`crates/core/src/state_machine.rs`、`crates/core/src/pipeline.rs`、`crates/core/src/dispatch.rs`、`crates/core/src/inbox.rs`
  - 冲突雷达与实时纠偏：`crates/core/src/radar.rs`、`crates/cli/src/collisions.rs`、`crates/cli/src/steering.rs`
  - 契约锁与冲突调解：`crates/core/src/contract_gate.rs`、`crates/core/src/merge_conflict.rs`、`crates/cli/src/conflict_resolver.rs`、`crates/cli/src/git/conflict.rs`
  - 交付与变基复测：`crates/cli/src/git.rs`、`crates/cli/src/delivery_ext.rs`、`crates/core/src/review_evidence.rs`
  - 项目级状态与 Hub：`crates/core/src/hub_store.rs`、`crates/cli/src/network.rs`、`crates/cli/src/playbook.rs`、`crates/cli/src/project_runs.rs`、`crates/cli/src/gc.rs`
  - 关联文档：[cross-platform-workers-design.md](cross-platform-workers-design.md)、[backend-api.md](backend-api.md)、[implementation-plan.md](implementation-plan.md)

---

## 0. 核心设计目标与不可妥协的工程不变量

### 0.1 核心哲学

> **发单前查态势，准入时定去向，运行中动态协调，事后持续预合并，最终统一排队交付。**

Qiao 的定位不是用粗暴的全局文件锁把多 Agent 退化成串行执行，也不是迫使操作者人肉“一个工单接一个工单地等”。在**最大化并行吞吐**的前提下，通过确定性 Rust 基础设施与按需 AI 研判/调解达成六个目标：

1. 允许多个 Agent / 操作者随时批量提交工单，由 Qiao 自动决定立即并行、排队等待、堆叠或拦截，消除人肉串行派单；
2. 尽量减少重复劳动与无效返工（在消耗 Coding Token 前拦下高重叠/重复/互斥工单）；
3. 在开发过程中尽早暴露真实冲突（而非拖到合并或最终交付才爆雷）；
4. 自动处理可安全合并与可调解的冲突；
5. 绝不丢失任何已产出的有效工作现场；
6. 确保最终落到目标分支的组合代码与通过验证的提交逐字节一致。

### 0.2 六条架构红线（Non-Negotiable Invariants）

1. **零源仓库污染（Zero Repo Pollution）**：项目级协调库、工单池、队列锁、临时集成 worktree 与保留的冲突现场，一律存放在源仓库之外的私有目录（`0700` 目录 / `0600` 文件 / `O_NOFOLLOW`），严格延续 `git::worktree_at` 与 `HubStore` 的隔离边界。
2. **零静默代码改写与审批绑定（Approval & Mediation Integrity）**：
   - 任何经过 AI 冲突调解改写后的提交，**必须强制回到人工复审（`needs_reapproval`）**并附带 `remerge-diff` 与复测日志，绝不静默合入主分支；
   - 仅当重放属于**零文本冲突 + 契约无违约 + 全量集成检查通过**（Clean Replay）且用户显式授权 `approve_to_queue` 时，才允许按项目策略自动推进目标分支。
3. **单 Run 自治与向后兼容（Run Autonomy & Compatibility）**：每个 Run 仍保持独立的 `run.sqlite`；在没有启用或未连接项目协调库时，单 Run 必须能独立运行、审阅、交付和回放；旧版 Pipeline JSON 与 SQLite v5 数据库保持只读与运行兼容。
4. **工单与运行解耦、保护在途沉没成本（Ticket–Run Separation & Incumbent Protection）**：
   - `Run` 保持单一 `base_oid`、单一 `integrator` 与原子审批/回滚边界，**绝不向在途 Run 的 DAG 强塞无关新工单**（延续 [inbox.rs](file:///Users/ke-qiao/Developer/Qiao/crates/core/src/inbox.rs#L422-L433) 与 [view.rs](file:///Users/ke-qiao/Developer/Qiao/crates/core/src/view.rs#L481-L484) 的隔离不变量）；
   - 新工单到来时，默认由**后来者迁就已在途 Run**（避让、排队等待其合入后再唤醒、或显式堆叠），绝不轻易打断或重写已在途 Run 的执行上下文，除非用户显式提权抢占。
5. **乐观并发优先，硬锁严格收敛（Optimistic Parallelism, Narrow Locks）**：`expected_write_paths` 在运行期内仍是软声明，绝不升级为运行期写入禁止；但在**工单准入排程阶段**作为重叠预判与防饥饿预留依据。运行期硬性拦截只作用于 `allowed_write_paths`、已有 `contract_lock_paths`、`exclusive_resources` 逻辑租约以及交付队列门禁。
6. **现场保留与 GC 安全（Preservation & GC Safety）**：越界提交、跨 Run 变基冲突、调解失败或协调器中途崩溃，均不得静默删除 worktree 或丢失已捕获提交；`qiao gc` 必须尊重协调库登记的跨 Run 依赖、等待中工单引用与未决队列现场。

---

## 1. 冲突问题域建模（七类并发冲突）

单靠文件路径重叠只能覆盖冰山一角，且冲突往往在代码还没写之前（多 Agent 各自起草工单时）就已经埋下。本架构按从上游发单到下游交付的完整生命周期统一管理七类冲突：

| 冲突类别 | 典型场景 | Git 能否直接发现 | Qiao 对应责任层 |
| --- | --- | --- | --- |
| **0. 工单/需求前置重叠** | 多个外部 Agent 各自基于同一旧 `HEAD` 发工单，修改同一模块或重复修同一问题 | 不能（尚未有提交） | 上游 `qiao coord brief` 态势板 + 工单池 + 两级准入研判（Tier 1 规则 / Tier 2 按需 AI）+ 自动等待唤醒 |
| **1. 工作区冲突** | 多 Agent 同时写同一工作目录文件 | 部分（脏索引） | 独立 Detached Git Worktree（已具备） |
| **2. 文件路径冲突** | 多任务同时修改 `crates/cli/src/git.rs` | 能（`diff --name-only`） | L1 路径雷达 + `Expected/Allowed Scope` |
| **3. 代码区间/符号冲突** | 多任务改同一函数或相邻行段 | 部分（仅重叠行） | L2 共祖 Hunk 映射 + L3 符号分析 + L4-A `merge-tree` 预合并 |
| **4. 接口契约冲突** | A 改函数签名或返回单位，B 仍按旧契约调用 | 通常不能 | 现有 `ContractGate` 契约锁 + 跨 Run 契约继承 + L4-B 编译测试预合并 |
| **5. 语义逻辑冲突** | A 改毫秒/重试策略，B 引入与之矛盾的状态机 | 不能 | 上游语义查重 + L4-B 联合集成测试 + 对抗审查（`adversarial_review`）+ 人工裁决 |
| **6. 交付竞争冲突** | 多个已通过的 Run 同时尝试合入 `refs/heads/main` | 部分（non-ff 拒绝） | 项目级 Per-Branch Delivery Queue + 原子 CAS 交付 + 通用 AI Resolver |

---

## 2. 总体架构与八项核心架构决策

```mermaid
flowchart TD
    AGENTS["外部 Agent / CLI / Desktop"] -->|"1. 发单前查态势 (coord brief)"| COORD["Project Coordinator (Rust)"]
    AGENTS -->|"2. 提交工单 (ticket submit)"| INTAKE["工单池与两级准入排程 (Ticket Intake & Triage)"]

    subgraph STORE["私有项目状态目录 (源仓库外 0700)"]
        CDB["coordination.sqlite"]
        PREV["previews/ (按需 L4-B 集成树)"]
        DELIV["delivery/ (队列重放与保留冲突树)"]
    end

    INTAKE <--> CDB
    COORD <--> CDB
    INTAKE -->|"parallel_now / 依赖唤醒"| RUNA["Run A (run.sqlite + worktrees)"]
    INTAKE -->|"defer_after / 唤醒重对齐"| RUNB["Run B (run.sqlite + worktrees)"]

    RUNA --> RADAR["项目级冲突雷达 (L1 / L2 / L3 / L4-A)"]
    RUNB --> RADAR
    RADAR --> ENGINE["协调决策引擎 (Rust 规则 + 按需 AI)"]
    ENGINE --> COORD

    RUNA --> QUEUE["项目交付队列 (Per-Target-Ref)"]
    RUNB --> QUEUE
    QUEUE --> MED["通用 ConflictMediationEngine"]
    MED --> DELIV
    QUEUE --> VERIFY["复测与契约门禁 (L4-B)"]
    VERIFY --> GIT["目标 Git 分支 (原子 CAS)"]
    GIT -.->|"delivered 事件唤醒等待工单"| INTAKE
```

### 决策 1：项目身份与目录布局

- **唯一项目身份 `project_id`**：禁止直接使用 `project.root` 路径字符串（同一仓库可能有多个 linked worktree 或符号链接别名）。统一使用现有 `git::common_dir(&root)`（[git.rs](file:///Users/ke-qiao/Developer/Qiao/crates/cli/src/git.rs#L210-L216)）获取规范化的 Git 公共目录绝对路径，取 `sha256_hex(canonical_common_dir.as_bytes())` 的前 32 位十六进制作为本机 `project_id`。
- **存储布局**（复用 `network::state_dir`，见 [network.rs](file:///Users/ke-qiao/Developer/Qiao/crates/cli/src/network.rs#L29-L65)）：

```text
~/Library/Application Support/Qiao/            (Linux: $XDG_STATE_HOME/qiao, Windows: %LOCALAPPDATA%/Qiao)
├── Hub/
│   └── hub.sqlite                             (现有跨机节点注册表)
└── Projects/
    └── <project_id>/                          (0700 私有目录)
        ├── coordination.sqlite                (0600 项目级协调主库，WAL 模式)
        ├── coordinator.lock                   (单实例后台协调器 flock)
        ├── coordinator.json                   (PID、启动时间、状态、日志路径)
        ├── coordinator.log                    (后台日志)
        ├── previews/                          (L4-B 按需编译测试临时工作树)
        └── delivery/                          (Merge Queue 重放与冲突保留工作树)
```

> **多机演进说明**：当未来多台机器运行同一项目的远程 Worker 时，所有远程 Worker 仍归属同一主控机（Hub 所在机器）的项目协调库，通过现有 Hub 鉴权链路申请租约与上报观测范围，不依赖跨机共享 SQLite 文件。

---

### 决策 2：后台进程模型（按需拉起，而非重型常驻 Daemon）

| 方案 | 优点 | 缺点 | 结论 |
| --- | --- | --- | --- |
| **2A（选定）：按需拉起的单项目 Coordinator 进程** | 沿用现有 `<db>.driver` 的 `setsid` + `flock` 成熟原语；关闭桌面端继续运行；无活跃 Run 且队列空时自动退出（如空闲 60s）；崩溃重启从 SQLite 与 Git 幂等恢复 | 首次查询若无后台进程需读 SQLite 或按需拉起（<50ms） | **选定** |
| **2B：全机常驻 System Daemon (`launchd`)** | 始终在线 | 需额外处理安装权限、升级重启、孤儿清理，破坏 Qiao 零安装即可用 CLI 体验 | 否决 |
| **2C：由桌面端 Swift 进程托管协调逻辑** | 实现快 | 关闭 GUI 后队列与雷达停摆，CLI 用户无法享用 | 否决 |

**职责切分**：
- **读操作**（`coord brief`、`coord status`、`coord collisions`、`coord queue`、`ticket list/show`）：CLI/IPC 直接以只读连接查询 `coordination.sqlite`（L1/L2 可在无后台时即时按需计算），不依赖后台存活。
- **写驱动循环**（工单依赖消解与自动唤醒、持续预合并调度、交付队列推进、租约过期清理、协调请求超时推进）：由 `qiao coord ensure`（在 `ticket submit`、`start`、`resume`、`coord enqueue` 时自动触发）通过 `coordinator.lock` 确保每个项目最多一个后台协调进程运行；无活跃 Run、无待命工单且交付队列为空时自动空闲退出（如 60s）。

---

### 决策 3：工单与运行解耦、上游态势板与两级准入排程（CLI-First）

当项目已经存在在途 Run 或已完成未交付 Run 时，新提交的工单不再“盲目基于旧 `HEAD` 立即起跑”，而是经过**上游可见性 → 工单池入库 → 两级准入研判 → 依赖自动唤醒**完整链路。

#### 3.1 发单前上游防写重：Active Project Board（`qiao coord brief`）

每个发单 Agent（Claude Code / Codex / AGY CLI 会话）在起草或提交工单前，调用只读命令 `qiao coord brief --project <P>`，获取一份有界（上限 `8 KiB`，支持 `--format md|json`）的项目实时态势板：
- **在途 Runs**：目标摘要、当前阶段、已观测修改路径、声明的 `expected_write_paths`、活跃 `contract_lock_paths` / `exclusive_resources`；
- **已完成未交付 Runs**：已在审查或交付队列中、尚未合入 `HEAD` 的成果摘要与改动文件；
- **待命 Tickets**：其他 Agent 刚刚提交、正处于等待或待裁决状态的工单摘要与预估范围。

发单 Agent 看完态势板后，通过 `qiao ticket submit` 提交结构化工单（含 `--expected-path`、`--resource`、可选 `--depends-on`），可在源头大幅避免把需求或修改范围写重；同时支持 `--dry-run` 预演准入结果。

#### 3.2 活跃前沿（Active Frontier）与五态准入路由

新工单 $T_{\text{new}}$ 进入 `qiao_coord_tickets` 后，系统对照项目 **Active Frontier** 进行准入研判：

> **Active Frontier = 在途 Runs ∪ 已完成未交付 Runs ∪ 交付队列条目 ∪ 未终态待命 Tickets（`queued_waiting` / `queued_capacity` / `needs_triage`）**

研判结果将 $T_{\text{new}}$ 确定性地路由到 **5 种去向之一**：

| 路由决策 | 触发条件 | 行为与机制 |
| --- | --- | --- |
| **`parallel_now`**（立即并行） | 预估范围与 Active Frontier 无高风险重叠，未命中独占资源/契约锁，且未达并发上限 `max_concurrent_runs` | 立即锁定当前 `HEAD` 创建新 Run 并启动，注入 Concurrent Work Summary；若运行期发生范围漂移，由 L1–L4 雷达与交付队列兜底（若已达并发上限则进 `queued_capacity`，有空槽自动顶上） |
| **`defer_after`**（排队等待前置，**默认 `delivered` 唤醒**） | 与在途 Run A 或待命 Ticket $T_A$ 在核心文件/独占资源/活跃契约上高度重叠，基于旧 `HEAD` 并行返工率极高 | 零 worktree、零 Coding Token，置为 `queued_waiting` 并写入 `qiao_coord_ticket_deps`。**默认 `trigger_stage = delivered`**（等前置 Run 审批合入目标分支、主线推进至 `M1` 后自动唤醒重对齐；显式 `--wake-on candidate` 可改为候选就绪即堆叠）。严格区分两种依赖原因：<br>• **`conflict_wait`（避冲突等待）**：业务不依赖 A，仅防改同块代码打架；若 A 交付 **或被取消/失败放弃**，自动解锁；<br>• **`functional_dep`（功能强依赖）**：业务依赖 A 的产出；若 A 失败/取消，转入 `blocked_dep_failed` 等人裁决，绝不盲跑 |
| **`stack_on_candidate`**（堆叠起跑） | 前置 Run A 已过测拿到不可变 `candidate_oid = C_A`（待审或排队中），且用户/工单显式指定 `--wake-on candidate` 或手动 `resolve --action stack` | 基于 `C_A` 立即启动 `dependent(candidate_sha)` 子 Run；若 A 后续被 `revise` 产生 `C_A'`，子 Run 自动标 `dependency_stale` |
| **`amend_or_merge`**（合流 / 修正） | 新工单实质是对已有某项工作的补充或小修（非独立需求） | 按目标阶段分层处理，严守单 Run 原子边界：<br>• 目标是未启动的 Ticket → 直接合并内容与范围；<br>• 目标 Run 还在 Planner 阶段 → 合并需求重规划；<br>• 目标 Run 正在编码 → 仅小幅约束转为 `operator_inject_guidance`，大改动降级为 `defer_after`；<br>• 目标 Run 已完工待审 → 引导转为 `revise` 返工或 `defer_after` 后续单 |
| **`hold_for_triage`**（拦截待人裁决） | 与 Active Frontier 存在**高度语义重复**、**目标互斥**，或**半重叠适合拆分为“无重叠先跑 + 重叠排队”** | 停在 `needs_triage`（零 Coding Token 浪费），输出结构化重叠/冲突报告，通过 `qiao ticket resolve` 一键裁决（合并 / 取消 / 标 `alternative` / 拆单 / 强制并行 / 强制排队） |

#### 3.3 两级混合准入研判（Tier 1 确定性快速路径 + Tier 2 按需轻量只读 AI）

为兼顾 CLI 高频使用的毫秒级响应与模糊自然语言工单的防漏判，准入引擎采用**两级混合研判**（可通过 `--triage auto|rules|ai` 覆盖，项目默认 `auto`）：

1. **Tier 1：确定性零 Token 快速路径（毫秒级，默认必跑）**
   - 汇总范围信号：显式 `--expected-path` / `--allowed-path` / `--resource` + `context_capsule.referenced_files` + 从需求文本正则抽取的文件/Crate 路径（复用 [SessionDistiller.swift](file:///Users/ke-qiao/Developer/Qiao/apps/macos/Sources/QiaoKit/SessionDistiller.swift#L100-L103) 同源路径模式）。
   - 对照 Active Frontier 做确定性判定：
     - 命中同 `exclusive_resources` 或活跃 `contract_lock_paths` → 直接 `defer_after(conflict_wait, delivered)`；
     - 命中在途/未交付 Run 已观测改动文件或核心源码文件直接交集（高置信度路径重叠）→ 直接 `defer_after(conflict_wait, delivered)`；
     - 双方均具备明确路径声明、路径完全不相交且需求关键词重合度低 → 直接 `parallel_now`（0 额外 token，< 10ms 完成）。
2. **Tier 2：按需轻量只读 AI 研判（仅在必要时触发）**
   - **仅在以下两种灰区触发**（且不创建 worktree、纯只读、严格超时如 `20s`、限定严格 JSON 输出）：
     1. 工单未提供 `--expected-path` 且正则未能抽取出有效路径（如模糊的自然语言需求“修一下设置页启动卡死”），且当前 Active Frontier 非空；
     2. 命中同一 Crate/目录或较高词法相似度，存在**需求重复、语义互斥、可合流或可拆分**的灰区嫌疑。
   - **输出契约**：预测 `predicted_expected_paths`、识别 `duplicate / contradiction / amend_candidate / split_suggestion / conflict_wait / functional_dep / independent` 及简明理由。
   - **安全降级**：若本地离线、无可用模型或超时，自动无缝降级回 Tier 1 规则结果（若范围完全未知且开启严格模式则落入 `needs_triage`），绝不卡死 CLI 提单链路。

#### 3.4 防插队饥饿与项目并发预算

- **逻辑占位防饥饿（Reservation Barrier）**：一旦 Ticket B 因重叠排在 Run A 后进入 `queued_waiting`，其 `expected_write_paths` 立即计入 Active Frontier。后续新到的 Ticket C 若与 B 高度重叠，即便 C 与 A 不重叠，也必须排在 B 之后（`depends_on: ticket(B)`），防止不断有新工单插队抢跑导致 B 永久饥饿（显式 `--priority urgent` 可人工覆盖）。
- **项目级并发预算（`max_concurrent_runs`）**：在 `qiao_coord_meta` 配置项目最大并发 Run 数（默认 `2`），防止多个无重叠工单同时拉起过多编译测试与 Agent 进程打爆本机资源或模型限流；超额无重叠工单自动进入 `queued_capacity`，按 `priority -> FIFO` 自动补位。

---

### 决策 4：三层写入范围模型与现有 `ContractGate` 的关系

将写入约束拆分为三层，并与现有 `contract_lock_paths` 正交共存：

| 机制 | 默认启用 | 允许并行重叠 | 强制校验时机 | 典型用途 |
| --- | --- | --- | --- | --- |
| **`expected_write_paths`**（预计范围） | 推荐（Planner/节点声明） | **允许** | 不做硬拦截（仅触发预警与协调） | 事前重叠预判、Planner 感知其他 Run |
| **`allowed_write_paths`**（允许范围） | 可选（空则不限制） | **允许** | 捕获候选提交时校验（复用 `contract_gate` 路径匹配） | 严格前后端/模块边界分工，防 Agent 越界乱改 |
| **`exclusive_resources`**（独占逻辑租约） | 可选 | **禁止**（同一时间仅 1 个持有者） | 领单前申请租约 + 提交时校验 `fence_token` | 数据库迁移号、核心协议（跨 Rust+Swift 多文件）、代码生成配置 |
| **现有 `contract_lock_paths`** | 保留不变 | 禁止后代修改 | 下游提交 & 冲突调解 `guard_resolution` | 上游接口/红灯契约测试保护 |

**越界修改（`allowed_write_paths` 违规）处理流程**：
1. 捕获阶段校验 `changed_tree_paths(base, candidate)` 是否全部命中 `allowed_write_paths`（复用 `export::Glob`，见 [contract_gate.rs](file:///Users/ke-qiao/Developer/Qiao/crates/core/src/contract_gate.rs#L23-L26)）。
2. 若发现越界路径：**保留 worktree 与已捕获提交**（不回滚、不删成果），将该次提交标记为 `scope_violation` 并阻断进入 `integrator` / 交付队列，记录具体越界路径清单。
3. 操作者（或未来自动扩围策略）可选择：
   - **批准扩围（`expand_scope`）**：将越界路径加入允许范围 -> 立即触发冲突重算 -> 放行提交（无需重跑编码 Agent）；
   - **退回返工（`revise`）**：携带越界路径列表要求 Agent 收敛修改。

**独占逻辑租约（`exclusive_resources`）机制**：
- 支持逻辑资源名（如 `migration:coord-db`、`protocol:wire-v3`）与可选关联路径 glob。
- 复用跨平台设计中的 **Fenced Lease** 思想：每个租约授予单调递增的 `fence_token` 与 `expires_at_ms`；Native CLI 由驱动进程续租、远程/MCP 由心跳续租。
- **关键工程细节**：租约释放（任务完成或崩溃过期）后，只要该 Run 尚未最终交付到目标分支，必须保留 **`unlanded_dirty = 1`** 记录——防止其他 Run 看到租约空闲就误以为该资源在主线上已稳定。

---

### 决策 5：跨 Run 三种关系与 Planner 上下文注入

#### 5.1 三种 Run 关系模式（`run_relation`）

| 模式 | 默认 | 行为与约束 | 典型场景 |
| --- | --- | --- | --- |
| **`independent`**（独立并行） | **是** | 各自锁定启动基线，共享范围与碰撞雷达，不自动混入对方未交付代码，最终由交付队列串行整合 | 同时开发多个不同功能/修复 |
| **`dependent`**（显式依赖） | 否 | 支持两种子模式：<br>1. `after_delivery`（**默认**）：等父 Run 审批交付目标分支后，由工单排程器基于新基线自动唤醒启动；<br>2. `candidate_sha`：立即基于父 Run 某个不可变候选提交 `C_parent` 启动，并在协调库登记 `(child, parent, C_parent)`。若父 Run 后续返工产生新候选 `C_parent'`，子 Run 自动标为 `dependency_stale`，交付前必须重新变基/集成验证 | B 功能强依赖 A 新增的公共模块/接口，或高重叠工单串行接力 |
| **`alternative`**（竞争方案） | 否 | 声明两个或多个 Run 归属同一 `alternative_group`；**雷达对同组 Run 间的文件重叠自动降级为 `intentional_overlap` 不报冲突噪音**，且交付队列禁止同时排入同组多个 Run（择一交付，其余自动标记 `superseded`） | 用不同模型/不同技术方案尝试同一需求并择优 |

#### 5.2 新建 / 唤醒 Run 时向 Planner 自动注入并行工作与前置落地摘要

复用现有 [playbook.rs](file:///Users/ke-qiao/Developer/Qiao/crates/cli/src/playbook.rs#L52-L64) 和 `Pipeline::store_submission_context` 的本地不可伪造注入链路（`#[serde(skip)]` 内存字段，绝不从外部 JSON 接收）：
- 在 `submit` / `submit-auto` 或工单唤醒创建 Run 时，若目标仓库存在 `coordination.sqlite`，本地提交器自动生成一份有界（上限 `16 KiB`，计入 `1 MiB` 总输入预算并经 `redaction` 脱敏）的上下文附给根 Planner 节点：
  - **Concurrent Work Summary（并发工作摘要）**：每个其他活跃/未交付 Run 及高优待命 Ticket 的任务概要、关系模式、状态、`expected_write_paths`、已观测高风险改动路径/函数、`exclusive_resources`、已锁定的 `contract_lock_paths`；
  - **Predecessor Landing Summary（前置已落地摘要，仅针对 `defer_after` 唤醒的工单）**：刚刚合入主分支的前置 Run A 的最终目标摘要、实际改动文件清单、提交号与新增契约，防止基于旧 `HEAD` 起草的工单按过时假设规划代码。
- 对启用 `dispatch` 的动态 Planner，同步在其提示契约中增加可选字段 `expected_write_paths`、`allowed_write_paths`、`exclusive_resources`，引导 Planner 主动将强重叠任务通过 `needs` 串行化或拆为“先契约后并行实现”。

---

### 决策 6：四级冲突检测升级（L1–L4）

在保留现有单 Run [collisions.rs](file:///Users/ke-qiao/Developer/Qiao/crates/cli/src/collisions.rs#L139-L214) 只读 Git 探测（全程 `GIT_OPTIONAL_LOCKS=0`）的基础上，统一升级为跨 Run + 单 Run 共用的四级检测管线：

| 层级 | 检测内容 | 技术实现 | 执行时机与成本 | 落地阶段 |
| --- | --- | --- | --- | --- |
| **L1 路径级** | 计划/脏文件/已提交路径交集 | `git status --porcelain=v1 -uall -z` + `git diff --name-only` + `task_scopes` | 事件触发或 3s 防抖（毫秒级） | Phase 1 |
| **L2 区间级** | 同文件修改在**共同祖先坐标系**下的行段交集/邻近 | `git merge-base` + `git diff -U0 --no-renames <base> <snapshot> -- <path>` 解析 `@@ -old_start,old_len +... @@` | 仅对 L1 命中路径执行（毫秒级） | Phase 1 |
| **L4-A 轻量预合并** | 无 worktree 真实三方文本合并检测 | 私有 `GIT_INDEX_FILE` 树快照 + `git merge-tree --write-tree --merge-base=<base> <A> <B>` | L1 命中且存在已提交或防抖后的工作区改动（10–100ms，零 checkout） | Phase 1 |
| **L3 符号级** | 同文件触及的函数/Struct/Enum/Trait 符号交集 | Tree-sitter 增量解析共同基线文件，将 L2 基线行段映射为 AST 符号集合（Rust/Swift/TS/Python 优先） | L2 命中同一文件时执行（几十毫秒） | Phase 3/4 |
| **L4-B 验证预合并** | 真实检出临时集成工作树跑编译与测试 | 临时 worktree（位于 `previews/`，复用 `build_cache_dir`）+ 项目 `checks` 命令 | 事件驱动：阶段提交、Run 完成、队列顺序变化或手动触发（秒至分钟级） | Phase 3 |

#### 风险分级与默认自动动作

| 风险等级 | 触发判定 | 默认自动动作 |
| --- | --- | --- |
| **`info`** | 仅 `expected_write_paths` 重叠，或属于同组 `alternative` | 记录供 Planner 与 UI 展示，不打扰执行 |
| **`low`** | 同文件改动，但 L2 区间不重叠（间距 > 3 行）且 L4-A `merge-tree` 干净合并 | 正常并行，监控但不弹窗打断 |
| **`medium`** | L2 邻近/同符号（L3）交叉修改，但 L4-A 尚可合并；或 L4-A 针对未提交半成品首次冲突 | 提示风险；按配置触发 L4-B 预合并测试或向后触碰方发送软避让提示 |
| **`high`** | 至少一方已提交且 L4-A `merge-tree` 确认为真实文本冲突 | 标红告警；尝试自动协调（分层见决策 7）；若不可避让则标记需交付阶段 AI 调解，**不粗暴暂停整个 Run** |
| **`critical`** | 违反 `allowed_write_paths` / `contract_lock_paths` / `exclusive_resources`，或 L4-B 联合测试失败 | 阻断对应候选进入集成或交付队列，保留现场等待扩围/修复/裁决 |

---

### 决策 7：按执行器能力分层的自动协调协议

严格对齐当前 [contracts.rs](file:///Users/ke-qiao/Developer/Qiao/crates/core/src/contracts.rs#L79-L86) 的 `LiveSteeringSupport` 能力分层，不假设所有 Agent 都能双向实时对话：

1. **Native CLI 编码器（`codex` / `claude` / `agy-cli`，`LiveSteeringSupport::None`）**
   - **运行中软协调**：Coordinator 调用现有 `operator_inject_guidance` 写入 `qiao-guidance.md`（注明冲突文件、对方任务摘要和建议避让范围），并在 `qiao_coord_requests` 记录 `delivery_mode = 'sidecar_advisory'`。
   - **结果判定不靠文本回复，靠行为观测**：在下一轮 L1/L2 扫描时，观察该任务是否继续向冲突区间新增改动；若持续扩大冲突且用户启用了“高风险自动止损”，Coordinator 可选择挂起后续未启动的相关子节点，或向用户发出单点 `takeover` 建议。
   - **尝试边界硬协调**：当任务失败、返工（`revise`）或被接管（`takeover`）时，Coordinator 在下一次尝试的初始 prompt 中直接注入最新并行状态与结构化约束。
2. **MCP / 心跳型编码器（`qiao-coding` / `PollOnHeartbeat`）**
   - 在 `qiao-coding` 协议及服务心跳 `HeartbeatReply` 中扩展 `pending_coordination_requests`，支持 Agent 显式回传 `coordination_respond(request_id, decision: accepted | cannot_avoid | deferred, revised_write_paths, reason)`，带超时兜底（如 60s 无响应转 `timed_out`）。
3. **Rust 规则引擎 vs 按需 AI 协调器**
   - **全由 Rust 确定性执行**：路径/区间/树预合并检测、租约 fencing、DAG 校验、队列排序与原子 ref 更新。
   - **仅按需调用 AI**：单 Run Planner 动态拆分、复杂文本冲突调解（`ConflictMediationEngine`）、以及两个 Run 需求是否存在语义矛盾的辅助研判（高风险语义冲突最终仍由用户裁决）。

---

### 决策 8：项目级交付队列（Merge Queue）与通用冲突调解服务

#### 8.1 同一目标分支严格串行（Per-Target-Ref Queue）

- 每个 `(project_id, target_ref)`（如 `refs/heads/main`）维护唯一有序队列。
- 用户在单 Run 集成验证通过后，不再只有“立即 `ff-only`（主线一动就报错）”这一条路，而是可以选择：
  - **立即交付 / 加入交付队列**（默认 `ff-only` 语义升级为入队交付；`branch` 模式交付独立分支不阻塞主干队列）。
- 队列顺序执行 `M0 -> A(M1) -> B'(M2) -> C'(M3)`，且支持用户在等待中拖动重排顺序（重排后自动使下游所有 `queued` 项的旧预合并/重放候选失效并重算）。

#### 8.2 审批策略分层（守住 Qiao 审批红线）

队列项支持两种入队授权模式（项目默认采用 **`auto_on_clean_replay`**，单次入队可覆盖）：

| 模式 | Clean Replay（零冲突重放 + 复测通过） | Mediated Replay（AI 解冲突 + 复测通过） | 目标分支外部变动导致再次重放 |
| --- | --- | --- | --- |
| **`auto_on_clean_replay`**（**默认**） | 用户入队时已签发 `approve_to_queue`，零冲突重放且全量测试（含跨 Run 契约检查）全绿则自动原子落盘 | **仍然强制 `needs_reapproval`**（绝不静默合入 AI 改写的代码） | 若再次 Clean Replay 全绿且测试/契约无违约，可自动继续；一旦产生冲突转人工复审 |
| **`manual_reapprove`**（保守可选） | 重放复测完成后停在 `needs_reapproval`，用户一键确认落盘 | 强制 `needs_reapproval`，高亮展示 `remerge-diff` | 重新重放复测后需确认 |

#### 8.3 抽离通用 `ConflictMediationEngine` 与同批次跨 Run 契约保护

将当前耦合在 [conflict_resolver.rs](file:///Users/ke-qiao/Developer/Qiao/crates/cli/src/conflict_resolver.rs#L17-L248) 中的能力抽离为独立引擎（放至 `crates/cli/src/mediation.rs` + 核心记录放至 `crates/core`）：

- **解除 `integrator` 硬耦合**：接收统一的 `MediationInput`（`worktree_dir`, `base_oid`, `ours_oid`, `theirs_oid`, `conflicted_paths`, `ours_context`, `theirs_context`, `protected_contracts`, `resolver_config`）。
- **两处统一复用**：
  1. 单 Run 内 `integrator` 合并冲突（保持现有行为 100% 兼容）；
  2. 项目级交付队列 / `rebase-verify` 遇到冲突时：不再像现在 [delivery_ext.rs](file:///Users/ke-qiao/Developer/Qiao/crates/cli/src/delivery_ext.rs#L465-L467) 那样报错并删掉临时 worktree，而是**保留 `delivery/<entry_id>-attempt-<n>` 工作树**、记录结构化冲突诊断，按配置自动调用 AI Resolver（最多 1–3 次）或等待用户手动/触发 AI 调解，并在调解后复用 `ensure_no_markers`、`guard_resolution`（含前置已合入 Run 的同批次契约锁）和 `resolution_diff` 生成审计证据。
- **跨 Run 契约锁作用域与有效期（基于 Git 祖先关系的确定性收敛）**：
  - 当 Run A 合入目标分支成为 `M_landed` 时，将其活跃的 `contract_lock_paths` 与 `lock_created_paths` 产物连同 `delivered_commit_oid = M_landed` 登记至 `qiao_coord_landed_contracts`。
  - **仅保护同批次并行 Run**：对任意其他 Run B，仅当 `¬is_ancestor(M_landed, B.base_oid)`（即 Run B 的启动基线尚不包含 `M_landed`）时，在 B 的交付重放与 AI 冲突调解阶段强制执行该契约锁，防止不知情的并行任务或其 AI 调解器误改刚落地的契约测试；
  - **自动退休，不阻塞未来演进**：基于 `M_landed` 或更新基线新开的 Run C 天然满足 `is_ancestor(M_landed, C.base_oid)`，不受该历史契约锁限制；当该项目下所有早于 `M_landed` 启动的并行 Run 均进入终态后，自动将该记录标为 `active = 0`。
- **跨 Run 调解上下文构造**：向 Resolver 注入双方 Run 的原始用户需求摘要、实施计划、共同基线、双方 diffstat、受保护契约与冲突文件，并明确指令：**“若双方需求存在根本语义矛盾（如一方删除、一方扩展同一能力），禁止猜测，直接退出并报告矛盾点交由操作者裁决。”**

---

## 3. `coordination.sqlite` 数据库 Schema 设计

- 文件权限：`0600`，`SQLITE_OPEN_NOFOLLOW`，`PRAGMA journal_mode = WAL`，`PRAGMA foreign_keys = ON`，`PRAGMA user_version = 1`。
- 所有写操作使用 `TransactionBehavior::Immediate`，绝不在 SQLite 写事务内调用 Git 或启动子进程（延续 `contract_gate.rs` 与 `state_machine.rs` 的并发铁律）。

```sql
-- 1. 项目协调库元数据（单行）
CREATE TABLE qiao_coord_meta (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    project_id TEXT NOT NULL,
    common_dir TEXT NOT NULL,
    default_approval_policy TEXT NOT NULL DEFAULT 'auto_on_clean_replay'
        CHECK (default_approval_policy IN ('manual_reapprove', 'auto_on_clean_replay')),
    max_concurrent_runs INTEGER NOT NULL DEFAULT 2 CHECK (max_concurrent_runs >= 1),
    default_ticket_wake_stage TEXT NOT NULL DEFAULT 'delivered'
        CHECK (default_ticket_wake_stage IN ('delivered', 'candidate_ready')),
    default_triage_mode TEXT NOT NULL DEFAULT 'auto'
        CHECK (default_triage_mode IN ('auto', 'rules', 'ai')),
    created_at_ms INTEGER NOT NULL
) WITHOUT ROWID;

-- 2. 项目下注册的活跃与未交付 Run
CREATE TABLE qiao_coord_runs (
    run_uuid TEXT PRIMARY KEY,
    source_ticket_id INTEGER UNIQUE,          -- 由工单唤醒创建时记录来源，用于 dispatching 崩溃幂等恢复
    db_path TEXT NOT NULL UNIQUE,
    project_root TEXT NOT NULL,
    base_oid TEXT NOT NULL,
    target_ref TEXT,                          -- 如 refs/heads/main；detached 为 NULL
    request_summary TEXT NOT NULL,
    relation_mode TEXT NOT NULL DEFAULT 'independent'
        CHECK (relation_mode IN ('independent', 'dependent', 'alternative')),
    alternative_group TEXT,                   -- relation_mode='alternative' 时的分组 ID
    run_status TEXT NOT NULL,                 -- pending / running / completed / failed / cancelled / delivered / superseded
    candidate_task_id INTEGER,
    candidate_oid TEXT,                       -- 最新通过集成验证的候选提交
    candidate_revision INTEGER,
    last_observed_ms INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL
) WITHOUT ROWID;

-- 3. 跨 Run 依赖关系
CREATE TABLE qiao_coord_run_deps (
    child_run_uuid TEXT NOT NULL REFERENCES qiao_coord_runs(run_uuid) ON DELETE CASCADE,
    parent_run_uuid TEXT NOT NULL REFERENCES qiao_coord_runs(run_uuid) ON DELETE CASCADE,
    dep_mode TEXT NOT NULL CHECK (dep_mode IN ('after_delivery', 'candidate_sha')),
    pinned_parent_oid TEXT,                   -- dep_mode='candidate_sha' 时必填
    stale INTEGER NOT NULL DEFAULT 0,         -- 父候选变化后置 1
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (child_run_uuid, parent_run_uuid),
    CHECK (child_run_uuid != parent_run_uuid)
) WITHOUT ROWID;

-- 4. 节点/任务写入范围声明（Expected / Allowed）与扩围记录
CREATE TABLE qiao_coord_scopes (
    run_uuid TEXT NOT NULL REFERENCES qiao_coord_runs(run_uuid) ON DELETE CASCADE,
    task_id INTEGER NOT NULL,
    attempt INTEGER NOT NULL,
    agent TEXT NOT NULL,
    expected_paths_json TEXT NOT NULL DEFAULT '[]',
    allowed_paths_json TEXT NOT NULL DEFAULT '[]',    -- 空数组表示不启用硬范围限制
    expanded_paths_json TEXT NOT NULL DEFAULT '[]',   -- 操作者批准扩围的路径
    violation_paths_json TEXT,                        -- 非空表示存在越界待决
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (run_uuid, task_id, attempt)
) WITHOUT ROWID;

-- 5. 观测到的实际修改快照（L1 路径 + L2 共祖 Hunk 区间 + 树快照）
CREATE TABLE qiao_coord_observed_changes (
    run_uuid TEXT NOT NULL REFERENCES qiao_coord_runs(run_uuid) ON DELETE CASCADE,
    task_id INTEGER NOT NULL,                 -- 0 表示整 Run 聚合候选视角
    attempt INTEGER NOT NULL,
    base_oid TEXT NOT NULL,
    snapshot_tree_oid TEXT,                   -- 私有 index 捕获的树 OID 或 commit tree OID
    is_final INTEGER NOT NULL DEFAULT 0,      -- 0=活跃工作区半成品，1=已提交/受测候选
    files_json TEXT NOT NULL,                 -- [{path, touch, base_hunks:[[start,len],...], symbols:[...]}]
    observed_at_ms INTEGER NOT NULL,
    PRIMARY KEY (run_uuid, task_id, attempt)
) WITHOUT ROWID;

-- 6. 独占逻辑资源租约（Fenced Lease）
CREATE TABLE qiao_coord_leases (
    resource_key TEXT PRIMARY KEY,            -- 如 "migration:project-db" 或 "protocol:wire-v3"
    holder_run_uuid TEXT REFERENCES qiao_coord_runs(run_uuid) ON DELETE SET NULL,
    holder_task_id INTEGER,
    holder_attempt INTEGER,
    fence_token INTEGER NOT NULL DEFAULT 1,
    state TEXT NOT NULL CHECK (state IN ('active', 'released_unlanded', 'free')),
    expires_at_ms INTEGER,                    -- active 态有效；超时自动可回收
    associated_globs_json TEXT NOT NULL DEFAULT '[]',
    updated_at_ms INTEGER NOT NULL
) WITHOUT ROWID;

-- 7. 项目级碰撞记录（覆盖单 Run 与跨 Run）
CREATE TABLE qiao_coord_collisions (
    collision_id TEXT PRIMARY KEY,            -- 确定性键：scope + participants + path_or_symbol
    scope TEXT NOT NULL CHECK (scope IN ('intra_run', 'cross_run')),
    detection_level TEXT NOT NULL CHECK (detection_level IN ('l1_path', 'l2_hunk', 'l3_symbol', 'l4_merge_tree', 'l4_verify')),
    severity TEXT NOT NULL CHECK (severity IN ('info', 'low', 'medium', 'high', 'critical')),
    state TEXT NOT NULL CHECK (state IN ('open', 'monitoring', 'coordinating', 'resolving', 'resolved', 'intentional', 'blocked')),
    path TEXT NOT NULL,
    symbol TEXT,
    participants_json TEXT NOT NULL,          -- [{run_uuid, task_id, attempt, agent, touch, base_hunks}]
    merge_tree_conflict INTEGER NOT NULL DEFAULT 0,
    first_seen_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) WITHOUT ROWID;

-- 8. 结构化协调请求记录
CREATE TABLE qiao_coord_requests (
    request_id TEXT PRIMARY KEY,
    collision_id TEXT NOT NULL REFERENCES qiao_coord_collisions(collision_id) ON DELETE CASCADE,
    target_run_uuid TEXT NOT NULL REFERENCES qiao_coord_runs(run_uuid) ON DELETE CASCADE,
    target_task_id INTEGER NOT NULL,
    target_attempt INTEGER NOT NULL,
    delivery_mode TEXT NOT NULL CHECK (delivery_mode IN ('sidecar_advisory', 'mcp_structured', 'boundary_handoff')),
    request_kind TEXT NOT NULL CHECK (request_kind IN ('avoid_path', 'avoid_symbol', 'defer_task', 'rebase_required')),
    payload_json TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('pending', 'delivered', 'accepted', 'cannot_avoid', 'timed_out', 'superseded')),
    response_json TEXT,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER,
    updated_at_ms INTEGER NOT NULL
) WITHOUT ROWID;

-- 9. 持续预合并缓存（两两预合并 + 队列组合预合并）
CREATE TABLE qiao_coord_previews (
    preview_key TEXT PRIMARY KEY,             -- sha256(kind + target_tip + sorted(run_uuid:tree_oid))
    kind TEXT NOT NULL CHECK (kind IN ('pairwise', 'queue_prefix')),
    target_ref TEXT,
    target_tip_oid TEXT NOT NULL,
    inputs_json TEXT NOT NULL,                -- [{run_uuid, tree_oid, is_final}]
    merge_status TEXT NOT NULL CHECK (merge_status IN ('clean', 'conflicted', 'error')),
    merged_tree_oid TEXT,                     -- merge-tree 成功后的树 OID
    conflicted_paths_json TEXT NOT NULL DEFAULT '[]',
    verify_status TEXT CHECK (verify_status IN ('skipped', 'running', 'passed', 'failed')),
    verify_log_path TEXT,
    created_at_ms INTEGER NOT NULL
) WITHOUT ROWID;

-- 10. 项目级交付队列（每个 target_ref 严格有序）
CREATE TABLE qiao_coord_delivery_queue (
    entry_id INTEGER PRIMARY KEY AUTOINCREMENT,
    target_ref TEXT NOT NULL,                 -- 如 refs/heads/main
    position INTEGER NOT NULL,                -- 同 target_ref 下的排队顺序
    run_uuid TEXT NOT NULL UNIQUE REFERENCES qiao_coord_runs(run_uuid) ON DELETE CASCADE,
    source_task_id INTEGER NOT NULL,
    source_commit_oid TEXT NOT NULL,
    source_review_revision INTEGER NOT NULL,
    delivery_mode TEXT NOT NULL DEFAULT 'ff-only' CHECK (delivery_mode IN ('ff-only', 'squash')),
    squash_message TEXT,
    approval_policy TEXT NOT NULL CHECK (approval_policy IN ('manual_reapprove', 'auto_on_clean_replay')),
    approved_to_queue_at_ms INTEGER,          -- 用户签发入队审批的时间
    state TEXT NOT NULL CHECK (state IN (
        'queued', 'rebasing', 'conflicted', 'mediating',
        'verifying', 'needs_reapproval', 'ready_to_land',
        'applying', 'delivered', 'failed', 'cancelled'
    )),
    active_attempt INTEGER NOT NULL DEFAULT 0,
    paused INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE UNIQUE INDEX idx_delivery_queue_order
    ON qiao_coord_delivery_queue(target_ref, position)
    WHERE state NOT IN ('delivered', 'cancelled');

-- 11. 交付队列每次重放 / 调解 / 复测尝试的不可变证据账本
CREATE TABLE qiao_coord_delivery_attempts (
    entry_id INTEGER NOT NULL REFERENCES qiao_coord_delivery_queue(entry_id) ON DELETE CASCADE,
    attempt INTEGER NOT NULL,
    expected_target_oid TEXT NOT NULL,        -- 重放所基于的精确 target_ref tip
    worktree_path TEXT,                       -- 保留的验证或冲突调解工作树（源仓外）
    pinned_ref TEXT,                          -- refs/qiao/coord/<project_id>/queue/<entry_id>/<attempt>
    replay_kind TEXT NOT NULL CHECK (replay_kind IN ('fast_forward', 'clean_replay', 'ai_mediated', 'manual_mediated')),
    candidate_oid TEXT,                       -- 重放/调解生成的新候选提交
    resolver_agent TEXT,
    conflicted_paths_json TEXT NOT NULL DEFAULT '[]',
    remerge_diff_excerpt TEXT,
    remerge_diff_truncated INTEGER NOT NULL DEFAULT 0,
    check_status TEXT NOT NULL DEFAULT 'pending' CHECK (check_status IN ('pending', 'running', 'passed', 'failed')),
    check_log_path TEXT,
    reapproved_at_ms INTEGER,                 -- 若需人工复审，记录二次确认时间
    started_at_ms INTEGER NOT NULL,
    ended_at_ms INTEGER,
    PRIMARY KEY (entry_id, attempt)
) WITHOUT ROWID;

-- 12. 项目级单调事件日志（供桌面端/CLI 增量拉取）
CREATE TABLE qiao_coord_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    run_uuid TEXT,
    ref_id TEXT,
    payload_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);

-- 13. 项目工单池（与物理 Run 解耦，支持随时批量提交、两级准入研判与排队唤醒）
CREATE TABLE qiao_coord_tickets (
    ticket_id INTEGER PRIMARY KEY AUTOINCREMENT,
    title TEXT NOT NULL,
    request TEXT NOT NULL,
    target_ref TEXT,                          -- 目标分支（如 refs/heads/main）
    pipeline_json TEXT,                       -- 可选自定义模板；NULL 表示走 submit_auto
    dispatch_json TEXT,                       -- submit_auto 的 Dispatch 配置
    checks_json TEXT NOT NULL DEFAULT '[]',   -- 启动 Run 时透传给 qiao start 的测试命令 argv
    capsule_json TEXT,                        -- 可选 ContextCapsule
    source_agent TEXT,                        -- 发单来源（codex / claude / agy / human）
    source_session_id TEXT,
    explicit_expected_paths_json TEXT NOT NULL DEFAULT '[]',
    predicted_expected_paths_json TEXT NOT NULL DEFAULT '[]',
    allowed_paths_json TEXT NOT NULL DEFAULT '[]',
    exclusive_resources_json TEXT NOT NULL DEFAULT '[]',
    priority TEXT NOT NULL DEFAULT 'normal' CHECK (priority IN ('normal', 'urgent')),
    triage_mode TEXT NOT NULL DEFAULT 'auto' CHECK (triage_mode IN ('auto', 'rules', 'ai')),
    triage_tier TEXT CHECK (triage_tier IN ('rules', 'ai', 'manual')),
    triage_decision TEXT CHECK (triage_decision IN (
        'parallel_now', 'defer_after', 'stack_on_candidate', 'amend_or_merge', 'hold_for_triage'
    )),
    triage_evidence_json TEXT,                -- 命中的重叠对象、路径交集、语义重复/拆分建议
    state TEXT NOT NULL CHECK (state IN (
        'draft', 'triaging', 'needs_triage', 'queued_waiting', 'queued_capacity',
        'blocked_dep_failed', 'dispatching', 'dispatched', 'merged', 'cancelled'
    )),
    bound_run_uuid TEXT REFERENCES qiao_coord_runs(run_uuid) ON DELETE SET NULL,
    merged_into_ticket_id INTEGER REFERENCES qiao_coord_tickets(ticket_id) ON DELETE SET NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX idx_coord_tickets_active
    ON qiao_coord_tickets(state, priority, created_at_ms)
    WHERE state NOT IN ('dispatched', 'merged', 'cancelled');

-- 14. 工单等待依赖边（严格区分避冲突等待 vs 功能强依赖；默认 delivered 唤醒）
CREATE TABLE qiao_coord_ticket_deps (
    ticket_id INTEGER NOT NULL REFERENCES qiao_coord_tickets(ticket_id) ON DELETE CASCADE,
    depends_on_kind TEXT NOT NULL CHECK (depends_on_kind IN ('run', 'ticket')),
    depends_on_id TEXT NOT NULL,              -- run_uuid 或字符串化的前置 ticket_id
    dep_reason TEXT NOT NULL CHECK (dep_reason IN ('conflict_wait', 'functional_dep')),
    trigger_stage TEXT NOT NULL DEFAULT 'delivered'
        CHECK (trigger_stage IN ('delivered', 'candidate_ready')),
    state TEXT NOT NULL DEFAULT 'pending'
        CHECK (state IN ('pending', 'satisfied', 'released_on_abort', 'failed_blocking')),
    resolved_oid TEXT,                        -- 依赖满足时记录对应的最新 target_ref tip 或 candidate_oid
    created_at_ms INTEGER NOT NULL,
    resolved_at_ms INTEGER,
    PRIMARY KEY (ticket_id, depends_on_kind, depends_on_id)
) WITHOUT ROWID;

-- 15. 已合入 Run 的同批次并行契约保护表（仅约束启动基线不含 delivered_commit_oid 的旧并行 Run）
CREATE TABLE qiao_coord_landed_contracts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    target_ref TEXT NOT NULL,
    source_run_uuid TEXT NOT NULL REFERENCES qiao_coord_runs(run_uuid) ON DELETE CASCADE,
    delivered_commit_oid TEXT NOT NULL,       -- Run A 落盘目标分支后的提交号 M_landed
    patterns_json TEXT NOT NULL DEFAULT '[]', -- 继承自原 Run 的 contract_lock_paths
    literal_paths_json TEXT NOT NULL DEFAULT '[]', -- 继承自原 Run 的 lock_created_paths 产物
    active INTEGER NOT NULL DEFAULT 1,        -- 所有早于 M_landed 的并行 Run 终结后自动置 0
    landed_at_ms INTEGER NOT NULL
);
CREATE INDEX idx_coord_landed_contracts_active
    ON qiao_coord_landed_contracts(target_ref, active)
    WHERE active = 1;
```

---

## 4. 核心算法、状态机与 Git 力学细节

### 4.1 L2 共祖区间映射算法

禁止直接对比两个 worktree 的“新文件行号”（前文增删行会导致行号整体错位）。算法步骤如下：

1. 对一对待比较快照 `(A, B)`（可来自同一 Run 的并行节点，或不同 Run），先求共同祖先 `B_common = git merge-base A_base B_base`（同一 Run 通常 `B_common == project.base`）。
2. 对每个重叠路径 `path`，分别执行：
   ```sh
   git diff --no-ext-diff --no-textconv --no-renames --unified=0 --inter-hunk-context=0 <B_common> <snapshot> -- <path>
   ```
3. 提取每个 hunk 头部 `@@ -old_start[,old_len] +new_start[,new_len] @@`，将其映射为**共同祖先坐标系**的闭区间 `[old_start, old_start + max(old_len, 1) - 1]`（纯插入记录为锚点区间 `[old_start, old_start]`）。
4. 设两方在 `B_common` 上的区间集合为 $I_A$ 和 $I_B$：
   - 存在 $a \in I_A, b \in I_B$ 满足区间相交 → **直接冲突区间（Direct Overlap）**；
   - 不相交但最小行距 $\le 3$ 行（Git 默认上下文窗口）→ **邻近高风险区间（Adjacent Overlap）**；
   - 最小行距 $> 3$ 行 → **分离区间（Disjoint，标为 Low）**。

### 4.2 L4-A 零 Worktree 轻量预合并

为避免每检测一次碰撞就创建/删除物理 worktree（触发文件系统 IO、构建产物与 `qiao-owner.json` 校验负担），L4-A 全程在 Git 对象库内完成：

1. **只读快照捕获（针对有未提交改动的活跃 worktree）**：复用 [steering.rs](file:///Users/ke-qiao/Developer/Qiao/crates/cli/src/steering.rs#L350-L397) 的私密临时 `GIT_INDEX_FILE` 技巧，复制原 index 后在临时索引执行 `add -A` + `write-tree`，必要时用 `commit-tree` 构造临时父提交对象（不写任何 ref，不影响 Agent 的真实工作区和 index）。
2. **执行无工作区三方合并**：
   ```sh
   git merge-tree --write-tree --no-messages --merge-base=<B_common> <commit_A> <commit_B>
   ```
   - 退出码 `0`：首行即为干净合并后的 `merged_tree_oid`（可缓存用于串联组合预合并 `A + B + C`）；
   - 退出码 `1`：解析输出中的冲突文件名列表，确认 `merge_tree_conflict = 1`，升级碰撞等级；
   - 兼容降级：若宿主 Git 版本低于 `2.38` 不支持 `merge-tree --write-tree`，回退到现有 [frozen_git.rs](file:///Users/ke-qiao/Developer/Qiao/crates/core/src/frozen_git.rs#L321-L360) 的 `read-tree -i -m` + `write-tree` 逻辑。
3. **组合顺序预合并**：当交付队列存在 `[A, B, C]` 时，按队列顺序链式执行 `T1 = merge(M_tip, A)` → `T2 = merge(T1, B)` → `T3 = merge(T2, C)`，在毫秒级提前发现“两两无冲突但三方组合冲突”的场景。

### 4.3 Delivery Queue 状态机

```mermaid
stateDiagram-v2
    [*] --> queued: "入队 (Approve-to-Queue / Enqueue)"
    queued --> rebasing: "成为队头，锁定当前 target_ref tip (M_k)"

    rebasing --> verifying: "无需变基 (base == M_k) 或 Clean Replay 成功"
    rebasing --> conflicted: "Replay 遇到文本冲突 (保留 worktree)"

    conflicted --> mediating: "自动/手动触发 AI Resolver 或人工继续"
    mediating --> verifying: "调解完成且通过无标记与契约守护"
    mediating --> conflicted: "调解失败/超出重试上限 (保留现场等待人工)"

    verifying --> ready_to_land: "检查全绿 且 (Clean Replay 且 auto_on_clean_replay)"
    verifying --> needs_reapproval: "检查全绿 但 (经过 AI 调解 或 manual_reapprove)"
    verifying --> failed: "编译/集成测试/契约检查失败 (保留现场)"

    needs_reapproval --> ready_to_land: "用户审查 remerge-diff 并二次批准"
    failed --> queued: "返工或人工修复后重新入队"

    ready_to_land --> applying: "再次校验 target_ref == M_k 与主仓工作区干净"
    applying --> delivered: "原子 CAS update-ref / --ff-only 成功，写回原 run.sqlite 审批回执"
    applying --> queued: "检测到 target_ref 已被外部前移 (M_k -> M_k')，作废旧候选并重排"
    ready_to_land --> queued: "等待复审期间 target_ref 发生变动，自动标过期并重放"
    needs_reapproval --> queued: "复审前 target_ref 发生变动，自动重新变基"
```

**关键并发与原子性保证**：
- **单队头串行**：同一 `target_ref` 任何时刻只允许 1 个条目处于 `rebasing / verifying / applying`。
- **主仓工作区保护**：当 `target_ref` 正被主仓库检出时，复用 [git.rs](file:///Users/ke-qiao/Developer/Qiao/crates/cli/src/git.rs#L2087-L2146) 的 `Destination::check_move` 与 `clean(&source.root)` 检查。如果用户主仓有未提交改动，队列停在 `ready_to_land`（不报错丢弃候选，提示用户清理/暂存主仓后再推进，或改用 `branch` 模式交付）。
- **审批双向一致性**：交付成功后，Coordinator 同步向对应 `run.sqlite` 写入完整审批与 `DeliveryReceipt`（包含最终实际落盘的 `candidate_oid` 和新的 `review_revision`），保证 `qiao review`、`project-runs` 与 `coordination.sqlite` 三处事实一致。
- **崩溃恢复**：若 Coordinator 在 `applying` 崩溃，重启后首先比对目标分支当前 `HEAD` 与 `qiao_coord_delivery_attempts.candidate_oid`：
  - 若 `HEAD == candidate_oid` → 幂等补录 `delivered` 状态与 `run.sqlite` 回执；
  - 若 `HEAD == expected_target_oid` → 回退至 `ready_to_land` 重试；
  - 若 `HEAD` 为其他提交 → 标该 attempt 失效并回到 `queued` 基于新 `HEAD` 重放。

### 4.4 通用 `ConflictMediationEngine` 抽象

```rust
pub struct MediationRequest {
    pub project: Project,
    pub worktree: PathBuf,                 // 由调用方准备好的隔离目录（源仓外）
    pub base_oid: String,
    pub ours_oid: String,
    pub theirs_oid: String,
    pub conflicted_paths: Vec<String>,
    pub ours_context: serde_json::Value,   // Run/Task 需求、计划、提交摘要
    pub theirs_context: serde_json::Value,
    pub protected_contracts: Vec<ContractRule>, // 单 Run 上游契约 + 跨 Run 已合入活跃契约
    pub resolver: ConflictResolver,
}

pub struct MediationOutcome {
    pub resolution_commit: String,
    pub remerge_diff: String,
    pub diff_truncated: bool,
    pub edited_paths: BTreeSet<String>,
}
```

- 统一校验链：`agent_merge` → `ensure_no_markers` → `check_protected_contracts`（拒绝触碰任何受保护契约路径）→ `resolution_diff`。
- 无论是单 Run `integrator`（[conflict_resolver.rs](file:///Users/ke-qiao/Developer/Qiao/crates/cli/src/conflict_resolver.rs#L99-L248)）还是交付队列重放（改造 [delivery_ext.rs](file:///Users/ke-qiao/Developer/Qiao/crates/cli/src/delivery_ext.rs#L340-L469)），全部走同一套引擎和证据格式。

### 4.5 与 `qiao gc` 的安全协同

- 队列中的每次重放/调解尝试均通过私有 ref 固定：
  `refs/qiao/coord/<project_id>/queue/<entry_id>/<attempt>`
- `dependent` 模式引用的父 Run 候选提交固定于：
  `refs/qiao/coord/<project_id>/deps/<child_run_uuid>/<parent_run_uuid>`
- [gc.rs](file:///Users/ke-qiao/Developer/Qiao/crates/cli/src/gc.rs#L50-L120) 在清理某项目的 Run 之前，先以只读方式查询该项目的 `coordination.sqlite`：
  - 仍在 `qiao_coord_delivery_queue` 未终态、被其他活跃 Run 在 `qiao_coord_run_deps` 引用、或被活跃待命工单在 `qiao_coord_ticket_deps`（`state = 'pending'`）引用的 Run，强制划入 `skipped_active_runs`，禁止删除其 worktree 和 refs。
  - 已 `delivered / cancelled` 超过保留期的队列 worktree 与 `refs/qiao/coord/...` 纳入 `qiao gc` 统一回收。

### 4.6 工单准入状态机、唤醒重对齐与崩溃恢复

```mermaid
stateDiagram-v2
    [*] --> triaging: "ticket submit"
    triaging --> needs_triage: "重复 / 互斥 / 建议拆分 / 灰区待裁决"
    triaging --> queued_waiting: "命中重叠或显式依赖 (写入 ticket_deps)"
    triaging --> queued_capacity: "无阻塞依赖但已达 max_concurrent_runs"
    triaging --> dispatching: "无重叠且有并发空槽 (parallel_now)"

    needs_triage --> queued_waiting: "人工 resolve: wait / split"
    needs_triage --> dispatching: "人工 resolve: parallel / stack"
    needs_triage --> merged: "人工 resolve: merge 到已有工单"
    needs_triage --> cancelled: "人工取消"

    queued_waiting --> queued_capacity: "全部依赖满足 (delivered / conflict_wait 释放) 但无并发空槽"
    queued_waiting --> dispatching: "全部依赖满足 且 有并发空槽"
    queued_waiting --> blocked_dep_failed: "functional_dep 前置失败或取消"
    queued_waiting --> cancelled: "人工取消 (同时释放下游 conflict_wait)"

    blocked_dep_failed --> queued_waiting: "人工重绑依赖"
    blocked_dep_failed --> dispatching: "人工强制忽略依赖并启动"
    blocked_dep_failed --> cancelled: "人工取消"

    queued_capacity --> dispatching: "活跃 Run 退出释放并发空槽 (urgent 优先 -> FIFO)"
    queued_capacity --> cancelled: "人工取消"

    dispatching --> dispatched: "创建 run.sqlite、绑定 bound_run_uuid 并启动 driver"
    dispatching --> queued_capacity: "崩溃恢复或临时创建失败回滚"
```

**核心调度与恢复细则**：

1. **依赖传递与无环保证**：
   - 自动生成的依赖边只能指向**创建时间早于当前工单**的 Run 或 Ticket（天然偏序无环）；人工 `ticket resolve --after` 修改依赖时，在 `TransactionBehavior::Immediate` 内做一次 DFS 环检测，拒绝任何成环边。
   - 若 Ticket B 依赖 Ticket A（`depends_on_kind = 'ticket'`），当 Ticket A 被唤醒生成 `Run A` 后，自动将 B 的依赖边无缝重绑或级联追踪至 `Run A`（继承 `trigger_stage`，默认等 `Run A` 审批合入 `delivered` 后再唤醒 B）。
2. **前置终止时的语义区分**：
   - 前置 Run A **成功交付（`delivered`）**：所有指向 A 的 `pending` 依赖边标为 `satisfied` 并记录落盘后的 `resolved_oid = M_new`；
   - 前置 Run A **失败或取消（`failed / cancelled`）**，或前置 Ticket A 被取消：
     - `dep_reason = 'conflict_wait'` → 标为 `released_on_abort`，立即解除等待（若不再有其他阻塞依赖则进入唤醒）；
     - `dep_reason = 'functional_dep'` → 标为 `failed_blocking`，工单转入 `blocked_dep_failed` 并写事件通知用户。
3. **唤醒重对齐（Wake-up Re-grounding）**：
   - 当 Ticket B 全部依赖满足且有并发空槽时，Coordinator 在 `Immediate` 事务内原子抢占 `state -> 'dispatching'`（防止双触发重复创建 Run）；
   - 事务外读取最新 `target_ref` tip（`M1`），拉取所有已满足前置 Run 的**最终落地摘要（提交说明、实际改动路径、新增契约锁）**与当前最新 **Concurrent Work Summary**；
   - 调用现有 `playbook::submit` 同款本地注入路径创建新的 `run.sqlite`、向 `qiao_coord_runs` 登记 `source_ticket_id = B.ticket_id`、更新 `qiao_coord_tickets.bound_run_uuid` 并转入 `dispatched`，最后执行 `start` 拉起 Run B 后台驱动。
4. **`dispatching` 崩溃幂等恢复**：
   - 若 Coordinator 在 `dispatching` 中途崩溃，重启时扫描处于 `dispatching` 的工单：
     - 若 `qiao_coord_runs` 中已存在 `source_ticket_id = ticket_id` 的记录 → 幂等补录 `bound_run_uuid`、`state = 'dispatched'` 并确保该 Run 的 driver 已拉起；
     - 若不存在 → 安全回退至 `queued_capacity` 重新调度，绝不产生重复 Run，也不丢失工单。

---

## 5. Pipeline JSON、CLI 与 IPC 契约变更

### 5.1 Pipeline / Node / DispatchTask 扩展（向后兼容）

所有新增字段均使用 `#[serde(default, skip_serializing_if = ...)]`，旧模板零改动可用：

```json
{
  "coordination": {
    "relation": "independent",
    "alternative_group": null,
    "depends_on_runs": [],
    "disable_concurrent_context": false
  },
  "nodes": [
    {
      "id": "delivery_queue",
      "agent": "codex",
      "role": "code",
      "expected_write_paths": ["crates/core/src/coord/**", "crates/cli/src/delivery_ext.rs"],
      "allowed_write_paths": ["crates/core/**", "crates/cli/**"],
      "exclusive_resources": ["migration:coord-db"],
      "instruction": "..."
    }
  ]
}
```

### 5.2 新增 CLI 与 `api.rs` IPC 操作（CLI-First）

#### 5.2.1 多 Agent CLI 发单与工单管理命令（Phase 1 首选工作流）

针对当前以 CLI 为主的开发与多 Agent 发单场景，提供低摩擦、脚本友好（全面支持 `--json`）的工单与态势命令：

```sh
# 1. 发单 Agent 在起草工单前先看项目活跃前沿（< 8 KiB，零副作用只读）
qiao coord brief --project "$PROJECT" --format md

# 2. 可选：先试探准入路由（看看会不会与现有 Run/待命工单撞车，不真正落库）
qiao ticket submit --project "$PROJECT" --dry-run \
  --title "支持代理配置热更新" \
  --expected-path "crates/agents/src/proxy.rs" \
  --expected-path "crates/cli/src/config.rs" \
  --check "cargo test --locked --workspace" \
  "为代理配置增加变更检测与重试回退"

# 3. 正式提交工单（由 Coordinator 自动路由：立即并行 / 等待前置审批合入后唤醒 / 拦截待裁决）
qiao ticket submit --project "$PROJECT" --json \
  --title "支持代理配置热更新" \
  --expected-path "crates/agents/src/proxy.rs" \
  --expected-path "crates/cli/src/config.rs" \
  --triage auto \
  --wake-on delivered \
  --check "cargo test --locked --workspace" \
  "为代理配置增加变更检测与重试回退"

# 4. 查看工单池与等待链、或对 needs_triage / blocked_dep_failed 工单做一键裁决
qiao ticket list --project "$PROJECT"
qiao ticket show --project "$PROJECT" 12
qiao ticket resolve --project "$PROJECT" 12 --action wait --after run_abc123
qiao ticket cancel --project "$PROJECT" 12
```

> **多 Agent 协作约定（可直接写入项目 `AGENTS.md` / Agent Skill）**：任何 Agent 在向当前仓库发工单前，先执行 `qiao coord brief --project .`，避开已有在途 Run / 待命工单的重复内容，再调用 `qiao ticket submit --project . --expected-path ...` 提交结构化工单。

> **手工 CLI Run 默认自动注册与逃生开关**：当用户不经 `qiao ticket submit`、直接调用现有命令 `qiao pipeline` / `qiao submit-auto` / `qiao start`（且绑定了 Git 项目）时，**默认自动向该项目 `coordination.sqlite` 注册该 Run 并持续同步状态**，使其立刻进入 `coord brief`、工单准入 Active Frontier 与跨 Run 碰撞雷达；同时在 CLI 提供 `--no-coord` 开关（以及 IPC 请求字段 `disable_coordination: true`），允许临时实验或纯离线隔离场景显式退出项目协调。

#### 5.2.2 完整 CLI 与 `api.rs` IPC 映射表

| CLI 命令 | `api.rs` `Operation`（snake_case） | 说明 |
| --- | --- | --- |
| `qiao coord brief --project <P> [--format md\|json]` | `CoordBrief { project, format? }` | 输出有界项目活跃前沿摘要（在途/未交付 Run、待命工单、契约锁、租约），供发单 Agent 防写重 |
| `qiao ticket submit --project <P> ... <REQUEST>` | `TicketSubmit { project, title?, request, expected_paths?, allowed_paths?, exclusive_resources?, depends_on?, dep_reason?, wake_on?, priority?, triage_mode?, dry_run?, pipeline?, dispatch?, checks?, capsule? }` | 提交工单并执行两级准入研判，返回立即创建的 Run 或等待/待裁决工单结果 |
| `qiao ticket list --project <P> [--all]` | `TicketList { project, include_terminal? }` | 列出工单池状态、依赖边、队列位置与绑定 Run |
| `qiao ticket show --project <P> <ID>` | `TicketShow { project, ticket_id }` | 查看工单准入证据、预测路径、命中重叠对象与依赖详情 |
| `qiao ticket resolve --project <P> <ID> --action ...` | `TicketResolve { project, ticket_id, action, after?, into?, split_tickets? }` | 对 `needs_triage` / `blocked_dep_failed` / `queued_waiting` 工单执行人工裁决（`parallel\|wait\|stack\|merge\|alternative\|split\|cancel`） |
| `qiao ticket cancel --project <P> <ID>` | `TicketCancel { project, ticket_id }` | 取消未派发工单并自动释放仅以 `conflict_wait` 等待它的下游工单 |
| `qiao coord status --project <P>` | `CoordStatus { project }` | 返回项目活跃 Run、待命工单计数、租约、碰撞计数与队列摘要 |
| `qiao coord collisions --project <P>` | `CoordCollisions { project, run_uuid? }` | 返回项目级 L1–L4 碰撞列表（含单 Run 与跨 Run） |
| `qiao coord preview --project <P>` | `CoordPreview { project, runs?, verify? }` | 手动触发指定 Run 集合的 L4-A/L4-B 预合并 |
| `qiao coord queue --project <P>` | `CoordQueue { project, target_ref? }` | 查看交付队列、每个条目的尝试记录与状态 |
| `qiao coord enqueue --db <DB> --task <ID> ...` | `CoordEnqueue { task, expect, review_revision, mode, approval_policy, message? }` | 将受测候选加入项目交付队列 |
| `qiao coord reorder --project <P> ...` | `CoordReorder { project, target_ref, order }` | 调整队列顺序并作废受影响的下游预合并/重放缓存 |
| `qiao coord reapprove --project <P> --entry <E> --attempt <A> --expect <SHA>` | `CoordReapprove { ... }` | 对 `needs_reapproval`（如 AI 调解后）的队列候选进行二次批准 |
| `qiao coord resolve --project <P> --entry <E> ...` | `CoordResolveConflict { ... }` | 手动触发或指定 Agent 调解队列冲突（或人工解完后继续验证） |
| `qiao coord expand-scope --db <DB> --task <ID> ...` | `CoordExpandScope { ... }` | 批准 `allowed_write_paths` 越界扩围并重算冲突 |
| `qiao coord mark-overlap --project <P> --collision <ID>` | `CoordMarkOverlap { ... }` | 将指定碰撞标记为 `intentional` 或解除屏蔽 |
| `qiao coord events --project <P> --after <SEQ>` | `CoordEvents { project, after, limit }` | 增量拉取项目级协调事件 |

`WireModels.swift` 中的 `BackendCapability` 新增细粒度能力检测标识：`coordBrief`、`coordTickets`、`coordStatus`、`coordCollisions`、`coordQueue`、`coordPreview`、`coordScope`，确保新旧 CLI 版本间向后兼容降级。

---

## 6. macOS 桌面端信息架构（QiaoKit + QiaoUI，Phase 1 最小闭环 + Phase 2 补全）

Phase 1 与 Rust 后端/CLI **同步落地桌面端最小可用闭环**，Phase 2 在此基础上补全完整项目级工作台。架构上保留现有单 Run 内的 `CollisionRadarView`、`ConflictResolverView`、`ContractLockView`，并在**项目分组层**新增 `ProjectCoordinationStore`（订阅 `coord_events`）：

- **Phase 1 同步落地（最小可用桌面端）**：
  1. `ProjectCoordinationStore` 接入 `coord_status`、`coord_collisions`、`coord_queue`、`coord_enqueue`、`ticket_list`；
  2. 项目侧栏 / 顶栏增加**跨 Run 文件重叠徽章与摘要浮层**，实时提示当前仓库的并行冲突风险；
  3. 交付队列基础视图（`DeliveryQueueView`）+ 升级现有 [ApprovalBar.swift](file:///Users/ke-qiao/Developer/Qiao/apps/macos/Sources/QiaoUI/ApprovalBar.swift) 的“交付…”弹窗：支持一键“**加入交付队列**”（默认零冲突自动落盘，可切保守模式），展示队列状态、保留的冲突工作树快捷跳转与二次确认按钮。
- **Phase 2 完整工作台（三大项目级视图）**：
  1. **Project Activity & Ticket Queue（项目并行态势与工单收件箱）**
     - 上半区展示同一仓库下所有活跃与“已完成未交付”的 Run、各自当前 Agent、关系标签（`Independent` / `Dependent` / `Alternative`）、`expected` 与实际修改路径概览、以及当前最高碰撞风险徽章；
     - 下半区展示待命工单池（`queued_waiting` / `queued_capacity` / `needs_triage` / `blocked_dep_failed`）及其等待依赖链，支持一键裁决、调序或取消。
  2. **Conflict Center（项目冲突中心）**
     - 统一聚合单 Run 与跨 Run 碰撞，按 `Critical -> High -> Medium -> Low` 分组，支持按 L1/L2/L4-A 结果筛选；
     - 卡片内直接展示共祖区间对比、轻量预合并状态，并提供快捷操作：**查看双方 Diff**、**执行 L4-B 验证预合并**、**发纠偏提示**、**进入 AI 调解**、**批准扩围**、**标记为有意重叠**。
  3. **Delivery Queue 增强版**
     - 支持拖拽调序（弹轻提示说明会重算后续项验证）、暂停/恢复队列，以及对 `needs_reapproval` 项一键展开 `remerge-diff` 执行二次批准。

---

## 7. 分阶段施工路线与代码模块落点

| 阶段 | 核心交付范围 | 主要新增 / 改造模块 |
| --- | --- | --- |
| **Phase 1（P0 · 后端 + CLI + 桌面端最小闭环同步进行）** | 1. `coordination.sqlite` 存储（含工单池、交付队列与 `qiao_coord_landed_contracts`）与 `project_id` 识别；<br>2. `qiao pipeline/submit-auto/start` 默认自动注册（含 `--no-coord` 逃生开关）；<br>3. 上游态势板 `qiao coord brief` + 工单命令行 `qiao ticket submit/list/show/resolve/cancel`（含 `--dry-run` / `--json`）；<br>4. **Tier 1 确定性准入研判** + `defer_after`（默认等前置审批合入 `delivered` 后自动唤醒重对齐）+ `max_concurrent_runs` 并发预算；<br>5. 跨 Run 冲突雷达（**L1 路径 + L2 共祖区间 + L4-A 无 worktree `merge-tree`**）；<br>6. 按需单实例项目 Coordinator 后台进程与统一交付队列（默认 `auto_on_clean_replay` 零冲突自动落盘 + **冲突保留现场** + 原子 CAS 交付）；<br>7. `qiao gc` 与 `project-runs` 适配；<br>8. **macOS 端最小闭环**：`ProjectCoordinationStore`、跨 Run 碰撞提示、`DeliveryQueueView` 基础版与 `ApprovalBar` 接入入队交付。 | `crates/protocol/src/coordination.rs`（新）<br>`crates/core/src/coord_store.rs`（新）<br>`crates/cli/src/coord/`（新：daemon、brief、tickets、triage、radar、merge_tree、queue）<br>`crates/cli/src/delivery_ext.rs`、`playbook.rs`、`gc.rs`、`api.rs`、`main.rs`<br>`apps/macos/Sources/QiaoKit/ProjectCoordinationStore.swift`（新）、`QiaoIPCClient.swift`、`WireModels.swift`<br>`apps/macos/Sources/QiaoUI/DeliveryQueueView.swift`（新）、`ApprovalBar.swift`、`RootView.swift` |
| **Phase 2（P0 · Tier 2 AI 准入研判、范围规划、跨 Run AI 调解与桌面端完整视图）** | 1. **Tier 2 按需轻量只读 AI Triage**（模糊工单路径预测、语义查重、互斥拦截与拆单建议，离线/超时自动降级 Tier 1）；<br>2. `expected_write_paths` / `allowed_write_paths` 校验与扩围流；<br>3. 新建/唤醒 Run 时自动向 Planner 注入并发工作摘要与前置落地摘要；<br>4. 抽离通用 `ConflictMediationEngine`，打通交付队列的跨 Run AI 冲突调解（含同批次跨 Run 契约守护与强制二次审批）；<br>5. `independent / alternative` 关系支持；<br>6. 补全 macOS 桌面端完整三视图（Project Activity & Ticket Queue、Conflict Center、Delivery Queue 拖拽调序与 `remerge-diff` 审阅）。 | `crates/core/src/pipeline.rs`、`dispatch.rs`、`contract_gate.rs`<br>`crates/cli/src/coord/triage_ai.rs`（新）、`crates/cli/src/mediation.rs`（新）、`conflict_resolver.rs`<br>`apps/macos/Sources/QiaoUI/{ProjectActivityView,ConflictCenterView}.swift`（新）、`DeliveryQueueView.swift` |
| **Phase 3（P1 · 持续预合并、候选堆叠与 MCP 发单接入）** | 1. 事件驱动的 L4-B 编译/测试持续预合并（两两 + 队列前缀组合，复用 `build_cache_dir`）；<br>2. `dependent` 跨 Run 依赖与工单 `--wake-on candidate` 堆叠模式（`candidate_sha` 过期联动）；<br>3. 分层自动协调（Native CLI `qiao-guidance.md` 自动避让 + Diff 观测；MCP 结构化协商）；<br>4. 暴露 MCP 工具 `get_project_board` / `submit_ticket`。 | `crates/cli/src/coord/preview.rs`（新）、`crates/cli/src/coord/negotiator.rs`（新）<br>`crates/mcp/src/coding.rs`、`crates/mcp/src/lib.rs`<br>`crates/core/src/state_machine.rs` |
| **Phase 4（P2 · 深度分析与多机扩展）** | 1. L3 Tree-sitter 符号级冲突分析；<br>2. `exclusive_resources` 独占逻辑资源 Fenced Lease；<br>3. 结合 `adversarial_review` 的语义矛盾自动研判；<br>4. 接入 Hub 实现多机 Worker 的远程范围上报与租约协调。 | `crates/cli/src/coord/symbols.rs`（新）<br>`crates/core/src/hub_store.rs`、`crates/cli/src/hub.rs` |

---

## 8. 故障恢复与并发验收测试矩阵（C1–C21）

所有验收用例均使用本地临时 Git 仓库与离线确定性测试进程，纳入 `cargo test --locked --workspace`（含 `apps/macos` `QiaoKitTests` 协议与状态机单测）：

| 编号 | 阶段 | 验收场景 | 必证结果 |
| --- | --- | --- | --- |
| **C1** | P1 | 两个独立 Run 修改不同文件，同时入队 | 队头 A `ff-only` 落盘，B 自动 Clean Replay 到 `M1`、复测通过并顺序交付，主分支包含两者全部改动 |
| **C2** | P1 | 两个独立 Run 修改同一文件不同函数（行距 > 3 行） | 雷达判定 L2 分离 + L4-A `merge-tree` 干净（风险 `low`），交付队列自动合并复测通过 |
| **C3** | P1 | 两个独立 Run 修改同一文件同一行 | 雷达立刻标记 `high`（L4-A 确认文本冲突）；入队重放冲突时**保留双方成果与冲突 worktree**，绝不静默删树 |
| **C4** | P1 | 两个 Run 并发调用 `coord enqueue` / 交付推进 | 同一 `target_ref` 严格串行发布，无竞态覆盖或双写 |
| **C5** | P1 | 队头 Run 验证期间，用户在主仓手动新增提交或修改工作区 | 检测到 `HEAD != expected_target_oid` 时自动作废旧候选并重新变基复测；主仓脏工作区时暂停落盘并完整保留用户未提交改动 |
| **C6** | P1 | Run A 已完成集成但尚未交付，此时 Run B 启动并改同一文件 | 已完成未交付的 Run A 仍被计入项目冲突雷达，不会出现盲区 |
| **C7** | P1 | 关闭桌面端（甚至断开所有 IPC 连接） | 后台单实例 Project Coordinator 继续完成队列重放、复测、工单唤醒与状态推进 |
| **C8** | P1 | Coordinator 在 `rebasing` / `verifying` / `applying` 任意阶段被 `SIGKILL` | 重启后核对实际 Git `HEAD` 与尝试账本，幂等恢复不丢提交、不重复交付 |
| **C9** | P1 | 通过 symlink 或额外 linked worktree 路径提交同一仓库的两个 Run | 归一化 `git-common-dir` 映射到同一 `project_id`，跨路径正确共享同一协调库 |
| **C10** | P1 | 运行 `qiao gc` 清理旧记录 | 自动跳过仍在队列中、保留冲突现场、或被活跃子 Run / 待命工单依赖的 worktree 与 refs |
| **C11** | P2 | 跨 Run 交付触发 AI Conflict Resolver 并调解成功 | 即使项目默认 `auto_on_clean_replay`，AI 调解结果仍强制进入 `needs_reapproval` 并附带 `remerge-diff`，人工二次批准后才落盘 |
| **C12** | P2 | Agent 修改超出 `allowed_write_paths` | 保留 worktree 与已做工作，阻断进入集成；批准 `expand-scope` 后直接放行，无需重跑编码 |
| **C13** | P2 | 两个 Run 标记为同组 `alternative` 且大面积修改同一文件 | 雷达自动归类为 `intentional_overlap` 不刷屏报错；队列禁止同时合入两者 |
| **C14** | P2 | Run A 锁定 `contract_lock_paths` 并合入 `M1`；同批次旧 Run B（基线 `M0`）调解触碰该契约文件；后续新 Run C（基线 `M1`）正常修改该文件 | Run B 触发 `contract_path_violation` 被拒绝并保留现场；Run C 放行不阻拦；待所有早于 `M1` 的并行 Run 终结后该历史契约记录自动退休（`active = 0`） |
| **C15** | P1 | 仓库同时存在在途 Run A、已完成未交付 Run B 与排队工单 C，执行 `qiao coord brief` | 输出完整覆盖三者的路径与契约锁且体积严格有界（≤ `8 KiB`），`--dry-run` 准确命中重叠目标且零副作用 |
| **C16** | P1 | Run A 正在修改 `api.rs`，新工单 B 同样声明 `api.rs` 并提交 | Tier 1 准入路由自动置为 `queued_waiting`（`conflict_wait`, `delivered`），不建 worktree；待 A 审批交付把主线推至 `M1` 后，B 自动基于 `M1` 唤醒创建 Run B 并注入 A 的落地摘要 |
| **C17** | P1 | 工单 B 以 `conflict_wait` 等 Run A，工单 C 以 `functional_dep` 等 Run A；随后 Run A 被取消/失败 | 工单 B 依赖自动释放并立即在 `M0` 唤醒启动；工单 C 转入 `blocked_dep_failed` 等待人工裁决，绝不盲跑 |
| **C18** | P1 | 工单 B 正排队等 Run A，新工单 C 不碰 A 但与 B 高度重叠；另提交多个无重叠工单超过 `max_concurrent_runs` | C 受 Reservation Barrier 约束排在 B 后不插队；超额无重叠工单入 `queued_capacity`，有 Run 结束立即按 `priority -> FIFO` 补位 |
| **C19** | P1 | Coordinator 在唤醒工单进入 `dispatching` 后被 `SIGKILL` | 重启后核对 `qiao_coord_runs.source_ticket_id`：已建 Run 则幂等收口为 `dispatched` 并确保 driver 启动，未建则回滚重调，绝不双发 Run |
| **C20** | P2 | 提交未带 `--expected-path` 的模糊自然语言工单或与在途 Run 语义重复的工单 | `triage_mode = auto` 触发 Tier 2 只读研判识别路径重叠/重复并拦截至 `needs_triage`；离线或超时场景下自动安全降级至 Tier 1 规则，不卡死提单 |
| **C21** | P1 | 用户直接执行 `qiao pipeline` / `qiao start`（分别测试默认模式与传入 `--no-coord`） | 默认自动注册进 `coordination.sqlite` 并对 `coord brief` / 碰撞雷达可见；传入 `--no-coord` 时完全不写入协调库，纯单 Run 隔离运行 |

---

## 9. 已冻结的核心策略决策汇总（RFC v1.2 定稿）

以下全部策略默认值已确认冻结，直接作为 Phase 1–4 实施契约：

1. **交付队列默认审批策略**：`default_approval_policy = 'auto_on_clean_replay'`——用户入队时签发审批后，只要重放**零文本冲突 + 契约无违约 + 全量复测全绿**即自动原子落盘；一旦经过 AI 冲突调解，**强制 `needs_reapproval`** 人工审查 `remerge-diff` 后再落盘（单次入队仍可覆盖为 `manual_reapprove`）。
2. **跨 Run 活跃契约锁有效期**：**仅保护同批次并行 Run**——Run A 合入目标分支成为 `M_landed` 后，其契约锁写入 `qiao_coord_landed_contracts`，仅通过 Git 祖先判定 `¬is_ancestor(M_landed, peer.base_oid)` 约束早于 `M_landed` 启动的并行 Run；该批旧 Run 全部终结后自动退休，绝不阻碍未来新开的 Run 迭代修改同一路径。
3. **Phase 1 交付范围**：**Rust 后端 + CLI/IPC + 自动化验收（C1–C10、C15–C19、C21）与 macOS 桌面端最小闭环同步进行**（含 `ProjectCoordinationStore`、跨 Run 碰撞提示、`DeliveryQueueView` 基础版与 `ApprovalBar` 接入入队交付）；完整三视图（Project Activity & Ticket Queue、Conflict Center、拖拽调序与 `remerge-diff` 深度审阅）在 Phase 2 补齐。
4. **手工 CLI Run 注册策略**：`qiao pipeline`、`qiao submit-auto`、`qiao start` 在绑定 Git 仓库时**默认自动注册**到项目 `coordination.sqlite`，并提供 `--no-coord`（及 IPC `disable_coordination: true`）逃生开关按需退出。
5. **高重叠工单默认唤醒时机**：`default_ticket_wake_stage = 'delivered'`——排队等待前置 Run 审批合入目标分支后再基于最新 `HEAD` 自动唤醒重对齐；保留 `--wake-on candidate` 作为显式堆叠选项。
6. **准入研判默认模式**：`default_triage_mode = 'auto'`——采用两级混合研判（Tier 1 零 Token 确定性快速路径优先 + Tier 2 仅在路径缺失或灰区嫌疑时按需触发只读 AI 研判，离线/超时安全降级）。
