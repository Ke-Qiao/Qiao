# Qiao 跨平台异构节点并发驱动技术架构方案（v2 契约修订版）

- **状态**：v2 架构契约修订定稿（Phase 1 已启动；本规格作为 Phase 2/3 冻结契约基线）
- **对应需求**：[cross-platform-workers-requirements.md](cross-platform-workers-requirements.md)
- **对齐基线**：SQLite v5 四层服务契约与 F1–F8 故障恢复基线（[service-phase1-acceptance.md](service-phase1-acceptance.md)、[backend-api.md](backend-api.md)）

---

## 0. 核心不变量与契约边界总览（v2 修订要点）

在保持「macOS 单控制面 + 每运行独立 `run.sqlite` + 常驻 Hub + 脱敏孤儿 Bundle 下发与真实基线树 Overlay + 统一逻辑服务 `codex` 与 `Placement` 分离」主架构不变的前提下，本修订版将四条关键正确性边界固化为硬性契约：

1. **远端何时仍有执行权（Fencing vs. Physical Stop）**：控制面保证**过期/取消/被取代的 claim 绝无可能续租或发布结果**（状态机强围栏）；远端进程物理停止由平台监管器尽力执行，默认隔离编码任务允许网络分区下的短暂算力重叠（`fenced_lease`），有外部副作用或独占硬件的任务可显式要求严格停机证明（`require_verified_stop`）。
2. **哪个节点能代表哪个任务（Node-Bound Principal）**：认证主体精确绑定到 `(run_uuid, node_id, service_id)`，请求体中的 `node_id` 仅作一致性核对、绝不作为身份来源；区分**首次领单、活跃写操作、终态幂等重放、清理停机确认**四类独立校验谓词。
3. **主控最终接收了什么代码（Zero Silent Mutation & Three-Tree Audit）**：控制面**绝不静默改写**远端已测试通过的文件内容（如猜测性 CRLF 替换）；回传 Bundle 先在隔离对象库（Quarantine）解包受检，再通过 `B_real × S_base × W_cand -> T_cand` 三树不变量核验，严防远端“新建”同名文件覆盖真实基线中因导出策略隐藏的受保护文件（如 `.env`）。
4. **测试结果究竟对应哪个版本（Merged-Candidate Check Receipt）**：LLM 会话内自跑测试与合并前单分支自测均不构成合并产物的跨平台通过证明；Phase 3 纳入由 Worker 监督器直接对权威合并提交 `C_merged` 的确定性脱敏视图执行固定检查命令并签发 `CheckReceipt` 的最小闭环。

---

## 1. 四个核心架构决策：方案对比与最终选型

### 决策 1：跨机通信拓扑与传输协议（Transport & Discovery）

| 评估维度 | 方案 1A（选定）：常驻 Hub + Worker 主动连出（WSS 控制流 + HTTPS 二进制流） | 方案 1B：MCP Streamable HTTP（配合 `resource_link` 外部资源） | 方案 1C：macOS 通过 SSH（含 `ControlMaster` 复用）拉起远端 `qiao-worker stdio` |
| --- | --- | --- | --- |
| **Windows 普通用户接入体验** | **高**：无需管理员权限安装/启用 `sshd` 或配置入站防火墙；直接在已登录的普通用户会话启动 `qiao-worker.exe connect`，完整保留用户态 `PATH` 与 Codex 登录凭据 | 高（同为主动连出） | **低**：Windows 默认未启用 OpenSSH Server；管理员组账户存在 `administrators_authorized_keys` ACL 陷阱；非交互 SSH 会话易出现 DPAPI/环境变量不一致 |
| **多运行复用与跨运行槽位调度** | **原生契合**：Hub 常驻维护在线节点池、跨 `run.sqlite` 统计节点并发槽位，并在未创建任何 `run.sqlite` 前直接服务 `doctor` / `inventory` / `models` | MCP 语义面向模型工具调用，缺少节点槽位预留、主动抢占取消与运行池生命周期原语 | 虽可通过 `ControlMaster` / `ControlPersist` 省去重复握手，但仍需控制面主动维护到各主机连接并在单管道上自建多路流控 |
| **控制流与大对象传输解耦** | **清晰**：WSS 专职低延迟唤醒与取消推送；HTTPS 流式传输 Git Bundle 与测试日志，独立超时与重试策略 | 可借 `resource_link` 拆出大对象下载，但需同时维护 MCP 会话与额外文件服务两套鉴权绑定 | 单条 stdio 字节流混传控制帧与数十 MB Bundle 易产生队头阻塞 |

