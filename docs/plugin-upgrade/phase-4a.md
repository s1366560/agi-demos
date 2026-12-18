# 阶段 4A 业务记录恢复与调度

[迁移计划](migration.md) · [工作区与进程迁移](phase-3b.md) · [模型与执行迁移](phase-3a.md) · [计划审批迁移](phase-2.md) · [双版本试点](phase-1.md) · [目标架构](architecture.md) · [改造前审计](audit.md) · [Bot 与桥接迁移](phase-4b.md) · [交付验收](phase-5.md) · [持续运行](soak.md)

这一批六个插件从 0.3.0 起可分别发布。先部署兼容的 Host 和 Web。后续替换单个签名包时，已打开的面板保留原客户端模块，新页面加载新版。已进入执行的请求保留原调用链。页面上的新操作使用当前接口和当前权限。只有需要按原定义继续执行的工作流，才按运行记录重新选择原策略。

## 升级时各自保留什么

| 插件 | 包内逻辑 | 写入和恢复边界 |
| --- | --- | --- |
| `memory-graph` | [正文整理、索引字段和蒸馏请求](../../plugins/agistack.memory-graph/backend/src/policy.rs) | 写正文时分配新修订并废弃旧向量。嵌入返回后在同一事务核对项目、记录、修订和删除状态。迟到结果不能覆盖编辑或重新创建已删行 |
| `workflows` | [输入展开、步骤和审批推进](../../plugins/agistack.workflows/backend/src/policy.rs) | 首次执行保存定义快照、输入、摘要、原制品和步骤进度。恢复时复核会话、调用人和工作目录。按运行号与审批调用号查回执，已完成的并行分支不会再执行 |
| `orchestration` | [期次领取和回执处理](../../plugins/agistack.orchestration/backend/src/policy.rs) | [调度适配器](../../apps/host/src/wiring/schedule.rs)在项目范围内按修订提交。每一期绑定租户、调度、原定时间和操作号。读取与提交复核调用方和目标租户的存储授权。Agent 接收前复核目标会话，重试先查操作号 |
| `observability` | [汇总和审计联合刷新](../../plugins/agistack.observability/backend/src/lib.rs) | 同次刷新沿用 Host 分配的 Agent 实例标识。来源不一致时清空混合数据，面板显示失败阶段。可选能力查询单独降级 |
| `subagent-team` | [生成任务变更和列表](../../plugins/agistack.subagent-team/backend/src/team_tasks.rs) | [执行端](../../crates/harness/src/subagent_tools/team_tasks.rs)校验父会话、任务标识、授权字段、修订和依赖。回滚不撤销已写入的任务事件，跨父会话的等待和取消继续被拒绝 |
| `deliverables` | [卡片生成、重试比较和分页](../../plugins/agistack.deliverables/backend/src/guest/records.rs) | [SQLite](../../crates/storage-sqlite/src/state_store_kv.rs)在写事务内按会话和调用号去重并分配递增序号。同参返回原记录和时间，异参返回冲突。游标表示不可变前缀长度，会话删除后失效 |

记忆写入和向量生成分别报告结果。正文已提交而索引失败时，面板显示索引失败，蒸馏结果单独计数，避免把正文再写一次。[SQLite](../../crates/storage-sqlite/src/vector_index.rs)和 [PostgreSQL](../../crates/storage-pg/src/memory_store.rs)均核对修订。交付物保留历史数组和旧键的读取顺序。列举卡片时只查键，按页加载正文。缺少开发工作区时仍可写卡片，变更查询返回 503，回撤依然要求工作区修订与文件版本。

## 工作流与调度的故障恢复

工作流在开始产生副作用前写入 [运行检查点](../../plugins/agistack.workflows/backend/src/service/checkpoint/signed.rs)。在原会话的面板输入运行号即可重新加载，浏览器不会持久保存输入或审批内容。响应不返回内部快照或未使用的输入。更新同名定义只影响新任务。等待审批期间可以切版、重启或回滚，批准后调用原制品并重新检查现有权限。旧数据没有快照时继续使用原有的严格定义匹配。

- [卸载](../../crates/plugins/src/lifecycle/uninstall.rs)先暂停新运行，再检查两代持久记录。首笔检查点还在准备时拒绝卸载，错误和取消均释放占用。仍有旧执行、旧面板或未完成记录时，第三版不得覆盖被引用的制品。先恢复任务或等待原调用结束，再重试发布。
- [本机 SQLite](../../crates/storage-sqlite/src/state_store/workflows.rs)按运行号独占执行。取消或进程退出后，恢复者确认原执行已释放所有权，才把未决步骤和进行中的审批回执标为 `interrupted`。已完成的记录保留。对于结果未知的外部操作，先核对下游状态，系统不会自动重发。
- [调度器](../../plugins/agistack.orchestration/backend/src/schedules/worker.rs)使用原生时区与日历实现计算下一期。领取时一起提交期次进度、目标和待发送内容。发送前中断时沿用已登记的内容。Agent 已接收但调度端未收到确认时，按原操作号查询。撤销、权限变更或目标会话失效时不得转投。
- PostgreSQL 上多实例共享调度记录，按项目和修订竞争写入。同一份调度代码的实例可以共享写入权。切换代码时，只有持有当前写入权的实例可以发起交接，旧节点或以旧代码重启的实例写入会返回 409。明确回滚后再次分配写入权。工作流运行记录与交付物插件 KV 仍使用本机持久层。迁移数据库或换机器时须连同原配置目录、制品和本地数据一起保留。调度回执覆盖 Agent 接收与完成，外部工具的副作用仍取决于各自的幂等协议。

