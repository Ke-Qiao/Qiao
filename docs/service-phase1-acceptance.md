# 多宿主服务契约 · Phase 1 验收记录

2026-11-22，在 `main` 的 `cdce7649e045c49b89f63a997f14b5efda6f295d` 及交接时已有的工作树上验证。Linux aarch64，Rust 1.100.0。全工作区 **130 个 Rust 测试通过，0 失败、0 忽略**，其中 24 个是本轮 F1–F8 故障用例。`qiao-core` 为 47 个单测和 13 个集成测试；交接时失败的部分集成覆盖检查已通过，未放宽原断言。

## 操作者：批准看到的版本

整次运行完成后，执行 `qiao --db "$DB" review "$TASK"`，核对 diff 和测试日志，保存**同一份回复**的 `commit` 和 `review_revision`。普通开发任务或尚未发布的集成结果可以查看，但版本为 `null`，不能批准。不要从之后的 `snapshot` 补填版本。

```sh
qiao --db "$DB" approve --project "$PROJECT" --task "$TASK" \
  --expect "$COMMIT" --review-revision "$REVIEW_REVISION"
```

若批准被中断，重试原来的任务、提交号和版本。Qiao 持有本次运行的 `approve.lock`，在短事务中记录 `applying`，释放 SQLite 写锁后才操作 Git。目标分支已经到候选时只补批准记录，不覆盖用户后续的未提交修改；仍在基线时，校验来源、测试证据和干净工作区后快进；目标为其他提交或分支时，保留 `applying`、返回错误，不重置 Git。重复成功只产生一次批准事件。此锁协调同一运行的 Qiao 调用，不代替操作者对其他 Git 写入的协调。[IPC 字段及返回值](backend-api.md)

## 故障证据

| 验收项 | 用例数 | 实际断言 |
| --- | ---: | --- |
| F1 领取与接管重放 | 3 | 重放返回原收据，`lease_active` 按重放当时判断；快照构建期间重复请求不再领一个任务，收紧执行授权也不能绑定新租约。 |
| F2 租约与硬截止 | 4 | 无清扫、无接管仍拒绝过期写入和错配任务或凭据；续租不越过 `deadline_at_ms`。Phase B 或恢复重建跨过 TTL 时，C 不发布。 |
| F3 版本与预算竞争 | 3 | 两个连接用相同 `task_rev` 写入只有一方成功；选模与接管竞争只给获胜的接管记账；两项任务不能同时花掉最后一份预算。 |
| F4 终态收据 | 1 | 已完成且过期后可重放原提交与原业务拒绝；不同载荷、其他服务、错误 claim token 和已吊销凭据均不可取代原操作。 |
| F5 提交恢复 | 7 | 覆盖 payload 落盘后 A 前、A 后 B 前、B 中 marker 前、marker 后 C 前四个窗口。合法旧代 marker 在新代仍 preparing 时也不能发布；另验载荷完整性、恢复出的拒绝回执及 native/builtin 不升代重做。 |
| F6 审批恢复 | 4 | 两次实际集成检查可得到同一 OID；旧版本仍拒批。临时 Git 仓库分别验证基线、候选、未知 HEAD 三个分支，并核对工作区与批准事件。 |
| F7 下游依赖 | 1 | 接管不提前释放依赖：调度、直接领取、服务领取和下游接管都不能跳过未完成的父任务。 |
| F8 指导回执 | 1 | 未投递不能 ACK；重复投递和确认不改首次时间戳；同一条指导在新旧 claim 上能独立确认，跨任务替代被拒绝。 |

[租约与干预验收](../crates/core/tests/service_lease_acceptance.rs) · [提交恢复验收](../crates/core/src/state_machine/f5_tests.rs) · [Git 审批验收](../crates/cli/src/backend/approval_tests.rs)。F5 使用真实 SQLite、文件系统和文件锁，在受控边界中断或构造竞争，验证的是数据库和任务图只发布一次，不是任意 Phase B 外部副作用只执行一次，也不是物理断电实验。

## 复验与边界

在仓库根目录、锁定依赖已缓存的环境执行：

```sh
cargo check --workspace --all-targets --locked --offline
cargo build --workspace --locked --offline
cargo test --workspace --locked --offline --no-fail-fast
```

以上三个命令本轮均通过且没有警告。13 个租约集成用例还连续重跑了五次。服务适配器调用租约相关的 Rust API 时，传入后端时钟函数 `now_epoch_ms`，不要预先调用它或接收客户端提供的时间；首次提交、恢复和最终发布需要分别在取得写锁后取时。

macOS 客户端已把审查时的版本连同提交号固定在确认操作中；本轮对变更的 Swift 文件做了语法解析，没有运行 Xcode 构建、`swift test` 或桌面端实机验收。范围限于交接单的 Phase 1；Dot、Chrome MV3、MCP Events 的宿主实测和 Phase 2/3 未执行。