**最终选型：方案 1A —— 本机常驻 Control Hub + Worker 主动连出的 WSS / HTTPS 双通道协议**。

- **TLS 预置公钥指纹绑定（Pre-Shared SPKI Pinning，禁用隐式 TOFU）**：
  - V1 不采用“首次连接盲信（TOFU）”。`qiao hub init` 生成持久化服务端证书后，`qiao worker enroll` 输出明确包含 `--tls-pin sha256:<hex>` 的接入参数，由操作者与节点 Token 一并通过可信渠道交付给 Worker。
  - **密钥轮换支持**：`qiao-worker connect` 支持传入多个 `--tls-pin`（主证书指纹 + 轮换候选指纹）；`qiao hub rotate-cert --stage` 支持平滑双指纹过渡。
- **节点身份与运行权限强绑定（消除 `node_id` 伪造面）**：
  - Hub 通过连接级 `Authorization: Bearer qnode_<64hex>` 查表确定唯一可信的 `authenticated_node_id`。请求正文中的 `node_id` 仅作相等性断言，**严禁作为身份来源**。
  - 在每个挂载到 Hub 的 `run.sqlite` 中，服务凭据按 **`(run_uuid, node_id, service_id)`** 签发（`qiao_service_credentials.bound_node_id = node_id`）。从领单、下载快照 Bundle、心跳、上报 Activity、上传候选 Bundle、提交结果到停机确认，**每一步都强制核验当前凭据的 `bound_node_id` 有权访问该 Run 且精确等于该 `claim_seq` 绑定的 `worker_node_id`**。

---

### 决策 2：远端代码工作区同步协议（Workspace Sync & Candidate Transport）

**最终选型：下行单提交脱敏孤儿 Bundle（`S_base`）+ 上行隔离解包增量 Bundle（`S_base..W_cand`）+ 控制面真实基线树三方核验 Overlay（`T_cand`）**。

#### 2.1 单提交孤儿工作区的明确能力范围
| Git 能力项 | 远端 Worker 工作区支持状态 | 说明 |
| --- | --- | --- |
| `git status` / `git diff` / `git add` / `git commit` | **完整支持** | `HEAD` 指向单提交脱敏基线 `S_base`，Codex 在回合内无论是不提交还是多次 `git commit` 均由 `S_base..HEAD` 完整捕获 |
| `git rev-parse HEAD` / 单提交 `git log -1` | **支持**（OID 为 `S_base` 而非宿主 `B_real`） | 满足构建脚本检查 Git 仓库存在性；不提供历史提交图或标签描述 |
| 仓库内 `.gitattributes`（`text`/`eol`/`working-tree-encoding`） | **支持并尊重冻结规则** | 仅隔离宿主全局/系统 Git 配置，保留快照树内受控的 `.gitattributes` 行为 |
| 历史 `git log` / `git blame` / Git Tags | **有意不含** | 历史提交与标签不入包，防止历史记录中的密钥与敏感文件外泄 |
| Submodules (`160000`) / Git LFS 外部对象 / Git Hooks | **V1 不支持（Fail-Closed）** | `hooksPath` 强制置空；`160000` 子模块在 `S_base` 中省略并列入受保护路径，禁止远端篡改 |