## 安装和回退

1. 先升级平台，再安装所需依赖。这六个插件中，记忆基础读写可以独立启用，其余五个要求 Agent。工作流作为调度页的可选贡献独立加载，未安装时仍可管理调度。工作区与 PTC 缺失时仅相应步骤不可用。
2. 切换到共享 PostgreSQL 调度前，平台管理员可通过 `GET /api/v1/p/agistack.orchestration/legacy?export=local` [只读导出](../../plugins/agistack.orchestration/backend/src/schedules/legacy.rs)旧 Cloud 本机调度。旧行缺少可靠的项目归属，不自动迁入或派发。确认原调度器已停止，并按项目核对未完成期次和已有回执后再创建需要保留的调度。独立嵌入环境若未提供持久日志，只能手动管理调度。
3. 从没有前端模块的旧工作流升级时，通过安装预览确认客户端模块和 `orchestration.workflows` 插槽的授权。[安装器](../../crates/plugins/src/lifecycle/install/session_approval.rs)同时检查原发布者、制品摘要和授权修订。预览失效后重新检查。旧版首次迁入并行机制时没有可回退的并行前版。
4. 后续发布或回滚按当前发布修订提交。当前包和保留包都须满足同一接口约束。停用期间也检查兼容性。回退只改变新请求的实现，保留正文、删除记录、卡片、任务事件、工作流进度与调度回执。
5. 停用或卸载写盘失败时，[租约恢复](../../crates/plugins/src/ui/leases/revocation.rs)只处理确认未发布的变更。恢复前核对原配置、安装记录、权限和剩余租约。权限变更、提交状态不明、进程中断或租约过期时不恢复，需在当前权限下重新打开页面。

## 复验

| 测试 | 关键断言 |
| --- | --- |
| [记忆升级](../../tests/e2e/plugin_memory_upgrade.mjs) | 阻塞 V1 嵌入，V2 删除后释放。正文与向量均不复活。另测写索引失败、蒸馏和回退 |
| [工作流升级](../../tests/e2e/plugin_workflow_upgrade.mjs) | 两版同名定义使用不同输入和提示，重启后分别审批，拒绝跨会话和篡改输入，保存原步骤并约束第三版。强制终止进程后检查中断回执与模型请求数，另测工作区 YAML 的同名改动和可选 PTC |
| [调度升级](../../tests/e2e/plugin_schedule_upgrade.mjs) | 在 Agent 接收前和确认前分别中断，重启后核对会话消息。回退时允许已在途的派发完成 |
| [观测刷新](../../crates/plugins/tests/wasm_module_guest.rs) | 汇总请求已进入 V1 时切换 Agent，旧刷新两次查询都使用 V1，下一次刷新使用 V2 |
| [子任务](../../tests/e2e/plugin_subagents.mjs) | 旧子任务运行中升级，新版取消并等待，其他会话不能接管。回滚后核对任务板和事件序列 |
| [卡片并发](../../crates/plugins/tests/parallel_records.rs)与[翻页](../../tests/e2e/plugin_deliverables.mjs) | 两个独立 Wasm 实例并发重试，另以两个真实签名版本跨重启读取超过 256 KiB 的历史。[多仓库回撤](../../tests/e2e/plugin_workspace.mjs)核对工作区修订和文件版本，过期回复 409 且不改文件 |
| [双窗口](../../tests/e2e/plugin_records_upgrade_ui.mjs) | Chrome 同时打开六个包的两版界面，检查租约、旧页发起的新请求、可选贡献和索引错误提示 |
| [双实例调度](../../apps/host/src/plugins/plan_todo_dynamic_tests/schedules.rs) | 两套 HostKernel、Harness 和独立连接池共享 PostgreSQL，核对租户隔离、重启后的操作号、旧节点拒写和主动回退 |

`make ci` 包括工作区、Wasm、前端和[事务追加基准](../../tests/bench/tests/record_append.rs)。`make test-plugin-packages` 和 `make test-plugin-clients` 分别运行签名包与客户端集成测试。使用独立的临时数据库设置 `TEST_DATABASE_URL` 后，可用 `cargo test -p agistack-host --bin agistack-host pg_schedule_ -- --ignored --test-threads=1` 复验共享调度，用 `cargo test -p agistack-storage-pg --test pg_contract_parity memory_revisions -- --ignored` 复验记忆修订。签名包测试使用真实 Host 和受控模型与嵌入服务。双实例调度使用同一台机器上的两个运行环境与独立连接池，未覆盖真实外部供应商故障和跨机网络分区。

阶段 4A 结束时还有 3 个 Bot 相关包使用整包委派。[阶段 4B](phase-4b.md)已完成这三个包的迁移。13 个包仍声明宿主服务，另有计划审批的原生兼容路径，留待阶段 5 处理。