#### 2.2 按平台与文件系统能力生成物化配置
所有 Worker 端 Git 调用统一设置 `GIT_CONFIG_NOSYSTEM=1`、`GIT_CONFIG_GLOBAL` 指向空设备（Unix `/dev/null`、Windows `NUL`），并注入 `-c core.autocrlf=false -c core.safecrlf=false -c core.hooksPath=<empty> -c commit.gpgSign=false` 以屏蔽宿主全局干扰（同时保留仓库 `.gitattributes` 声明的属性）。文件系统相关开关按工作区实测能力生成并记入 `MaterializationProfile`：
- **Linux / macOS**：`core.filemode=true`、`core.symlinks=true`（检出前校验 `S_base` 内所有 `120000` 目标均为不越界的相对路径）。
- **Windows（或不支持符号链接的文件系统）**：`core.filemode=false`、`core.symlinks=false`、`core.protectNTFS=true`、`core.longpaths=true`。仅当 `symlinks_native == false` 时，`S_base` 中的 `120000` 占位文件设为只读并列入本地保护清单，禁止作为普通文件提交修改。

#### 2.3 零静默改写原则与执行位规则
1. **换行符规则（Fail-Closed，绝不静默改写已测内容）**：
   - 控制面**原样保留** Worker 提交的所有合法 blob 字节，不做猜测性 CRLF->LF 替换，确保入库字节与测试字节严格一致。
   - 若 `S_base` 中原本为纯 LF 且无 `.gitattributes` `crlf` 声明的已有文件被整文件翻转为 CRLF，在提交校验阶段直接以 `unexpected_eol_flip` 拒收并说明原因（保留租约供修正重测），绝不暗中改写；远端刻意新增的 CRLF 测试夹具原样保留。
2. **可执行位（`100755` vs `100644`）明确政策**：
   - `filemode_native == true` 时严格采用 `W_cand` 的文件模式；
   - `filemode_native == false`（Windows）时，不依赖“修改 vs 删除重建”启发式猜测：对 `B_real` 已存在的同路径普通文件默认继承 `B_real` 的执行位，仅当提交信封 `explicit_mode_changes` 显式声明变更时才修改模式；新增文件采用 `W_cand` 索引记录的模式。

#### 2.4 隔离解包（Quarantine）与三树不变量校验
1. **隔离沙箱解包**：回传 `delta.bundle` 先在临时隔离对象库解包，限制包大小（`<= 64 MiB`）、对象数（`<= 50,000`）与解压总字节数（`<= 256 MiB`），核对前置提交等于当次快照 `S_base` 且仅含预期候选引用。
2. **三树联合授权核验（`B_real` × `S_base` × `W_cand` -> `T_cand`）**：
   设受保护路径全集为 `B_real` 导出至 `S_base` 时被省略的所有路径与 `S_base` 中脱敏只读路径的并集：
   - **既有导出路径**：在 `S_base` 中已存在且发生变更或删除的路径，必须满足快照冻结的 `patch_writable == true`；
   - **远端新增路径**：必须通过冻结的 `normalize_path` 与 `!export_policy.denied`，且**不得与 `B_real` 中任何被省略路径发生精确或大小写折叠碰撞（含目录/文件前缀替换）**；
   - **Overlay 后全树复核**：确认 `T_cand` 中所有受保护路径的 `oid`、模式及存在性与 `B_real` 完全一致，并检查 `T_cand` 全量最终路径集合无新增大小写冲突（含同次提交同时新增 `Foo.rs` 与 `foo.rs`）。
3. **账本绑定的候选来源校验**：允许远端候选 `worktree: None`，但 `integrator`、`review` 与 `approve` 必须通过 SQLite 账本核对 `(task_id, attempt, snapshot_id, worker_node_id, bundle_digest, submission_seq, candidate_commit_oid)` 与私有 Git ref 的完整对应关系。

---

### 决策 3：节点路由、向后兼容默认池与跨运行槽位控制

1. **默认保持本机执行行为（Opt-In 远端池）**：
   - 未配置 `worker_pool` 且无 `runs_on` 的旧模板默认采用 `worker_pool = "local_only"`，`{"agent": "codex"}` 仅在本机执行，不会因远端机器接入 Hub 而隐式外发代码或切换工具链。
   - 操作者在运行或管线级显式设置 `"worker_pool": "auto"` 后，缺省 `Placement` 才在已授权节点池中匹配；单个节点显式声明 `runs_on` 仅放行该节点按约束匹配。
2. **本机与远端对等并发**：本机 macOS 与远端在线节点同为候选执行位置，按任务 `Placement` 与空闲容量独立并行领单。
3. **跨运行节点槽位计量**：Hub 统一维护每个 `node_id` 的跨 `run.sqlite` 槽位预留，确保多运行并发时单节点总活跃任务数不超过 `max_concurrency`，并在 Hub 重启后从活跃 `qiao_claim_leases` 与重连上报状态重建占用。

---

### 决策 4：`integrator` 权威合并 + Phase 3 最小远端最终候选检查 + 监管能力分级

1. **Phase 3 纳入最终合并候选跨平台检查（`CheckReceipt`）**：
   - macOS 控制面生成权威合并提交 `C_merged`，导出遵守 `ExportPolicy` 的确定性测试快照（`exported_test_tree_oid`），交由目标平台 Worker 监督器直接运行固定 `check` 命令；
   - 收据绑定 `candidate_commit_oid`、`review_revision`、`exported_test_tree_oid`、`export_policy_digest`、`check_spec_digest`、`worker_node_id`、`os`/`arch`、`containment_level`、`exit_code` 与 `log_sha256`；
   - 未通过全部 `required_checks` 的合并候选不得标记为跨平台通过。
2. **进程监管分级（`ContainmentLevel`）**：
   - **Windows 10/11（`StrictJobObject`）**：采用 `EXTENDED_STARTUPINFO_PRESENT` + `PROC_THREAD_ATTRIBUTE_JOB_LIST` 使进程创建即入 `KILL_ON_JOB_CLOSE` Job Object，启动后校验 `IsProcessInJob`，嵌套受限时直接拒绝启动（Fail-Closed）；
   - **Linux（`StrictCgroupV2` vs `BestEffortSession`）**：具备委托可写 cgroup v2 子树时使用每尝试独立 cgroup + `cgroup.kill` 提供严格停止证明；普通环境使用 `setsid` + `killpg` + `/proc` 双采样，定位为尽力清理，存在未知脱离会话孤儿时不签发严格停止确认；
   - **macOS（`StrictKernelGeneration`）**：使用 XNU 单调进程代际与出生父代际追踪。

---

## 2. 四类服务端校验谓词与租约看门狗规则

### 2.1 校验谓词分离

| 操作 | 校验谓词 | 核心约束 |
| --- | --- | --- |
| 首次领取、接管 | `verify_claim_eligibility` | 凭据活跃、跨 Run 槽位已预留、排队与依赖满足、`Placement` 匹配、预算与 `task_rev` CAS 通过 |
| `heartbeat`、`activity`、Bundle 读写、首次 `submit`/`fail`、Phase C 发布 | `verify_live_claim` | 凭据活跃 + `bound_node_id == lease.worker_node_id` + `claim_token` 匹配 + 未取消/未审批 + 未过 `expires_at_ms` 与 `deadline_at_ms` |
| 已提交请求的幂等重放 | `verify_receipt_replay` | 凭据活跃 + `bound_node_id` 与请求哈希绑定，原样重放历史终态回执 |
| 停机确认 `/stopped` | `verify_cleanup_attestation` | 允许 `active` 或 `draining` 凭据在 `cancel`/超时后调用；绑定原 `(run_uuid, node_id, claim_seq, claim_token)`，仅记录该旧 `claim_seq` 的清理事实并释放槽位，不恢复执行权、不影响新 claim |

### 2.2 全生命周期心跳与扣除 RTT 的看门狗
1. **启动时机**：Worker 在收到 `Claimed` 响应的瞬间即启动心跳循环与本地看门狗，覆盖 **Bundle 下载 -> 检出 -> 选模检查 -> Codex 执行 -> 进程清理 -> 捕获打包 -> Bundle 上传 -> 等待提交响应** 全过程。
2. **扣除 RTT 计算**：每次发出请求前记录本地单调时间 `t_req_sent` 与递增序号 `hb_seq`；仅接受最新序号响应，按 `kill_deadline = t_req_sent + ttl_remaining_ms - safety_margin` 更新本地自毁时限（自动扣除网络往返耗时）。
3. **两层承诺**：主控通过状态机与 fencing 强保证失效 claim 无法影响当前尝试；执行端尽力在失租后尽快终止进程，需要严格避免并发外部副作用的任务通过 `redispatch_policy = "require_verified_stop"` 要求收到严格清理证明后才重派。

---

## 3. 分阶段施工与故障验收矩阵（F9–F17）

1. **Phase 1（已启动）**：落地 `qiao-protocol` 与 `qiao-sys` 跨平台原语拆分，解耦 `qiao-agents`，实现 Windows `PROC_THREAD_ATTRIBUTE_JOB_LIST` 监管与 Linux `StrictCgroupV2`/`BestEffortSession` 分级，确保本机离线测试全绿并具备真实 Windows MSVC 原生构建测试闭环。
2. **Phase 2**：冻结并实现 SQLite v6 契约、节点身份绑定、隔离解包与三树核验 Overlay、`qiao-worker` 与 Hub 跨运行槽位调度，通过 F1–F8 及 F9–F16 故障测试。
3. **Phase 3**：实现 `C_merged` 最小远端检查收据（`CheckReceipt`）、远端模型目录聚合与桌面端管理接口，在 Mac + Windows 11 + Linux 实机完成完整跨平台验收（含 F15、F17）。
4. **Phase 4**：检查缓存、高级编排与桌面端检视体验增强。

| 编号 | 故障验收场景 | 必证结果 |
| --- | --- | --- |
| **F9** | 心跳响应延迟 >3s 或监督器被暂停 | 延迟按 `t_req_sent` 扣除；被暂停越过 TTL 时不宣称旧执行已停止，且旧 claim 绝不能发布结果 |
| **F10** | `cancel` 或超时后才收到 `/stopped` | 正常登记对应旧 `claim_seq` 的清理事实，不恢复其执行权，不影响新 claim |
| **F11** | 两个 Run 竞争同一 `max_concurrency = 1` 节点 | 跨 Run 总占用不超过容量；Hub 重启后可从活跃租约重建占用 |
| **F12** | Worker 在请求正文伪造其他 `node_id` | 无法借此领取或访问他人的 claim、快照 Bundle、提交或停机通道 |
| **F13** | 远端“新建”真实基线中的隐藏路径（如 `.env`）或大小写冲突文件 | 拒绝覆盖，宿主受保护内容逐字节不变 |
| **F14** | 含 `.gitattributes`、CRLF 测试夹具、符号链接的仓库 | 物化与提交符合明确政策，主控零静默改写 |
| **F15** | 两分支分别自测通过、合并后 `C_merged` 在某平台失败 | Phase 3 最终候选检查阻止将其标记为跨平台通过 |
| **F16** | Bundle 已落盘，Hub 重启恢复时租约已过期或已取消 | 不重新运行模型，也不绕过 Phase C 发布旧结果（标记为 `orphaned_stale`） |
| **F17** | Windows 启动异常/嵌套受限、Linux 后代另建 session | Windows 无孤儿挂起残留且受限时拒绝启动；Linux 如实报告监管等级，不伪造严格停机确认 |
