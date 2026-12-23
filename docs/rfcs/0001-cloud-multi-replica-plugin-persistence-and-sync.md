# RFC 0001: AGI Stack Cloud / Kubernetes 多副本插件持久化与状态同步

- **状态**: Accepted（核心方案已由用户确认；Phase 1A S3 不可变制品库可先行，Phase 1B PG 迁移待与 SaaS Admin Portal 协调迁移编号，Phase 2–5 待 `#253`/`#254`/`#256` 合入顺序明确后串行实施）
- **仓库路径**: `docs/rfcs/0001-cloud-multi-replica-plugin-persistence-and-sync.md`
- **关联配套 RFC**: [`0002-cloud-multi-replica-agent-workspace-sync.md`](./0002-cloud-multi-replica-agent-workspace-sync.md)（Agent 工作区多副本持续使用与故障恢复，**已批准采用 CubeSandbox 原生持久化方案，严格独立协议并独立分阶段推进**）
- **当前主线基线**: `origin/main` @ `7a118201b8b6f554894d3fa0f458b261c9a4a46a`（含 `#257` 主线 CI 修复；原始审阅基线 `fcc923de08f1884c0905431740ba6bbaf6d508c4` 含 `#249` @ `78ee4fe`、`#251` @ `b5903e1`、`#255` @ `fcc923d`）
- **在途 PR 审计快照**:
  - `#257` (`fix/schedules-provider-notice-wait` @ `10c2a2299f` -> merged to `main` @ `7a118201b8`, MERGED)
  - `#256` (`feat/pr1-process-worker-foundation` @ `d870e534bc3ff02ca5ddcf64d904407c61aa5daa`, OPEN)
  - `#254` (`feat/opensky-pr-candidate` @ `2364b47fd8cfa81813e39b1a4c59f78af6a1bb77`, OPEN)
  - `#253` (`feat/bot-ds-upgrade` @ `565a3d623048852f80f182795618dec86e57f5a5`, OPEN)
- **适用范围**: `agistack-host --profile cloud`（PostgreSQL + S3/MinIO 多副本模式）与 `agistack-operator` 管理的 Kubernetes `AgiStackCluster`；同时保证 Desktop、Headless、ACP 及 Cloud 单机 Loopback SQLite 模式零退化。
- **明确非目标**: 不更改 WebSocket 三帧契约；不放宽签名校验、`accept_risk` 禁用或 `superadmin` 权限边界；不引入 Redis/etcd/独立插件控制面进程；不处理历史单机存量迁移（无实际生产实例）；不将 Agent 工作区文件同步混入插件同步协议（工作区由 RFC 0002 独立规范）。

---

## 修订记录（Revision History）

| 版本 | 日期 | 基线 / 来源 | 修订摘要与证据 |
| :--- | :--- | :--- | :--- |
| `v0.1`（原稿） | 2026-12-23 | `origin/main` @ `fcc923de08f1884c0905431740ba6bbaf6d508c4` | 原云端 RFC 会话产出初稿，已完整原样归档于本机 `/Users/tiejunsun/Downloads/AGI-Stack-2026-12-23-cloud-plugin-sync-RFC-original.md`（631 行，80,396 bytes，SHA-256 `1f52678700d22d59e6313c376435e80ae61edf47161fb4423d7100e453b1927f`，原档未作修改）。 |
| `v1.0`（定稿落盘） | 2026-12-23 | `origin/main` @ `7a118201b8b6f554894d3fa0f458b261c9a4a46a`（`#257` 已合入） | 本机独立 worktree (`plugin_persistence_rfc_sync`) 接力落盘，完整吸收用户 6 项正式决策，保留原全部图表与 Phase 1–5，并补强以下 6 项硬要求：(1) 澄清 SaaS 门户「唯一数据来源」为唯一管理读数与受审操作入口而非复制权威库，明确门户 / Host+PG / Operator 三方边界与同一受控写入链路；(2) 将新 Pod `/ready` 严格锁定为完全就绪才接任务（Fail-Closed，不降级放行）；(3) 简化存量策略（无实际生产实例，不背负存量导入负担）；(4) 补齐新副本/在役副本错过 `NOTIFY` 后追平的硬验收证据（实测运行版本、摘要与正常路由调用，不得仅看 `/ready`）；(5) 备份恢复与回滚改为强引用闭环校验（DB `ON DELETE RESTRICT` 外键 + 备份期引用钉住与清单校验），不单纯依赖 24h 时间窗口假定；(6) 依据协调事实（未推送分支 `feature/saas-admin-portal` 本地提交 `7770bb7` 已占用 `0014_saas_admin_governance.sql` 与 `0015_external_resources.sql`），拆分 Phase 1A（S3 制品库，无迁移冲突）与 Phase 1B（PG 迁移暂定候选 `0016` 仅为预留建议，待 SaaS 源码可访问且最终序列与 schema 明确后再实施）；追加独立配套 RFC 0002 覆盖 Agent 工作区多副本同步。 |
| `v1.1`（评审加固） | 2026-12-23 | PR `#258` Codex Review (`6473081035`, comments `5027581593` & `5027581598`) | 修复两项 P2 数据持久化一致性不变量：(1) **对象键作用域与引用计数作用域 1:1 对齐**——将 S3 对象键显式限定至项目与代次命名空间 `[<key_prefix>/]plugins/v1/projects/<project_id>/artifacts/<archive_sha256>.g<storage_generation>.agipkg`（与 `plugin_artifacts(project_id, archive_sha256)` 主键一一对应，彻底消除多项目共享桶/前缀时项目 A 的 GC 误删项目 B 仍引用对象的风险）；(2) **GC 与并发写入重用的墓碑/代次围栏**——引入四态生命周期 `gc_state IN ('staging','active','deleting','deleted')`、单调 `storage_generation`、数据库级活跃态复合外键（`ON DELETE RESTRICT ON UPDATE RESTRICT`）与 `plugin_s3_gc_queue` 异步删除出箱，严格禁止发布者复用 `deleting`/`deleted` 对象的 S3 `412`，重发必须分配 `storage_generation + 1` 并物理上传新键 `.g<gen+1>`，彻底关闭删行后并发复用及延迟 `DeleteObject` 导致的数据丢失窗口。 |
| `v1.2`（交叉引用同步） | 2026-12-23 | `origin/main` @ `53cf498eae`（`#258`/`#259`/`#256` 已合入） | 同步交叉引用：RFC 0001 插件方案与 Phase 1B–5 计划保持不变（Phase 1A 已通过 `#259` 合入 `afe40ffb5f`）；同步反映配套 RFC 0002 已获批准切换为 CubeSandbox 原生持久化工作区路线（不再在 AGI Stack 自建 S3 文件分块同步引擎），两者继续严格隔离演进。 |

### 用户已确认的六项决策记录

| 编号 | 用户原话决策 | 本 RFC 落地约束与章节映射 |
| :--- | :--- | :--- |
| **U1** | 方案 C 并将方案 A 吸收为可配置治理策略模式（`DeclarativeOnly`） | 正式采用方案 C（PG 权威期望态/任务/观测 + S3/MinIO 不可变签名制品 + 本地可丢弃缓存 + `LISTEN/NOTIFY` 提示与周期对账），正式否决整目录 `data-dir` RWX（方案 B），并在 Phase 5 于 `AgiStackCluster.spec.plugins` 增加 `managementMode: Dynamic \| DeclarativeOnly`（第 3.3、10、12 节）。 |
| **U2** | SaaS 门户作为唯一数据来源 | 明确语义：**SaaS 门户作为面向平台/运营的唯一管理读数聚合入口与受审操作入口**，**绝不复制一套独立权威插件状态库**，也不向 K8s `AgiStackCluster.status` 写逐插件副本。目标集群 PostgreSQL 仍是期望态/任务/观测的唯一权威数据存储，所有写入统一走目标集群 Host 控制面的受控鉴权与验签链路，Operator 严守基础设施责任，不新增越权或万能凭据（第 3.3、4.1、9.1、12 节）。 |
| **U3** | 新 Pod 完全就绪再接任务 | 严格 Fail-Closed：新启动 Pod 必须完成 `applied_revision >= boot_desired_revision`、全部已启用插件零信任本地重验签与激活及 `ClientAssetIndex` 构建并上报 `synced` 后，`/ready` 才返回 `200 OK`；禁止在未追平时降级放行接流（第 4.3、6.3、12 节）。 |
| **U4** | 存量可以不处理，没有实际生产实例 | 不建设复杂的存量单机自动/兼容迁移机制与旧路径哈希回退负担；Cloud K8s 仅覆盖全新初始化与重启/重建追平，Desktop / Headless / ACP / Cloud Loopback SQLite 保持零退化（第 8.1、12 节）。 |
| **U5** | 按照推荐来实施 | 严格按 Phase 1–5 最小可独立 PR 串行推进：Phase 1A（S3 不可变制品库，无共享迁移冲突）可先行，Phase 1B（PG 迁移）先与 SaaS Admin Portal 核对迁移编号与共享文件归属后再落盘；Phase 2–5 等待 `#253`/`#254`/`#256` 顺序清晰后依阶段执行（第 9.3、10、12 节）。 |
| **U6** | 增加 Agent 工作区同步方案，而不仅仅是插件 | 新增独立配套 RFC [`0002-cloud-multi-replica-agent-workspace-sync.md`](./0002-cloud-multi-replica-agent-workspace-sync.md)（已于 `v1.0` 批准采用 CubeSandbox 原生持久化工作区路线，替代初版自研同步引擎草案），明确与插件期望态的职责区隔与共享底座，不将两者混为一个同步协议（第 1、9、12 节及 RFC 0002）。 |

---

## 1. 背景与现状代码审计证据

### 1.1 问题来源与配置边界澄清（不泛化为全配置缺陷）

在 `#255`（`fcc923d`）完成 Cloud/Kind Web UI `sandbox_iframe` 资产认证、远程市场预检优先级及 `bootstrapAdmin.role: superadmin` 验收过程中发现：在多副本 Cloud/K8s 部署下，Web UI 动态安装或升级插件时，包文件与安装状态仅落在处理 HTTP 请求的那一个 Host Pod 的本地 `emptyDir` 中，其他副本不可见，且 Pod 重启或扩缩容后无法保证状态留存与一致。

经对 `origin/main`（`fcc923d` / `7a118201`）逐文件查证，**该问题并非所有运行配置共有的缺陷**，而是严格取决于部署拓扑与存储挂载模式：

| 部署形态 | `--data-dir` 存储现状 | 现状行为与实际影响 | 代码证据 |
| :--- | :--- | :--- | :--- |
| Desktop / Headless / ACP | 单机持久本地目录（排他锁 `.agistack-data.lock`） | 正常持久、无多副本问题 | `apps/host/src/profile_lock.rs:10-46`, `apps/host/src/main.rs:204-223` |
| Cloud Loopback SQLite 开发模式 (`make dev`) | 单机显式 `--data-dir` 本地目录 | 单进程持久化正常，无多副本漂移 | `apps/host/src/storage_plan.rs:472-505` |
| Cloud PG + S3 单节点（挂持久卷） | 持久化目录 + 共享 PG/S3 | 重启可保留本地插件文件，但 `AgiStackBackup` 不备份插件目录，且非密配置（本地）与密钥（PG）分离 | `apps/host/src/storage_wiring.rs:142-196`, `apps/operator/src/backup_exec/mod.rs:351-442` |
| **Cloud PG + S3 多副本 K8s (`AgiStackCluster`)** | **`--data-dir` 与 `--workspace` 恒为 Pod 级 `emptyDir: {}`**（仅 `seed-plugins` 支持只读 `seedImage` 或 `seedVolumeClaimName` PVC） | **存在四大结构性缺口**：(1) 动态安装/升级/卸载/启停/非密配置/可信发布者/市场索引仅落单 Pod `emptyDir`，重启即丢；(2) 未固定 seed 时不同时刻启动的 Pod 从在线市场拉取无版本 `default_plugins` 会静默版本漂移；(3) 密钥在共享 PG 而非密配置与撤销标记在本地 `emptyDir`，形成天然脑裂；(4) `PluginTaskQueue` 与 `HostEventBus` 纯进程内，跨 Pod 轮询任务与加载前端资产直接失败 | `apps/operator/src/builders/deployment.rs:540-575`, `crates/plugins/src/manager.rs:115-173`, `crates/storage-pg/migrations/0013_cloud_multi_replica_state.sql:21-25` |
| K8s 空气隔离静态 Seed 模式（`seedImage`/`seedVolumeClaimName` + `disableExternalPlugins: true`） | `emptyDir` + 只读 Seed 目录 | 冷启动可确定性一致，但完全不可在运行期动态管理插件或热更新非密配置 | `apps/operator/src/crd/cluster.rs:388-422`, `docs/kubernetes-operator.md:151-161` |

### 1.2 现状子系统盘点

#### (1) `PluginManager` 与本地磁盘状态（`crates/plugins/`）
`PluginManager`（`crates/plugins/src/manager.rs:67-176`）将全部生命周期状态存放在 `<data_dir>/profiles/<profile_name>/`（Cloud 下为 `/var/lib/agistack/data/profiles/cloud/`）：

- **包字节与提取目录**：`installed/<plugin_id>/`（串行包，`manager.rs:116`）、`artifacts/<dir_sha256>/`（`runtime.parallel: true` 不可变内容寻址目录，最多保留当前与 `previous` 两槽，`lifecycle/artifacts.rs:195-218`）、`staging/`、`uninstall-<uuid>/`。
- **期望/补丁/账本/治理文件**：`profile.patch.yaml`（Schema v2，含 `version`/`revision`/`bundles`/`rows`/`cascade_disabled_dependents`，`config/patch.rs:54-64`）、`installed-versions.json`（包版本、`previous_version`、`sha256`、`package_trust` 与 `parallel` 双槽指针，`log_store.rs:168-217`）、`compatibility.json`（精确版本 SemVer 豁免，`compat.rs:188-221`）、`trusted_publishers.json`（每 Profile 附加 Ed25519 公钥，`agipkg/publishers.rs:18, 118-193`）、`market-indexes.json`（市场源配置，`market.rs:187`）、`market-cache/<sha256>.json`（1 小时 TTL 索引缓存）、`.bootstrap-state.json`（首次启动默认插件完成标记，`lifecycle/first_boot.rs:22-59`）、`plugin-hub.log`（最多 2,000 条 JSONL 操作日志，`log_store.rs:12-165`）。
- **本地事务锁与崩溃恢复标记**：`profile.patch.lock`（`fs2` 文件锁，`config/transaction.rs:23-45`）、`profile.patch.rollback`（`config/transaction.rs:50-135`）、`profile.patch.cleanup`（0 字节标记，配对 Vault 中 `_profile_<sha256(canonical_profile_dir)>/__host_cfg_remove`，`config/row_removal.rs:40-47, 113-201`）、`profile.patch.policy-change`（协调本地账本与 PG `plugin_journal_state` 的 2PC 意图文件，`config/policy_change.rs:31-154`）、`upgrade-witnesses/<uuid>`（串行升级断点见证，`lifecycle/restart.rs:96-225`）。
- **可再生编译缓存**：`cache/quickjs/`（QuickJS 字节码缓存，`lifecycle/disk_rows.rs:57-67`）。
- **纯进程内运行态**：`PluginTaskQueue`（单 worker FIFO 内存队列，保留最近 100 条历史，`task_queue.rs:16-569`）、`pending_restarts`、`ArtifactCache`（含 `trust_store_generation`）。

#### (2) 签名包、信任模型与市场（`crates/plugins/src/agipkg/`, `market*`）
- **`.agipkg` 规范归档**：确定性 USTAR/PAX tar + 单 gzip 成员（`mtime=0, os=255`），解码时严格重编码校验，上限 `64 MiB`（旧格式 `.tgz/.zip` 上限 `16 MiB`），白名单目录校验，拒绝符号链接、`.env*`、私钥等（`agipkg/codec.rs:16-309`）。
- **密码学封装**：`agistack-plugin.json`（RFC 8785 JCS 规范 JSON，含 `sdk_api_version` 与 `artifact_hashes`）+ `CHECKSUMS.sha256` + `SIGNATURE.ed25519`（`ring::signature::ED25519` 对 `manifest + "\n" + checksums` 签名，`agipkg/signature.rs:18-214`）。
- **信任锚与 Cloud Fail-Closed 策略**：内置官方公钥 `DEFAULT_OFFICIAL_PUBLISHER_KEY`（key ID `59bd41e38fbcfd96a988853575e5a3e8`，对应 `market/trusted-publishers.json`），叠加 `trusted_publishers.json`。`apps/host/src/main.rs:515` 强制开启 `strict_packages = true`；`cloud` profile **严禁** `accept_risk: true`（`agipkg/policy.rs:183-197`）；禁止降级为旧格式或不受信任发布者（`agipkg/policy.rs:202-222`）；每次启动 `read_installed` 与挂载 `revalidate_mount` 均重算目录 SHA-256 与信任绑定。
- **市场与预览**：默认 `agistack-github`（`https://s1366560.github.io/agi-stack/index.json` + `.sig` 旁路验签）与 `agistack-official`（内置目录）；`#255` 已对齐 `inspect_spec`（`manager_ops.rs:115-132`）优先解析远端市场再回退内置目录；`--local-market-dir` 在 Cloud PG+S3 模式下被显式拒绝（`storage_plan.rs:480-482`）。

#### (3) Host Runtime、PostgreSQL、S3/MinIO 与既有跨副本机制
- **PostgreSQL 现状（`crates/storage-pg/migrations/0001..0013`，共 32 张表）**：
  - 已实现跨副本共享的组件：身份与成员（`tenants`/`users`/`memberships`/`api_keys`）、会话与租约围栏（`session_headers.lease_owner/lease_epoch/lease_expires_at_ms` + `lease_pool` 独立连接池，`crates/storage-pg/src/lib.rs:57-83`）、插件运行时 KV（`plugin_scoped_kv`）、**加密凭据金库（`plugin_encrypted_secrets`，AES-256-GCM + `record_key` AAD，`0013:21-25`）**、插件作用域日志与工作流策略准入围栏（`plugin_journal_state`/`plugin_journal_entries` + `0009`/`0010` 触发器）、会话文档制品绑定（`session_documents`/`session_document_bindings`，`0007`/`0008`）、单次 WS 票据（`ws_tickets`/`consumed_ws_tickets`）、浏览器资产票据（`client_asset_tickets`，`#255` 已扩展至 `sandbox_iframe`）、UI 面板租约（`client_ui_leases`）、通知偏好（`host_notification_preferences`）、附件元数据（`attachments`）、Spill 预留账本（`spill_reservations`）。
  - **PG 缺失部分**：无任何插件制品元数据表、期望安装/补丁/信任/市场状态表、跨副本插件任务表或副本运行态观测表。
  - **迁移机制**：`PgStore::migrate` 使用 `sqlx 0.8` advisory lock 串行执行；Operator 在升级前与恢复后运行 `agistack-host migrate` Job（`apps/host/src/cloud_bootstrap.rs:50-94`），并给服务 Pod 注入 `AGISTACK_SKIP_AUTO_MIGRATE=1`。注意：`PgStore::verify_migrations_present()`（`crates/storage-pg/src/lib.rs:206-212`）目前仅检查 `SELECT 1 FROM _sqlx_migrations LIMIT 1`，未核对所需最低迁移版本。
- **S3 / MinIO 现状（`crates/storage-s3/`）**：
  - 已存在 `S3ObjectStore`（支持 `get_bounded` 64 MiB 内存有界读取及 `file_transfer.rs` 16 MiB 分片流式文件上传下载 `put_file_bounded`/`get_to_file_bounded`）、`S3AttachmentBlobStore`（`[<key_prefix>/]attachments/<sha256>`）和 `S3SpillStore` + `PreparedSpillObjects`（**已实现 `.if_none_match("*")` 不可变写保护与 SHA-256 读回校验**，`prepared_spill_objects.rs:102-141`, `spill_store.rs:254-330`）。
  - 现状未将 `S3ObjectStore` 注入 `StorageBundle` 或 `PluginManager`（`apps/host/src/storage_wiring.rs:283-358`）；`S3Config::build_sdk_client` 未显式配置 `.retry_config(...)` 与单次尝试超时（`crates/storage-s3/src/config.rs:107-128`）。
- **既有跨副本事件同步机制**：
  - **全仓唯一** PG `LISTEN`/`NOTIFY` 通道为 `agistack_device_tunnel`（`PgDeviceTunnelBroker`，`crates/storage-pg/src/tunnel_broker.rs:12-113`，7,500 字节上限，通过 `POD_NAME` 过滤自发消息），仅服务于 `agistack.cloud-edge` 设备反向隧道。
  - `HostKernel` 的 `HostEventBus`、`HostRouteRegistry`、`PermissionGrantTable`、`GET /api/v1/ws`、`/api/v1/events/stream`、`/api/v1/ui/stream`、`/api/v1/p/{id}/events/stream` **均严格进程内**（`crates/runtime/src/event_bus.rs`, `crates/api/src/routes_events_sse.rs:354-399`）。
  - 已有**确定性插件代次**：Cloud PG 模式下启用 `deterministic_plugin_generations = true`（`apps/host/src/main.rs:687-691`），生成 `det-{version}-{sha256(id\0ver\0digest)[..16]}`（`crates/api/src/plugin_events.rs:339-361`），一旦两副本运行版本一致即可天然消除跨 Pod `409 Conflict`。
  - **额外发现的旁路状态缺口**：`HostNetworkPolicyManager`（`crates/api/src/network_policy.rs:81-117`）将市场/模型网络安全策略写入 PG `plugin_scoped_kv`，但仅在启动时加载，Pod A 更新后不会通知 Pod B 刷新内存中的 `agistack_net_guard` 策略。

#### (4) Kubernetes Operator、Helm 与备份恢复（`apps/operator/`, `charts/agistack-operator/`）
- 3 个命名空间级 CRD（`agistack.io/v1alpha1`）：`AgiStackCluster`（`agic`）、`AgiStackBackup`（`agib`）、`AgiStackRestore`（`agir`），仅启用 `subresources.status`。
- `AgiStackCluster` Deployment 构造（`apps/operator/src/builders/deployment.rs:52-579`）：`RollingUpdate`（`maxUnavailable: 0, maxSurge: 1`），注入 `POD_NAME`、`AGISTACK_REQUIRE_SHARED_VAULT=1`、`AGISTACK_SKIP_AUTO_MIGRATE=1`、Decoupled pre-drain（`preStop: sleep` + `SIGTERM`），探针为 `/health`（liveness）和 `/ready`（readiness + 180s `startupProbe` 等待默认插件引导完成）。
- `spec.plugins` 仅有 4 字段：`seedImage`、`seedVolumeClaimName`（两者互斥，为全仓唯一 PVC 支持，且 `readOnly: true`）、`skipDefaultPlugins`、`disableExternalPlugins`（`apps/operator/src/crd/cluster.rs:388-422`）。Operator 最小权限 RBAC（`charts/agistack-operator/templates/rbac.yaml`）不含 PVC/ConfigMap 权限。
- **备份与恢复（`apps/operator/src/backup_exec/`, `controllers/{backup,restore,restore_phases}.rs`）**：
  - `backup-exec` 通过 `pg_dump --format=custom` 备份整个 PG 数据库，并用纯 Rust `S3ObjectStore`（`S3TransferAdapter`）递归复制 `spec.storage.s3.keyPrefix` 下的全部对象（单对象上限 `512 MiB`，总 dump 上限 `8 GiB`），写入 `manifest.json`（含全量 SHA-256 与 `vaultKeyFingerprint`）。
  - `restore-exec` 先执行只读 `--validate-only`（不中断健康集群），再通过 `maintenanceOwner` 静默集群至 `replicas: 0`、删除 HPA，执行 PG 恢复（含 `#251` PG 17->16 preamble 兼容过滤器 `pg_compat.rs`）与 S3 恢复（默认 upsert/merge；`purgeS3PrefixBeforeRestore: true` 严格校验前缀非空且与备份目录不相交），最后运行 `agistack-host migrate` 并恢复副本；失败时保持 `Maintenance` 锁死防脑裂，须由新恢复或 `forceResumeToken` 解锁。
  - **关键利好**：只要插件包字节按不可变 key 存入既有 `spec.storage.s3.keyPrefix` 之下、插件权威元数据与状态存入既有 PostgreSQL，`AgiStackBackup` 与 `AgiStackRestore` 即可在既有框架内完成 PG + S3 一致备份与静默灾难恢复（配合第 5.4 与 8.2 节的强引用闭环校验，而非仅靠时间窗口假定）。
- **Kind 测试覆盖现状（`scripts/test-k8s-kind.sh:211-321`）**：当前 `cluster-dev.yaml:59` 设置 `skipDefaultPlugins: true`，Kind E2E 仅验证了跨 Pod 认证（JWT / API Key）、受控升级和备份恢复，**尚未覆盖多副本插件安装、读取、升级与资产加载**。

#### (5) 现有跨 Pod 动态安装精确故障链路（实证）
当 `POST /api/v1/plugins/install` 命中 Pod A，后续浏览器请求经 Service/Ingress 轮询命中 Pod B 时：
1. **任务轮询立即报错**：Web 600ms/1500ms 轮询 `GET /api/v1/plugins/tasks`（`apps/web/src/host/notifications/pluginTasks.tsx:153-164, 215-267`）命中 Pod B -> Pod B 内存 `PluginTaskQueue` 无该 `task_id` -> `PluginTaskWatch` 判定任务丢失（`lost-task`）并提前停止轮询。
2. **列表与修订号漂移**：`GET /api/v1/plugins` 命中 Pod B 返回旧列表与旧 `X-Agistack-Patch-Revision`，随后启停/配置请求命中 Pod A 返回 `409 PATCH_REVISION_CONFLICT`。
3. **事件流断层与装配闪烁**：连接在 Pod B 的 `/api/v1/events/stream` 与 `/api/v1/ui/stream` 永不收到 Pod A 的 `host.plugin.activated`/`host.ui.changed`；60s 兜底刷新 `GET /api/v1/ui/assembly` 在 Pod A/B 间来回闪现与消失。
4. **前端模块、`sandbox_iframe` 资产与动态路由失败**：即便 Pod A 将票据/租约写入 PG `client_asset_tickets` / `client_ui_leases`，浏览器随后的 `GET /api/v1/plugins/{id}/modules/{rev}/*`、`combo.mjs`、`POST /{id}/asset-ticket` 或 `<iframe src="/api/v1/plugins/{id}/assets/...">` 命中 Pod B 时因 Pod B 本地 `emptyDir` 无解压包而直接返回 **`404 Not Found`**；调用 `/api/v1/p/{id}/*` 则返回 **`503 plugin_disabled`**（新安装）或 **`409 Conflict`**（升级后 `x-agistack-plugin-generation` 不匹配，`crates/api/src/dynamic_router.rs:431-524`）。

---

## 2. 状态与管理权限所有权矩阵

必须严格拆分 7 类资产的所有权与存储归属，杜绝把集群权威状态、Pod 本地缓存、运行时会话数据与租户权限混为一谈：

| 资产类别 | 具体内容 | 目标权威归属（Cloud PG+S3） | 作用域与生命周期 | 写权限边界 |
| :--- | :--- | :--- | :--- | :--- |
| **1. 不可变包字节** | 签名 `.agipkg` 原始归档（`<= 64 MiB`） | **S3/MinIO**（`<keyPrefix>/plugins/v1/projects/<project_id>/artifacts/<archive_sha256>.g<storage_generation>.agipkg`，`If-None-Match: "*"` 按项目与代次写一次不可变） | 集群持久（严格按 `project_id` 隔离，与 PG 引用计数作用域 1:1 对齐）；受活跃态复合外键 + 墓碑/代次围栏 + 备份钉住保护 | 仅集群控制面经 PG 预占代次与签名验真后写入；每副本只读拉取并独立重验签 |
| **2. Pod 本地提取与编译缓存** | 解压目录 `artifacts/<dir_sha256>/`、QuickJS `.qjsc` 缓存、PR `#256` Wasmtime `code_cache`、临时 `staging/` | **Pod 本地 `emptyDir`**（完全可丢弃、可重建） | 严格单 Pod 生命周期；重启清空并从 S3/Seed 自动重拉重验签 | 仅本 Pod 进程独占（不跨 Pod 共享，不进备份） |
| **3. 平台期望配置与治理态** | `desired_revision`、目标包版本与 `artifact_sha256`、双槽保留指针（`current`/`previous`）、启停、Bundle、多实例行、授权 `granted_permissions`、非密配置、可信发布者、市场索引、兼容豁免、首次引导态 | **PostgreSQL 权威表**（`plugin_cluster_head` 及规范化子表） | 集群持久（按 `(project_id, profile_name)` 隔离）；随 PG 备份与恢复 | **仅平台 `superadmin`** + `host:plugins:manage`（改授权/同意项额外要求 `host:permissions:manage`） |
| **4. 插件配置密钥** | 声明 `secret_fields`/`password` 的 `__host_cfg__*` 密钥及删除补偿槽 | **PostgreSQL `plugin_encrypted_secrets`**（复用既有 AES-256-GCM + `AGISTACK_VAULT_MASTER_KEY` AAD） | 集群持久；撤销/删除时不复活旧密钥；使用稳定逻辑作用域 `sha256(project_id || '\0' || profile_name)` | **仅平台 `superadmin`** + `host:plugins:manage`（插件自身禁止访问 `__host_cfg__*`） |
| **5. 集群插件任务与操作审计** | 安装/升级/回滚/卸载/批量/引导任务队列、进度日志、操作审计历史 | **PostgreSQL**（`plugin_tasks` + `plugin_hub_logs`） | 跨副本可见；执行锁带心跳租约防单 Pod 宕机僵死；历史有界留存 | 创建/取消仅平台 `superadmin`；读取需 `superadmin` + `host:plugins:inspect` |
| **6. 每副本实际运行态（观测态）** | `replica_id`（`POD_NAME`）、`applied_revision`、`sync_phase`、各插件实际运行 `version`/`dir_sha256`/`generation`、PR `#256` `PluginExecutionDto`、最近同步错误、心跳时间戳 | **PostgreSQL `plugin_replica_state`**（由各副本自报，带 TTL 心跳） | 临时观测态（Pod 退出或心跳超时自动摘除/过期）；**非期望状态来源** | 各 Host 副本仅可 UPSERT 自身 `replica_id` 行；平台超管与 SaaS 门户只读聚合 |
| **7. 运行时会话与租户业务态** | 会话事件/租约、`plugin_scoped_kv`、插件业务密钥、`plugin_journal_*`（含 `:policy:` 围栏）、`session_documents`/`bindings`、`client_ui_leases`、`client_asset_tickets`、`ws_tickets`、`host_notification_preferences` | **PostgreSQL（既有表，不改变所有权）** | 按 `(tenant_id, project_id, user_id, session_id)` 严格隔离 | 普通用户/租户成员按插件声明权限与实时成员校验访问；**租户 `owner`/`admin` 不得越权修改平台级插件安装** |

> **租户级 vs 平台级权限硬边界**：沿用 `crates/runtime/src/security.rs:75-77, 165-206` 与 `crates/api/src/routes_plugins.rs:142-163`。在共享集群中，插件包安装、升级、卸载、信任发布者与全局配置属于**平台级操作（`superadmin` 独占）**，租户 `owner`/`admin` 与普通 `member`/`viewer` 均不得通过任何路由触达写入口；普通用户仅享有 `/api/v1/ui/assembly`（脱敏）、`/api/v1/ui/boot-graph`、个人 `/api/v1/ui/leases`、`/api/v1/plugins/{id}/asset-ticket` 与获授权的 `/api/v1/p/{plugin_id}/*`。未来若在共享集群演进「平台装包 + 租户级按需启用/租户覆盖配置」，可在 `plugin_desired_rows` 上通过 `tenant_scope` 列平滑扩展，本 RFC 不扩大当前租户权限。

---

## 3. 三种架构方案对比与决策矩阵

### 3.1 候选方案概述

- **方案 A：仅声明式 Seed / 滚动发布（GitOps + `seedImage` / `AgiStackCluster.spec.plugins` + RollingUpdate）**
  - 禁用 Cloud 运行期 Web UI/API 插件写操作；所有插件包、版本清单与配置由外部构建进不可变 `seedImage`（或 RO PVC）并更新 `AgiStackCluster` CR，由 Kubernetes Deployment 滚动替换全量 Pod。
- **方案 B：共享 RWX 文件卷（NFS / AWS EFS / CephFS / Azure Files 挂载至 `--data-dir` 或 `profiles/cloud/`）**
  - 多个 Host Pod 挂载同一个 `ReadWriteMany` PVC 读写插件包、`profile.patch.yaml` 与 `installed-versions.json`。
- **方案 C（已确认采用）：不可变 S3/MinIO 对象存储 + PostgreSQL 权威状态与任务队列 + 既有 PG `LISTEN`/`NOTIFY` 与定期对账 + Pod 本地可丢弃缓存**
  - 复用 `AgiStackCluster` 已强制要求的 PostgreSQL 与 S3/MinIO：S3 存不可变 `.agipkg` 字节，PG 存期望状态/任务/副本观测态，PG `LISTEN`/`NOTIFY` 仅作低延迟提示（配合断线重连全量拉取与定期对账兜底），每 Pod `emptyDir` 仅作为本地验签解压与 Wasmtime/QuickJS 编译缓存。同时将方案 A 吸收为 `managementMode: DeclarativeOnly` 可配置治理策略模式，覆盖强合规空气隔离场景。

### 3.2 多维决策矩阵

| 评估维度 | 方案 A：仅声明式 Seed / 滚动发布 | 方案 B：共享 RWX 文件卷（**正式否决**） | 方案 C（**已采用**）：不可变 S3 + PG 权威状态 + 事件/对账 |
| :--- | :--- | :--- | :--- |
| **可用性** | **低（写操作中断）**：任何插件安装/配置修改都要重建镜像并滚动重启全量 Pod，中断长连 WS 与运行中会话；但读路径极简高可用 | **中-低**：共享存储单点或网络抖动阻塞所有 Pod 文件 I/O；跨 AZ RWX 存在挂起风险，且无法避免某 Pod 内存状态未刷新 | **高**：写操作通过双槽并行热切零重启；S3 短暂不可用时在役 Pod 凭本地缓存继续提供读/运行服务；新 Pod 完全就绪追平后才通过 `/ready` |
| **一致性** | **强最终一致（仅跨发布周期）**：同一 ReplicaSet 内完全一致，滚动窗口内新旧两代并存；但不支持动态变更 | **弱且极易脑裂**：(1) 现有 `profile_lock.rs` 排他 `flock`（`.agistack-data.lock`）直接阻断第二副本启动；(2) 本地 `agistack.db` SQLite 在 NFS/RWX 上易损坏；(3) 即使仅共享子目录，Pod B 内存 `HostKernel`/`RouteRegistry`/`PluginTaskQueue` 仍不会自动更新；(4) NFS 元数据缓存导致跨节点读旧目录 | **强控制面一致 + 可观测最终一致数据面**：PG 单事务 CAS（`desired_revision`）保证权威状态绝对线性一致；S3 不可变对象消除覆盖撕裂；`plugin_replica_state` 精确量化每一副本的收敛进度，不存在“隐形不一致” |
| **失败恢复与备份** | 依赖外部镜像仓与 Git 回滚；无法用 `AgiStackBackup` 一键恢复动态安装记录 | **极差**：`AgiStackBackup` 无法对 POSIX RWX 文件系统与 PG 事务做时间点一致快照；半写入的解压目录、锁文件残留或崩溃中断极难自愈 | **极佳**：PG 事务 + S3 不可变对象天然被现有 `AgiStackBackup`/`AgiStackRestore` 一并纳入强引用闭环校验与静默恢复；Pod 崩溃重启直接从 PG+S3 重建本地缓存，无残留文件锁污染 |
| **磁盘 / 网络成本** | 每次小变更都要推拉整包 `seedImage`（镜像膨胀）；每 Pod 本地拷贝一份 | 需采购并运维独立 RWX 存储类（EFS/Filestore/CephFS）；高频 `compute_dir_sha256` 与静态资产读取走网络文件系统，IOPS 与延迟成本高 | **最优**：S3 仅按 `archive_sha256` 去重存 1 份不可变压缩包；每 Pod `emptyDir` 仅缓存当前+回滚最多 2 槽且只在新版本发布/冷启动时拉取一次（命中本地只读 seed 时零 S3 流量） |
| **可运维性** | 简单，但把所有 Day-2 插件与配置运营强绑定 CI/CD 与 K8s 发版流程，无法适配 Web UI 与 SaaS 门户实时运维 | **差**：强依赖集群具备高性能 POSIX RWX StorageClass（Kind/裸金属/不同公有云差异极大），跨节点 `flock` 排障极难 | **高**：零新增基础设施依赖（复用已有 PG + S3/MinIO）；完全兼容 Kind、裸金属与任意云厂商 K8s；无需 sticky session |
| **现有代码兼容性** | 兼容现有 `seedImage`/`seedVolumeClaimName`，但与 Web Plugin Hub 动态安装 UX 及 `docs/plugin-upgrade/architecture.md:137` 冲突 | **冲突严重**：破坏 `profile_lock.rs` 排他锁、`agistack.db`、PR `#256` `code_cache`（严禁跨 Pod 共享）、Operator 无 PVC RBAC 约束，且仍需写跨 Pod 内存通知机制 | **高度契合**：直接延续 `#249`（`0012`/`0013` PG 多副本态）、`PreparedSpillObjects`（S3 `If-None-Match`）、`PgDeviceTunnelBroker`（PG `LISTEN`/`NOTIFY` + `POD_NAME`）、`det-{ver}-{digest}` 确定性代次，并精准兑现 `docs/plugin-upgrade/architecture.md:137` 的既定架构承诺 |

### 3.3 已确认结论与「单一权威控制面」原则

**正式采用方案 C，并将方案 A 吸收为可配置的治理策略模式（`managementMode: DeclarativeOnly`），同时明确 SaaS 门户、Host/PG 与 Operator 的单一权威边界**：

1. **单一权威数据来源与同一受控写入链路（严防双控制面）**：
   - **PostgreSQL** 是集群运行期插件期望状态、任务协调、信任源、加密密钥与副本观测态的**唯一权威数据存储**；
   - **S3/MinIO** 是不可变签名制品字节的**唯一持久对象池**（而非状态机）；
   - **Pod 本地 `emptyDir`** 严格降级为**可丢弃本地缓存与执行沙箱**（解压目录、QuickJS 缓存、PR `#256` Wasmtime `code_cache`）；保留只读 Seed（`seedImage`/`seedVolumeClaimName`）作为零外网/冷启动加速源；
   - **SaaS 独立管理门户** 是面向平台运营与多集群管理的**唯一管理读数与操作入口**（满足决策 U2）：门户读数直接来自目标集群 PG 只读视图或目标集群 Host 聚合读接口，门户发起的任何变更必须转发到目标集群 Host 的**同一受控写入链路**（经 `superadmin` 鉴权、能力校验、Ed25519 验签、S3 写入与 PG 事务提交）。**严禁**在 SaaS 门户侧复制一套独立权威插件状态数据库，**严禁**新增绕过 `superadmin` / 权限 / 审批校验的内部万能凭据；
   - **Kubernetes Operator (`apps/operator`)** 保持基础设施控制面克制：**绝不在 `AgiStackCluster.spec` 或 `status` 中复制运行期逐插件列表/补丁**（避免 K8s etcd 与 PostgreSQL 双写脑裂），仅管理基础设施资源、迁移 Job、备份恢复、静态只读 Seed 与集群级治理开关（如 `managementMode`）。
2. **渐进解耦与零退化保障**：
   - 通过在 `crates/plugins` 中抽象 `PluginClusterStateStore` 与 `PluginArtifactBlobStore` trait 实现双后端解耦：
     - **本地模式（Desktop / Headless / ACP / Cloud Loopback SQLite）**：继续使用原有 `LocalFsPluginStore`，代码路径零额外网络依赖、零行为退化；
     - **Cloud PG + S3 模式**：启用 `PgS3PluginClusterBackend` + `ReplicaSyncWorker`。

---

## 4. 目标架构与核心时序

### 4.1 整体架构图

```mermaid
flowchart TB
    subgraph Clients["客户端与门户层"]
        Web["Web SPA (Superadmin / 普通用户)"]
        Portal["SaaS 独立管理门户 (唯一运营读数与受审操作入口)"]
    end

    subgraph K8s["Kubernetes 集群"]
        SVC["ClusterIP Service / Ingress (无 Sticky Session)"]
        OP["agistack-operator (基础设施 / 迁移 / 备份恢复 / managementMode)"]

        subgraph PodA["Host Pod A (POD_NAME=host-a)"]
            ApiA["Axum API + RBAC (同一受控写入链路)"]
            PmA["PluginManager + Reconciler"]
            KernelA["HostKernel + Local EventBus"]
            CacheA["emptyDir 本地缓存 (解压树 / QuickJS / Wasm code_cache)"]
        end

        subgraph PodB["Host Pod B (POD_NAME=host-b)"]
            ApiB["Axum API + RBAC (同一受控写入链路)"]
            PmB["PluginManager + Reconciler"]
            KernelB["HostKernel + Local EventBus"]
            CacheB["emptyDir 本地缓存 (解压树 / QuickJS / Wasm code_cache)"]
        end
    end

    subgraph Backing["共享持久层 (唯一权威数据底座)"]
        PG["PostgreSQL (权威期望态 / 任务队列 / 副本观测 / 加密金库 / LISTEN-NOTIFY)"]
        S3["S3 / MinIO (不可变签名 .agipkg 制品池, If-None-Match)"]
        Bak["AgiStackBackup / Restore (PG Dump + S3 Prefix 强引用校验快照)"]
    end

    Web --> SVC
    Portal -->|"集群 CR 管理 (基础设施)"| OP
    Portal -->|"只读聚合读数 (无独立副本库)"| PG
    Portal -->|"受审管理写操作 (复用 superadmin 鉴权)"| SVC
    SVC --> ApiA
    SVC --> ApiB
    OP -->|"Reconcile Deployment / Migrate / Backup"| K8s
    OP -->|"Backup / Restore Jobs"| Bak

    ApiA --> PmA
    ApiB --> PmB
    PmA <-->|"CAS 写入 / 任务领取 / NOTIFY / 心跳"| PG
    PmB <-->|"LISTEN 提示 / 定期对账 / 心跳"| PG
    PmA <-->|"PUT 不可变包 / GET 重验签"| S3
    PmB -->|"GET 重验签 (优先命中只读 Seed)"| S3
    PmA --> CacheA
    PmB --> CacheB
    PmA --> KernelA
    PmB --> KernelB
    Bak --> PG
    Bak --> S3
```

### 4.2 时序 1：跨副本安装 / 升级提交与滚动收敛

```mermaid
sequenceDiagram
    participant UI as Web UI / SaaS 门户 (Superadmin)
    participant A as Host Pod A (接收写请求)
    participant S3 as S3 / MinIO (不可变制品池)
    participant PG as PostgreSQL (权威状态 + NOTIFY 提示)
    participant B as Host Pod B (兄弟副本)
    participant U2 as 浏览器 (连在 Pod B)

    UI->>A: POST /api/v1/plugins/install (spec, expected_sha256, expected_patch_revision)
    A->>A: 校验 superadmin + 权限 + managementMode!=DeclarativeOnly + 预检绑定
    A->>PG: INSERT plugin_tasks (status=pending, 唯一活跃约束)
    A-->>UI: 202 Accepted (task_id, scope=cluster)

    Note over A,PG: 任意健康副本 (不限 Pod A) 通过 SKIP LOCKED + 租约领取任务
    A->>PG: CLAIM plugin_tasks (status=running, lease_expires_at_ms)
    A->>A: 拉取市场/本地种子 .agipkg -> 本地解码 + Ed25519 验签 + 信任与依赖校验
    A->>PG: 预占/核对 plugin_artifacts (project_id, archive_sha256) 分配 storage_generation=G (staging/active)
    A->>S3: PUT plugins/v1/projects/<project_id>/artifacts/<archive_sha256>.g<G>.agipkg (If-None-Match: *)
    S3-->>A: 200 OK (或同代次 staging 412 且读回摘要一致 -> 幂等成功)
    A->>PG: BEGIN; 校验 desired_revision == expected 且 gen=G 未被 GC 置 deleting; 置 active + 写 desired_* + desired_revision+1 + task=succeeded; COMMIT
    A->>PG: SELECT pg_notify('agistack_plugin_sync', '{project,profile,desired_revision}')

    par Pod A 本地同步
        A->>A: 本机缓存已验签 -> 挂载/双槽切换 -> 本地 emit host.ui.changed
        A->>PG: UPSERT plugin_replica_state (pod-a, applied_revision=R+1, synced)
    and Pod B 收到 NOTIFY 提示 (或周期对账兜底) 同步
        PG-->>B: NOTIFY agistack_plugin_sync (desired_revision=R+1)
        B->>PG: 读取 desired_revision=R+1 差异集合与 trusted_publishers
        B->>S3: GET plugins/v1/projects/<project_id>/artifacts/<archive_sha256>.g<G>.agipkg (若 Seed 未命中)
        B->>B: 零信任本地重新验签 + 解压至 emptyDir artifacts/<dir_sha256>/ + 事务挂载
        B->>PG: UPSERT plugin_replica_state (pod-b, applied_revision=R+1, synced)
        B->>U2: 本地 SSE host.ui.changed -> 刷新 assembly / boot-graph
    end

    UI->>B: GET /api/v1/plugins/tasks & GET /api/v1/plugins (命中任意 Pod)
    B->>PG: 读取任务终态 + desired_revision + 所有活跃副本 plugin_replica_state
    B-->>UI: 返回 synced_replicas=2 / active_replicas=2 -> 前端显示「全局已生效」
```

### 4.3 时序 2：Pod 重启 / HPA 扩容 / 滚动替换冷启动严格追平

```mermaid
sequenceDiagram
    participant K8s as Kubernetes Kubelet
    participant C as 新启动 Host Pod C (空 emptyDir)
    participant Seed as 本地只读 Seed (可选)
    participant PG as PostgreSQL
    participant S3 as S3 / MinIO

    K8s->>C: 启动 agistack-host --profile cloud (startupProbe /ready 180s)
    Note over K8s,C: 决策 U3: 追平完成前 /ready 严格返回 503，绝不提前接流或接任务
    C->>PG: 连接 PG + 校验最低迁移版本 + 检查 plugin_cluster_head
    alt 全新空白集群 (desired_revision == 0 且未跳过默认插件)
        C->>PG: 尝试抢占 cluster bootstrap 任务租约 (仅 1 个副本执行首启引导)
        Note over C,PG: 其他并发启动副本等待 bootstrap 任务完成而非各自拉市场
    else 集群已有期望状态 (desired_revision = R > 0)
        C->>PG: 读取 desired_revision=R 完整期望快照 + trusted_publishers
        loop 每个启用或被保留槽位引用的制品
            C->>Seed: 优先按 archive_sha256 查本地只读 Seed 目录
            alt Seed 命中且重验签通过
                C->>C: 解压至 emptyDir artifacts/<dir_sha256>/
            else 未命中
                C->>S3: GET plugins/v1/projects/<project_id>/artifacts/<archive_sha256>.g<G>.agipkg
                C->>C: 零信任本地重验签 + 解压至 emptyDir
            end
        end
        C->>C: 按依赖拓扑激活全部已启用插件并构建 ClientAssetIndex
        C->>PG: UPSERT plugin_replica_state (pod-c, applied_revision=R, sync_phase=synced)
    end
    C->>PG: 启动 LISTEN agistack_plugin_sync + 周期对账 + 心跳协程
    Note over C,PG: 启动期若有并发新提交 (R+1)，启动后首轮对账立刻追平，绝不丢失通知
    K8s->>C: GET /ready -> 200 OK (仅当 PG ok && applied_revision >= boot_target && sync_phase == synced)
    Note over K8s,C: K8s Service 开始向 Pod C 导流，零冷启动缺包 404/503
```

---

## 5. 数据模型与存储契约

### 5.1 控制面与数据面边界

- **控制面（Control Plane，逻辑职责，运行于任意 Host 副本内）**：
  - 入口：`/api/v1/plugins/*` 管理读写端点（`superadmin` 独占；SaaS 门户亦必须复用此同一受控入口）。
  - 职责：权限校验、`managementMode` 治理策略校验、请求预检、S3 不可变制品入库、PG 乐观锁事务提交、集群任务编排（`plugin_tasks` 抢占与租约续期）、审计记录、广播 `NOTIFY` 提示、聚合多副本观测态。
  - 关键约束：**控制面读必须读 PG**，禁止返回单个 Pod 内存态冒充集群态；控制面写必须先持久化到 S3 再提交 PG，禁止先改内存再写库。
- **数据面（Data Plane，每副本独立执行）**：
  - 入口：`/api/v1/p/{plugin_id}/*`、`/api/v1/ui/*`、`/api/v1/plugins/{id}/assets/*`、`/api/v1/plugins/{id}/modules/*`、`combo.mjs`。
  - 职责：监听 `LISTEN` 提示 + 定期对账将本 Pod 收敛至 PG `desired_revision`；维护本 Pod `HostKernel`、`RouteRegistry`、`ClientAssetIndex`、`emptyDir` 解压目录与编译缓存；上报 `plugin_replica_state`；驱动本 Pod `HostEventBus` 通知连在本 Pod 的 SSE/WS 客户端。

### 5.2 S3 对象存储布局（复用 `spec.storage.s3`，严格对齐项目与代次作用域）

复用集群已有的 `AGISTACK_S3_BUCKET` 与 `AGISTACK_S3_KEY_PREFIX`，按 **`project_id`（引用计数归属作用域）+ `storage_generation`（GC 墓碑围栏代次）** 限定独立不可变对象键：

```text
[<key_prefix>/]plugins/v1/projects/<project_id>/artifacts/<archive_sha256>.g<storage_generation>.agipkg
```

- **作用域 1:1 对齐（防跨项目误删）**：`project_id` 经既有 `validate_id` 校验（`1..=128` 位 ASCII `[A-Za-z0-9_-]`，严禁 `/` 与 `..`），与 PG `plugin_artifacts(project_id, archive_sha256)` 主键作用域严格一一对应。即使两个项目共享同一桶与 `key_prefix` 并上传完全相同字节的 `.agipkg`，它们也映射到互不相交的 S3 前缀，项目 A 的 GC 在路径与前缀守卫双重约束下绝不可能删除项目 B 仍引用的对象。
- **代次隔离与不可变性保证**：每个 `(project_id, archive_sha256)` 具有单调递增 `storage_generation >= 1`；上传时强制先在 PG 预占/核对目标代次 `G`，再沿用 `PreparedSpillObjects::put_once`（`crates/storage-s3/src/prepared_spill_objects.rs:102-141`）模式携带 `If-None-Match: "*"` 写入 `.g<G>.agipkg`。若收到 HTTP `412 Precondition Failed`，仅在同一 `G` 未进入 `deleting`/`deleted` 时执行有界读回校验字节长度、逐字节一致与 `archive_sha256` 方可视为幂等成功，否则报 `immutable plugin artifact conflict` 拒绝提交；若旧代次 `G` 已进入 `deleting`/`deleted`，必须分配新代次 `G+1` 并物理上传至 `.g<G+1>.agipkg`，确保任何在途延迟的 `DeleteObject(.g<G>)` 永不伤及新提交对象。
- **读取完整性保证**：`S3PluginArtifactStore::get_verified(archive_sha256, storage_generation)` 流式有界读回后必须校验字节长度 `<= 64 MiB` 且 `sha256(bytes) == archive_sha256`，防止网络截断或存储篡改进入解压管线（随后由各副本再执行完整 `.agipkg` 规范解码与 Ed25519 验签）。
- **大小与传输上限**：与 `.agipkg` 既有上限 `64 MiB` 对齐，远低于 `AgiStackBackup` 的 `DEFAULT_TRANSFER_MAX_OBJECT_BYTES = 512 MiB`（`apps/operator/src/backup_exec/s3_sync.rs:18`），天然可被备份与恢复全量传输。
- **存储重试加固**：在 `crates/storage-s3/src/config.rs:107-128` 为 `aws_sdk_s3::config::Builder` 显式配置有界标准重试（`RetryConfig::standard().with_max_attempts(max_retry_attempts)`，默认 `3`，可配置为 `1` 供严格单次重试测试使用）与有界 `operation_attempt_timeout`，消除当前无显式重试与单次超时策略缺陷。
- **安全边界**：只存储原始签名 `.agipkg` 压缩包，**严禁**将未签名解压文件、明文密钥、QuickJS 缓存或 Wasmtime AOT 机器码上传到 S3。

### 5.3 PostgreSQL 核心表设计（暂定候选迁移 `0016_cloud_plugin_registry.sql` — 仅为预留建议）

> **迁移编号协调说明（已核对 SaaS 占用事实）**：原稿中的 `0014` 已作废。经协调核对，SaaS 云端未推送分支 `feature/saas-admin-portal`（本地提交 `7770bb7`）已占用 `0014_saas_admin_governance.sql` 与 `0015_external_resources.sql`，且仍有后续未提交工作。本 RFC **严禁使用 `0014`/`0015`**，亦不重复实施或代建 SaaS 分支；插件注册表迁移暂定 `0016` **仅为预留建议**，Phase 1B 落盘实际 `.sql` 文件与 `crates/storage-pg/src/lib.rs` 修改前，必须等待 SaaS 源码可访问、最终迁移序列与最新 schema 确定并获协调确认。

全部新表按 `(project_id, profile_name)` 作用域隔离（兼容未来多项目/共享库），仅使用标准 SQL 扩展（expand-only），确保滚动升级期间旧副本与迁移 Job 兼容：

1. **`plugin_artifacts`**（内容寻址不可变制品元数据，按 `project_id` 隔离并与 S3 项目路径 1:1 绑定）：
   - PK: `(project_id, archive_sha256)`
   - 关键列：`storage_generation BIGINT NOT NULL DEFAULT 1 CHECK (storage_generation >= 1)`、`gc_state TEXT NOT NULL DEFAULT 'staging' CHECK (gc_state IN ('staging', 'active', 'deleting', 'deleted'))`、`gc_deleting_since_ms BIGINT`、`dir_sha256 TEXT NOT NULL`（与 `InstalledVersionsLedger`、`session_document_bindings`、PR `#256` `agipkg::process_module` 目录名完全对齐）、`plugin_id TEXT NOT NULL`、`version TEXT NOT NULL`、`schema_version TEXT NOT NULL`、`runtime_kind TEXT NOT NULL`、`parallel BOOLEAN NOT NULL`、`signer_key_id TEXT`、`package_trust_json JSONB NOT NULL`、`manifest_json JSONB NOT NULL`、`s3_object_key TEXT NOT NULL`（严格对应 `[<key_prefix>/]plugins/v1/projects/<project_id>/artifacts/<archive_sha256>.g<storage_generation>.agipkg`）、`archive_bytes BIGINT NOT NULL`、`created_at_ms BIGINT NOT NULL`、`gc_after_ms BIGINT`。
   - 唯一/索引：`UNIQUE (project_id, archive_sha256, gc_state)`（支撑活跃态复合外键围栏）、部分唯一索引 `CREATE UNIQUE INDEX idx_plugin_artifacts_live_dir ON plugin_artifacts (project_id, dir_sha256) WHERE gc_state IN ('staging', 'active')`、索引 `(project_id, plugin_id, version)`、索引 `(project_id, gc_state, gc_after_ms)`。
2. **`plugin_cluster_head`**（单行版本锚点与全局治理配置）：
   - PK: `(project_id, profile_name)`
   - 关键列：`desired_revision BIGINT NOT NULL DEFAULT 0`（单调递增，直接映射 HTTP 头 `X-Agistack-Patch-Revision`）、`patch_schema_version INT NOT NULL DEFAULT 2`、`bundles_json JSONB NOT NULL DEFAULT '[]'`、`cascade_disabled_json JSONB NOT NULL DEFAULT '{}'`、`bootstrap_status TEXT NOT NULL DEFAULT 'pending'`（`pending|running|completed|failed`）、`bootstrap_meta_json JSONB NOT NULL DEFAULT '{}'`、`trust_generation BIGINT NOT NULL DEFAULT 1`、`updated_at_ms BIGINT NOT NULL`、`updated_by TEXT`。
3. **`plugin_desired_packages`**（每个已安装插件包的期望槽位与双版本引用）：
   - PK: `(project_id, profile_name, plugin_id)`
   - 关键列：`installation_id TEXT NOT NULL`（不可复用实例 UUID，对应 `ParallelRelease.installation`）、`parallel_revision BIGINT NOT NULL DEFAULT 1`、`required_gc_state TEXT NOT NULL DEFAULT 'active' CHECK (required_gc_state = 'active')`、`current_archive_sha256 TEXT NOT NULL`（**复合 FK `(project_id, current_archive_sha256, required_gc_state)` `ON DELETE RESTRICT ON UPDATE RESTRICT` -> `plugin_artifacts(project_id, archive_sha256, gc_state)`**）、`current_dir_sha256 TEXT NOT NULL`、`current_version TEXT NOT NULL`、`previous_archive_sha256 TEXT`（**复合 FK `(project_id, previous_archive_sha256, required_gc_state)` `ON DELETE RESTRICT ON UPDATE RESTRICT` -> `plugin_artifacts(project_id, archive_sha256, gc_state)`**，PostgreSQL 默认 `MATCH SIMPLE` 下非空时强约束活跃态，支持离线双槽回滚）、`previous_dir_sha256 TEXT`、`previous_version TEXT`、`source TEXT NOT NULL`、`unavailable_optional_json JSONB NOT NULL DEFAULT '[]'`、`updated_at_ms BIGINT NOT NULL`。
4. **`plugin_desired_rows`**（逻辑安装行，覆盖默认行与 Schema 2.1 `multi_instance` 附加行）：
   - PK: `(project_id, profile_name, row_id)`
   - 关键列：`plugin_id TEXT NOT NULL`、`instance_key TEXT`（附加行唯一 UUID）、`source TEXT NOT NULL`（`installed|native`）、`enabled BOOLEAN NOT NULL`、`config_json JSONB NOT NULL DEFAULT '{}'`（严格脱敏无密钥）、`config_revision BIGINT NOT NULL DEFAULT 0`、`granted_permissions_json JSONB`（`NULL` 表示默认必需授权）、`updated_at_ms BIGINT NOT NULL`。
5. **`plugin_trusted_publishers` / `plugin_market_indexes` / `plugin_compat_exemptions`**：
   - `plugin_trusted_publishers`: PK `(project_id, profile_name, key_id)`，列 `public_key_ed25519`、`label`、`created_at_ms`。变更时在同一事务递增 `plugin_cluster_head.trust_generation` 与 `desired_revision`。
   - `plugin_market_indexes`: PK `(project_id, profile_name, index_id)`，列 `kind`、`url`、`public_key`、`enabled`、`priority`、`updated_at_ms`。
   - `plugin_compat_exemptions`: PK `(project_id, profile_name, plugin_id)`，列 `allowed_version`、`host_api_version`、`created_at_ms`。
6. **`plugin_tasks`**（持久化集群 FIFO/串行任务队列，替代 Cloud 下的纯内存 `PluginTaskQueue`）：
   - PK: `task_id TEXT`
   - 关键列：`project_id`、`profile_name`、`batch_id`、`plugin_id`、`operation`（`install|update|rollback|uninstall|bootstrap`）、`idempotency_key TEXT`、`expected_patch_revision BIGINT`、`request_json JSONB NOT NULL`（脱敏，不含凭据）、`status TEXT NOT NULL`（`pending|running|succeeded|failed|cancelled`）、`claimed_by_replica TEXT`、`lease_epoch BIGINT NOT NULL DEFAULT 0`、`lease_expires_at_ms BIGINT`、`target_desired_revision BIGINT`、`result_json JSONB`、`error_message TEXT`、`log_lines_json JSONB NOT NULL DEFAULT '[]'`（上限 120 行）、`created_at_ms`、`started_at_ms`、`finished_at_ms`。
   - 并发索引：
     - 同一插件禁止并行活跃任务：`CREATE UNIQUE INDEX idx_plugin_tasks_active_plugin ON plugin_tasks (project_id, profile_name, plugin_id) WHERE status IN ('pending', 'running')`；
     - 幂等键去重：`CREATE UNIQUE INDEX idx_plugin_tasks_idempotency ON plugin_tasks (project_id, profile_name, idempotency_key) WHERE idempotency_key IS NOT NULL`；
     - 队列消费顺序：`(project_id, profile_name, created_at_ms ASC, task_id ASC) WHERE status = 'pending'`。
7. **`plugin_replica_state`**（每副本实际运行态与心跳观测表）：
   - PK: `(project_id, profile_name, replica_id)`
   - 关键列：`boot_id TEXT NOT NULL`（单次进程启动 UUID，区分同名 Pod 重启）、`host_version TEXT NOT NULL`、`applied_revision BIGINT NOT NULL DEFAULT 0`、`applied_trust_generation BIGINT NOT NULL DEFAULT 0`、`sync_phase TEXT NOT NULL`（`bootstrapping|synced|syncing|degraded|draining`）、`plugins_json JSONB NOT NULL DEFAULT '[]'`（每插件 `row_id`, `plugin_id`, `version`, `dir_sha256`, `generation`, `enabled`, `state`, `execution` [兼容 PR `#256`], `last_error`）、`last_error TEXT`、`last_sync_ms BIGINT NOT NULL`、`heartbeat_at_ms BIGINT NOT NULL`、`lease_expires_at_ms BIGINT NOT NULL`。
8. **`plugin_hub_logs`**（跨副本一致的操作日志，替代本地 `plugin-hub.log`）：
   - PK: `seq BIGSERIAL`，列 `project_id`、`profile_name`、`replica_id`、`plugin_id`、`action`、`level`、`message`、`created_at_ms`，按 `project_id, profile_name` 保留最近 2,000 条（定期修剪）。
9. **`plugin_artifact_pins`**（显式强引用钉住表，保障备份与受保护回滚不依赖时间窗口假定）：
   - PK: `(project_id, pin_id)`
   - 关键列：`pin_kind TEXT NOT NULL`（`backup_snapshot | rollback_hold | policy_hold`）、`required_gc_state TEXT NOT NULL DEFAULT 'active' CHECK (required_gc_state = 'active')`、`archive_sha256 TEXT`（可空；为 `NULL` 表示项目级全量备份屏障，非空时带 **复合 FK `(project_id, archive_sha256, required_gc_state)` `ON DELETE RESTRICT ON UPDATE RESTRICT` -> `plugin_artifacts(project_id, archive_sha256, gc_state)`**）、`holder_id TEXT NOT NULL`（如 `backup_id`）、`expires_at_ms BIGINT NOT NULL`（仅作僵死泄漏超时兜底，不作为正常备份正确性前提）、`created_at_ms BIGINT NOT NULL`。
10. **`plugin_s3_gc_queue`**（待物理删除的已淘汰 S3 代次对象出箱表，围栏并发重用与延迟删除）：
    - PK: `(project_id, archive_sha256, storage_generation)`
    - 关键列：`s3_object_key TEXT NOT NULL`（严格指向已淘汰的 `.g<storage_generation>.agipkg`）、`enqueued_at_ms BIGINT NOT NULL`、`last_attempt_ms BIGINT`、`attempt_count INT NOT NULL DEFAULT 0`。
11. **现有秘密补偿键与工作流策略意图对齐**：
    - 密钥存储继续使用 `plugin_encrypted_secrets`（`0013`），在 Cloud PG 模式下将配置撤销/删除补偿槽名从基于本地路径的 `sha256(canonical_profile_dir)` 切换为稳定逻辑作用域 `sha256(project_id || '\0' || profile_name)`，消除 Pod 路径差异隐患；
    - `config/policy_change.rs` 的 2PC 意图在 PG 模式下直接随同一 PG 事务更新 `plugin_journal_state` 与 `plugin_desired_packages`，消除本地 `profile.patch.policy-change` 文件在 `emptyDir` 丢失导致的策略永久悬挂风险。

### 5.4 S3 制品垃圾回收（GC）、墓碑/代次围栏与强引用完整性闭环

备份恢复、回滚与并发写入重用的持久性**严禁依赖「24h 延迟删除时间窗口」或「先删 PG 行再删 S3」的竞态假设**，必须同时满足三项硬不变量：

1. **作用域对齐不变量（消除跨项目误删）**：
   - S3 对象键固定为 `[<key_prefix>/]plugins/v1/projects/<project_id>/artifacts/<archive_sha256>.g<storage_generation>.agipkg`，与 `plugin_artifacts(project_id, archive_sha256)` 引用计数归属 1:1 对齐；项目 A 的任何 GC 与 `delete_unreferenced` 均无法触达项目 B 的前缀。
2. **数据库级活跃态复合外键与软引用保护集合（硬约束）**：
   - `plugin_desired_packages.{current,previous}_archive_sha256` 与非空 `plugin_artifact_pins.archive_sha256` 通过复合外键 `(project_id, ..., required_gc_state='active') REFERENCES plugin_artifacts(project_id, archive_sha256, gc_state) ON DELETE RESTRICT ON UPDATE RESTRICT` 钉死；PostgreSQL 在 MVCC 事务层同时保证：(a) 只要存在任一引用行，GC 无法将 `gc_state` 从 `'active'` 改为 `'deleting'`；(b) 一旦 GC 将 `gc_state` 置为 `'deleting'`，任何并发事务均无法插入指向该行的引用；
   - `plugin_artifact_pins (pin_kind = 'backup_snapshot')` 存在期间，**同时冻结** `'active' -> 'deleting'` 状态转换与 `plugin_s3_gc_queue` 的物理 S3 删除；
   - 任何被活跃 `plugin_tasks (pending/running)`、活跃 `plugin_replica_state (未过期心跳)`、保留 `session_document_bindings (artifact IS NOT NULL)`、未 retired 的 `plugin_journal_state (:policy:)` 或未过期 `client_ui_leases` 引用的制品，严禁进入 `'deleting'`。
3. **发布者预占 + 三阶段墓碑/代次围栏（彻底消除 GC 与并发重用竞态）**：
   - **发布者写入/重用协议（强前置围栏）**：
     1. **PG 预占代次（TX0）**：在信任 S3 任何已有对象之前，发布者在 PG 锁定 `(project_id, archive_sha256)`：
        - 行不存在 -> 插入 `(gc_state = 'staging', storage_generation = 1, s3_object_key = '...g1...')`；
        - 行已为 `'active'` -> 保持当前代次 `G` 并清空 `gc_after_ms = NULL`（无需重传 S3）；
        - 行已为 `'staging'` -> 加入同一代次 `G`；
        - 行处于 **`'deleting'` 或 `'deleted'`** -> **严禁复用旧 S3 对象（禁止接受旧代次 `412 Identical`）**；在同一事务确保旧键 `.g<G>` 已在 `plugin_s3_gc_queue` 中，然后将该行原子推进至 `(gc_state = 'staging', storage_generation = G + 1, s3_object_key = '...g<G+1>...', gc_deleting_since_ms = NULL, gc_after_ms = NULL)`；
     2. **强制物理上传新代次**：对处于 `'staging'` 的目标代次 `G_target`，发布者必须调用 `S3PluginArtifactStore::put_once_expected(archive_sha256, G_target, bytes)`（`If-None-Match: "*"`）将字节物理写入 `.g<G_target>.agipkg`（同代次并发 `staging` 触发 `412` 时须经逐字节与 SHA-256 校验通过）；
     3. **原子提交（Commit TX）**：在同一 PG 事务内执行 `UPDATE plugin_artifacts SET gc_state = 'active', gc_after_ms = NULL WHERE project_id = $1 AND archive_sha256 = $2 AND storage_generation = $G_target AND gc_state IN ('staging', 'active')`（若受并发抢占导致影响行数为 0 则事务中止并回到步骤 1 分配新代次重传），紧接着写入 `plugin_desired_packages` 活跃态复合外键并递增 `desired_revision`。
   - **GC 三阶段回收协议（物理删除完成前不撤销墓碑，延迟删除永不伤及新代次）**：
     1. **Stage 1（置墓碑并入出箱，TX1）**：确认项目无活跃 `backup_snapshot` 屏障、制品无软引用且超过宽限期（`'active'` 无引用满 `retention_grace_ms` 默认 24h，或崩溃遗留 `'staging'` 超 `1h` 且无活跃任务）后，在 PG 单事务内将行原子更新为 `gc_state = 'deleting', gc_deleting_since_ms = now`（受复合外键 `ON UPDATE RESTRICT` 保护），并向 `plugin_s3_gc_queue` 插入 `(project_id, archive_sha256, old_gen, old_s3_object_key)`；
     2. **Stage 2（物理删除旧代次 S3 对象）**：GC 消费 `plugin_s3_gc_queue`（先再次确认无活跃 `backup_snapshot` 屏障），调用 `S3PluginArtifactStore::delete_unreferenced(archive_sha256, old_gen)` 仅删除 `.g<old_gen>.agipkg`；即使该请求在网络中滞留数分钟后才到达 S3，任何新重传数据都位于 `.g<old_gen+1>.agipkg`，绝不会被误删；
     3. **Stage 3（清理出箱并落定 `'deleted'`，TX2）**：仅在 S3 确认 `old_s3_object_key` 物理删除成功后，删除 `plugin_s3_gc_queue` 对应记录，并将仍停留在 `(gc_state = 'deleting', storage_generation = old_gen)` 的 `plugin_artifacts` 行更新为 `gc_state = 'deleted'`（保留单调 `storage_generation` 水位线防止回退重用旧代次）。

---

## 6. 生命周期、一致性语义、容错与 UI 就绪判定

### 6.1 生命周期状态机（期望态 vs 副本实际态）

```mermaid
stateDiagram-v2
    [*] --> Pending: 控制面校验并入队 plugin_tasks
    Pending --> Staging: 协调副本抢占任务租约 + 下载并验签
    Staging --> Failed: 签名/信任/依赖/兼容性校验失败 (不修改 desired_revision)
    Staging --> ArtifactPersisted: S3 PUT (If-None-Match) + 摘要校验通过
    ArtifactPersisted --> Committed: PG 单事务更新 desired_* 并递增 desired_revision + NOTIFY 提示
    Committed --> Syncing: 各活跃副本收到 NOTIFY / 对账触发追平
    Syncing --> GloballySynced: 全部活跃非排空副本 applied_revision >= target 且无降级
    Syncing --> PartiallyReady: 超过收敛窗口仍有副本 syncing 或 degraded
    PartiallyReady --> GloballySynced: 滞后副本恢复追平或异常 Pod 被替换
    PartiallyReady --> RolledBack: 管理员发起显式回滚 (产生新 desired_revision+1)
```

各核心操作语义如下：

1. **安装（Install / Batch Install）**：
   - 协调副本验签 -> 写 S3 -> PG 事务新增 `plugin_desired_packages` + `plugin_desired_rows` 并递增 `desired_revision` -> 发 `NOTIFY` 提示。
   - 若为批量安装（`POST /api/v1/plugins/install/batch`），沿用 `plan_sha256` 校验与按依赖顺序逐包提交语义，每包失败仅回滚该包，已提交的前置包保持有效。
   - 当集群配置为 `managementMode: DeclarativeOnly` 时，所有运行期插件安装/升级/卸载/启停/配置写入口在控制面入口直接 Fail-Closed 拒绝（HTTP `403 PLUGIN_MANAGEMENT_DECLARATIVE_ONLY`），仅保留只读查询与 Seed 同步。
2. **同步与激活（Sync & Activate）**：
   - 每个副本的 `ReplicaSyncWorker` 串行消费目标 `desired_revision`（合并中间版本跳跃，但对信任撤销/禁用先做安全撤权）。
   - 拉取字节后**必须完整重验签**（包括复核 `plugin_trusted_publishers` 与 `dir_sha256`），复用现有 `PluginManager::stage_lifecycle`（`HostKernel::defer_lifecycle`）原子切换本地注册表与 `ClientAssetIndex`，完成后更新 `plugin_replica_state` 并在本副本触发 `host.plugin.activated`/`host.ui.changed`。
3. **升级（Upgrade — Parallel 与 Serial 差异化）**：
   - **Parallel 插件（`runtime.parallel: true`）**：新制品写入 `current_archive_sha256`，旧制品自动下沉至 `previous_archive_sha256`（最多保留 2 槽，若活跃 `session_document_bindings` / `client_ui_leases` / 未 retired 策略占用被淘汰槽位，沿用现有 `409 plugin_manager/parallel_slots_busy` 拒绝）。各副本异步拉取新版并热切默认入口，旧任务/旧租约按 `det-{old_ver}-{old_digest}` 与 `artifacts/<old_dir_sha256>/` 平滑收尾。
   - **Serial 插件（`runtime.parallel: false`）**：提交新 `desired_revision` 后，各副本在本机按既有 `Quiescence` 屏障（`<= 30s` 等待安全步骤边界）逐一停旧启新；若单副本等待超时则标记本副本 `degraded` 并在下轮对账重试，不影响已切换的健康副本。
4. **回滚（Rollback）**：
   - 对保留了 `previous_archive_sha256` 的 Parallel 插件（及任何被 `plugin_artifact_pins` 强引用保留的目标版本），回滚**不依赖外网市场**：直接引用 S3 中已受强引用保护的不可变包（先复核当前 `plugin_trusted_publishers` 未撤销该签名者，防止复活已撤信包），在 PG 中以**新的 `desired_revision + 1`** 交换 `current` 与 `previous` 指针并广播。绝不倒退 `desired_revision`！
5. **卸载（Uninstall）**：
   - PG 事务内校验无多实例附加行、无活跃依赖、无 `session_document_bindings` / 活跃策略占用 -> 撤销 `client_ui_leases` -> 删除 `plugin_desired_rows` & `plugin_desired_packages`、清理配置密钥（`plugin_encrypted_secrets`）、清理 `plugin_scoped_kv`、递增 `desired_revision` -> 广播 `NOTIFY`。
   - 各副本同步后立即卸载本地实例、撤销 `HostEventBus` 活跃执行、删除本地 `emptyDir` 缓存目录；S3 原始包在确认无强引用后进入延迟 GC 流程。
6. **启停 / 配置 / 授权 / 发布者信任变更（同步写路径）**：
   - `toggle`、`batch/toggle`、`batch/patch`、`PUT/PATCH config`、`PUT permissions`、`POST/DELETE publishers` 均为短事务控制面操作：在 PG 事务内执行 `expected_patch_revision`（及单行 `expected_revision`）CAS，校验并提交后立即发 `NOTIFY`，且请求处理副本先在本地应用完本副本变更（保证发起请求者的紧邻同 Pod 读立即可见），再返回新 `revision` 与初始 `sync` 摘要。
   - **安全优先原则**：移除可信发布者或撤销权限/禁用插件时，各副本优先执行本地停用与 `revoke_executions` / `revoke_ui_leases`，不得因 S3 不可用而跳过撤权！

### 6.2 并发控制、幂等、一致读、断线重连与定期对账

- **并发控制与幂等**：
  - 所有集群级写请求携带 `expected_patch_revision`，PG 事务内对 `plugin_cluster_head` 执行 `SELECT ... FOR UPDATE` 核对 `desired_revision`，不匹配直接返回 `409 plugin_manager/revision_conflict`（与单行 `409 CONFIG_CONFLICT` 语义完全保留）。
  - 集群任务协调：使用 `pg_advisory_xact_lock` + `plugin_tasks` 租约（默认 30s TTL，每 10s 续期）。若执行任务的副本在中途 OOM/被杀，租约过期后另一健康副本可安全接管（因为 S3 `PutObject` 幂等、PG 提交原子，接管不会产生半写或重复递增版本）；若超过最大重试次数（默认 2 次）则终结为 `failed` 供管理员诊断。
  - 客户端可传 `Idempotency-Key`（或复用 `plan_sha256` / 稳定任务键），同键重试返回既有 `task_id` 而非重复入队。
- **跨副本一致读策略（解决 Pod A 写 -> Pod B 读撕裂）**：
  - **管理面读（`GET /api/v1/plugins`, `/tasks`, `/tasks/{id}`, `/publishers`, `/market/indexes`, `/logs`, `/{id}/config`）**：直接读取 PG 权威表 + `plugin_replica_state` 聚合视图，任意副本返回 100% 一致的 `X-Agistack-Patch-Revision` 与任务进度。
  - **数据面热读（`GET /api/v1/ui/assembly`, `/ui/boot-graph`, `/plugins/{id}/assets/*`, `/modules/*`, `/api/v1/p/{id}/*`）**：
    - 正常收敛后（`LISTEN`/`NOTIFY` 通常在 `< 500ms` 完成小包同步）所有副本直接从本地内存与 `emptyDir` 零数据库开销服务。
    - **按需快进（Bounded Single-Flight Catch-Up）**：若请求命中滞后副本（例如客户端携带了较新的 `x-agistack-plugin-generation`、`?rev=`、或刚签发的 PG `client_asset_tickets` 指向当前 Pod 尚未本地激活的插件/版本），该副本触发一次**单飞合并、有界超时（如 `<= 3s`）的即时追平**；追平成功即正常返回 `200`，若在超时内未完成或处于降级，则返回结构化可重试错误（`503 PLUGIN_SYNCING` + `Retry-After: 2` + `FailureInfo`），**绝不返回误导性的 `404` 或静默回退旧版**！
    - **安全红线**：`assets/*` 与 `modules/*` 仅从本 Pod 已完成本地 Ed25519 验签与目录完整性校验的本地树读取，绝不把 S3 原始对象透传给浏览器。
- **断线重连与定期对账（`LISTEN`/`NOTIFY` 仅为提示）**：
  - 独立 `PgListener` 监听 `agistack_plugin_sync`（载荷严格 `< 1 KiB`，仅含 `{origin_replica_id, project_id, profile_name, desired_revision, trust_generation, kind}`，远低于 PG 8,000 字节上限，不含任何配置正文或密钥）。
  - 监听连接断开时采用指数退避重连（`1s -> 2s -> 4s -> ... -> 30s`），**每次重连成功无条件执行一次全量对账**，彻底弥补断线窗口内可能丢失的 `NOTIFY`。
  - 外加后台定期对账循环（默认 `15s` + `±20%` 随机抖动）和副本心跳循环（每 `10s` 续期，`lease_expires_at_ms = now + 30s`）。即使 `NOTIFY` 100% 不可达或被丢弃，副本仍必须在最多 1 个对账周期内收敛至最新 `desired_revision`。
  - 同步加固：`HostNetworkPolicyManager`（`crates/api/src/network_policy.rs`）同时接入该同步通道的 `network_policy` 通知类型，确保市场代理/Fake-IP 策略在所有副本即时一致。

### 6.3 重启、扩容、滚动替换与存储故障下的可用性（严格落实决策 U3）

| 故障 / 运维场景 | 预期系统行为 | `/ready` 探针与流量影响 |
| :--- | :--- | :--- |
| **Pod 崩溃重启 / HPA 扩容（严格 U3）** | 新 Pod 启动时读 PG `desired_revision` -> 优先命中本地只读 Seed（按 `archive_sha256`）-> 缺包拉 S3 -> 零信任重验签并激活全部已启用插件 -> 构建 `ClientAssetIndex` -> 上报 `synced` | **严格 Fail-Closed**：追平完成前 `/ready` 必须返回 `503`（受 180s `startupProbe` 保护），Service 不向未完全就绪 Pod 导流或派发任务；若某启用插件持续激活失败，新 Pod 不得降级放行接流，应由管理员核查并显式回滚至可用版本 |
| **首次全新集群启动（多副本同时冷启）** | 所有副本竞争 PG `bootstrap` 租约，仅 1 副本执行默认插件引导（Seed 或在线市场）并入库 S3+PG；其余副本监听等待 `bootstrap_status == completed` 后从 S3 同步 | 全部副本在引导完成并本地同步激活后进入 `200 Ready`，消除“不同 Pod 各自拉市场导致版本漂移” |
| **Operator 受控滚动升级（Host 新镜像）** | 先跑 `agistack-host migrate` Job（expand-only 迁移），再按 `maxUnavailable: 0, maxSurge: 1` 滚动替换；旧 Pod 收到 `SIGTERM` 立即标 `draining`（不再计入全局完成分母） | 零中断；新 Pod 完全追平 PG 期望态后才接流，旧 Pod 优雅排空 |
| **S3 / MinIO 短暂不可用** | **已同步在役 Pod**：保留已加载插件与本地缓存，继续提供读与业务服务；**控制面**：需要拉/存新包的 install/update 失败返回 `503`（不改 PG 期望态）；纯启停/改配置/撤权若本地已有缓存或无需拉包仍可提交，缺包在役副本标 `degraded` 等待 S3 恢复后自动对账追平；**新冷启 Pod** 若无法命中只读 Seed 且 S3 不可达则停留在启动未就绪 | 在役健康 Pod 保持 `/ready = 200`（不因 S3 抖动雪崩重启）；未就绪新 Pod 严格不接流 |
| **PostgreSQL 短暂不可用** | 沿用现有 `PgReadinessCheck`（2s 超时）：`/ready` 返回 `503`；全部插件控制面写操作 Fail-Closed 拒绝；已有内存态不破坏，PG 恢复后 `PgListener` 自动重连并全量对账 | `/ready = 503`，故障恢复后自动自愈 |
| **单在役副本后续热同步失败（如节点磁盘满 / 进程 worker 异常）** | 该副本在 `plugin_replica_state` 上报 `sync_phase = 'degraded'` + 脱敏错误码；兄弟副本不受影响继续服务；Prometheus 暴露 `agistack_plugin_sync_degraded = 1` | 不污染 PG 期望态；UI 明确展示「部分就绪/降级」供告警与排障 |

### 6.4 Web UI 与 SaaS 门户「全局完成」vs「部分就绪」展示语义

在 `InstalledPluginOverviewDto`（及 `PluginTaskDto`）新增**可选向后兼容字段** `cluster_sync?: PluginClusterSyncDto`（Desktop/单机模式为 `undefined`，UI 零变化）：

```ts
// 仅示意契约结构，实施时由 Rust 经 ts-rs 自动导出至 packages/plugin-contracts/src/generated/
interface PluginClusterSyncDto {
  desired_revision: number;
  active_replicas: number;      // 心跳未过期且 sync_phase !== 'draining' 的副本数
  synced_replicas: number;      // applied_revision >= desired_revision 且 sync_phase === 'synced'
  syncing_replicas: number;     // applied_revision < desired_revision 且 sync_phase in ('bootstrapping','syncing')
  degraded_replicas: number;    // sync_phase === 'degraded'
  status: 'synced' | 'syncing' | 'partially_ready' | 'degraded' | 'unknown';
  replicas: Array<{
    replica_id: string;
    applied_revision: number;
    sync_phase: 'bootstrapping' | 'synced' | 'syncing' | 'degraded' | 'draining';
    last_sync_ms: number;
    last_error?: string;
    // 兼容 PR #256: 可在插件明细中按副本挂接 execution?: PluginExecutionDto
  }>;
}
```

**严格前端判定规则**：
1. **何时可显示「全局已完成 / 全局已生效」**：仅当 `task.status === 'succeeded'` **且** `cluster_sync.active_replicas >= 1` **且** `cluster_sync.synced_replicas === cluster_sync.active_replicas` **且** `cluster_sync.degraded_replicas === 0`（且每插件级 `synced_replicas === active_replicas`）时。
2. **何时只能显示「已提交，同步中（部分就绪）」**：当 `task.status === 'succeeded'` 但 `synced_replicas < active_replicas`（或刚完成 `toggle`/`config`/`permissions` 写入但仍有副本在追平）时。UI 展示精确计数（如「集群同步中：1/2 副本已生效」），并保持有界轮询直到全部收敛或超时。
3. **何时必须显示「部分就绪（存在异常副本）」**：同步等待超过收敛阈值（默认 `60s`）仍有副本 `applied_revision < desired_revision`，或任一副本明确报告 `degraded`。UI 必须以警告/错误态列出异常 `replica_id` 与脱敏错误原因，提供「刷新状态 / 触发重试 / 回滚」入口，**严禁伪报全局成功**。
4. **何时显示「集群状态未知」**：PG 观测不可达或 `active_replicas === 0`。UI 暂停写操作提示刷新检查。

---

## 7. 安全、签名、隔离与审批保障

本方案严格遵守零特权与最小权限原则，**不引入任何安全降级**：

1. **S3 零信任重验签**：将 S3/MinIO 视为不可信持久化传输层。协调副本入库前验签，**每一个消费副本从 S3 拉取后仍必须重新执行完整的 `.agipkg` 规范解码、SHA-256 校验、`SIGNATURE.ed25519` 验签、`trusted_publishers` 校验与 Cloud `accept_risk=false` 拦截**，杜绝 S3 凭据泄露或存储篡改导致未签名代码执行。
2. **权限不扩大、不新增万能凭据**：
   - `/api/v1/plugins/*` 全部写与管理读继续绑定 `superadmin` + `host:plugins:manage` / `host:plugins:inspect` / `host:permissions:manage`；
   - SaaS 门户复用同一认证与授权边界，严禁任何跳过 `superadmin` 校验或审批确认的内部后门凭据；
   - Kubernetes Operator RBAC 维持 `charts/agistack-operator/templates/rbac.yaml` 现有最小集（零新增 PVC/Secret 写权限、零 `*` 通配符）。
3. **凭据与日志严格脱敏**：
   - 明文密钥永不写入 S3、PG `plugin_desired_rows.config_json`、`plugin_tasks.request_json`、`plugin_replica_state` 或 `NOTIFY` 载荷；所有密钥继续严格留在 `plugin_encrypted_secrets`（AES-256-GCM + `record_key` AAD）。
4. **保留 `#255` 沙箱 UI 与 `#245` 通知隔离**：
   - `sandbox_iframe` 资产继续走 `POST /api/v1/plugins/{id}/asset-ticket`（PG `client_asset_tickets`，120s HttpOnly `SameSite=Strict` Cookie）与严格 CSP 头；登出立即吊销全集群票据。
5. **兼容 PR `#256` 进程隔离与本地缓存安全**：
   - Schema `2.2` `process` worker 的 Wasmtime `code_cache` 严格留在每 Pod 本地 `emptyDir`/受信临时目录且维持 `umask(0o077)`，绝不共享或上传 S3；`agipkg::process_module` 依赖的 `artifacts/<dir_sha256>/` 命名与本地重验签完全保留。

---

## 8. 初始化、备份恢复与中断回滚

### 8.1 初始化路径（落实决策 U4：不处理存量单机实例）

因当前无实际生产存量实例（用户决策 U4），无需构建存量本地 `--data-dir` 自动或兼容迁移逻辑，保持简洁、确定、可验证的初始化语义：

1. **全新 K8s 多副本集群**：
   - 部署前执行 `agistack-host migrate`（含集群插件注册表迁移），随后集群冷启自动由单一引导副本完成首次默认插件（优先只读 `seedImage`/`seedVolumeClaimName`，否则在线市场）向 S3+PG 的初始化，写入 `desired_revision = 1`，其他副本同步追平后统一通过 `/ready`。
2. **既有开发/测试集群重建升级**：
   - 执行一次 `migrate` Job 后滚动重启；按当前 `profiles/cloud.yaml` 或 `seedImage` 初始化 `desired_revision = 1`；PG 中已有 `plugin_encrypted_secrets`、`plugin_scoped_kv`、`plugin_journal_*` 与身份数据原样保留。
3. **Desktop / Headless / ACP / Cloud Loopback SQLite**：
   - 零迁移、零行为变化，继续使用本地 `LocalFsPluginStore`。

### 8.2 与 `AgiStackBackup` / `AgiStackRestore` 的强引用闭环协同

1. **备份期引用钉住与完整性校验（不单靠 24h 时间窗口假定）**：
   - `backup-exec` 开始前在 PG 写入一条 `plugin_artifact_pins (pin_kind = 'backup_snapshot', holder_id = backup_id, archive_sha256 = NULL)` 屏障行（同时冻结该项目下 `'active' -> 'deleting'` 转换及 `plugin_s3_gc_queue` 物理 S3 删除），完成后在 `finally` 路径清理该屏障行；
   - `backup-exec` 先执行 `pg_dump`（此时快照中所有 `plugin_desired_packages.{current,previous}_archive_sha256` 均受活跃态复合外键保护指向 `gc_state = 'active'` 的 `plugin_artifacts` 及对应精确 `.g<storage_generation>` 键），再递归复制 `spec.storage.s3.keyPrefix` 下所有 S3 对象；
   - **发布 `manifest.json` 前的强闭环门禁**：`backup-exec` 核对当前备份时刻 PG 中 `plugin_artifacts`（被 `plugin_desired_packages` 或活跃 `plugin_artifact_pins` 引用的集合）对应的每一个 `s3_object_key`（含精确 `project_id` 与 `.g<storage_generation>`）均已出现在本次 `s3_objects` 校验清单且 SHA-256 与 `archive_sha256` 一致；若缺失任一引用对象，**备份直接失败并拒绝发布残缺的 `manifest.json`**（同时不触发旧可用备份的保留期清理）。
2. **静默恢复（`AgiStackRestore`）**：
   - 恢复前 `--validate-only` 校验 `manifest.json` 全部 S3 对象 SHA-256 与 `vaultKeyFingerprint`；
   - 静默集群至 `replicas: 0` -> 恢复 PG（含 `storage_generation`、`gc_state`、`s3_object_key` 与 `plugin_s3_gc_queue`）-> 恢复 S3（包含 `<keyPrefix>/plugins/v1/projects/<project_id>/artifacts/*.g*.agipkg`）-> 运行 `agistack-host migrate` -> **执行恢复后状态清洗**：删除陈旧的 `plugin_replica_state` 心跳行、清理遗留 `backup_snapshot` 屏障行，并将恢复时刻仍处于 `running` 的未完成 `plugin_tasks` 标记为中断 `failed`（防止幽灵副本或僵尸任务误导 UI）；
   - 拉起 Host Pod 后，新 Pod 在 `/ready == 200` 之前按恢复后的 PG `desired_revision` 验证并加载所有启用插件及 `previous` 回滚引用校验，若 S3 缺少期望制品则严格 Fail-Closed 拒绝就绪；
   - `purgeS3PrefixBeforeRestore` 与 `vaultKeyFingerprint` 既有安全门禁 100% 保持不变。

### 8.3 中断回滚与特性降级策略

- **阶段性治理开关**：通过 `AgiStackCluster.spec.plugins.managementMode`（`Dynamic | DeclarativeOnly`）控制运行期动态管理开关；
- **SQL 迁移零破坏回滚**：新迁移严格 expand-only，不改写或删除 `0001..0013` 任何表/列/触发器。若应用镜像需要回滚到旧版，在 `AGISTACK_SKIP_AUTO_MIGRATE=1` 下不影响既有 `0001..0013` 契约；
- **单次插件升级中断**：若协调节点在 S3 上传后、PG 提交前崩溃，仅留下未被引用的 S3 对象（后续由无引用 GC 清理），PG `desired_revision` 不变；若在 PG 提交后崩溃，新状态已持久化，存活副本通过定期对账自动完成收敛。

---

## 9. SaaS 独立管理门户、工作区边界与在途 PR 协调规划

### 9.1 与 SaaS 独立管理门户的职责边界（澄清决策 U2）

明确「SaaS 门户作为唯一数据来源」的工程语义：**它是平台侧唯一的管理读数入口与受审操作入口，绝不是复制一套独立的权威状态库**。三方职责严格分层：

| 角色 / 组件 | 权威职责 | 禁止行为 |
| :--- | :--- | :--- |
| **Host + PostgreSQL（目标集群）** | **唯一权威数据底座**（`plugin_cluster_head`、`plugin_desired_*`、`plugin_artifacts`、`plugin_tasks`、`plugin_replica_state`、`plugin_encrypted_secrets`）与**唯一受控写入链路**（`superadmin` 鉴权、能力校验、Ed25519 验签、S3 入库、PG CAS 事务与审计） | 不得允许绕过 `superadmin`、权限或 `managementMode` 检查的快捷写入口 |
| **SaaS 独立管理门户** | **唯一运营读数聚合入口与受审控制入口**：跨集群只读聚合目标集群 PG 读模型 / Host `/api/v1/plugins`；写操作以审计身份代理至目标集群 Host 同一受控写入 API | **严禁**维护第二份插件期望状态库；**严禁**直连改写 PG 插件表跳过 Host 验签与生命周期校验；**严禁**新增绕过 `superadmin` 的万能内部凭据 |
| **Kubernetes Operator (`apps/operator`)** | **基础设施与声明式生命周期**：管理 `AgiStackCluster` Deployment/HPA/PDB/NetworkPolicy、序列化 `migrate` Job、`AgiStackBackup`/`AgiStackRestore`、只读 Seed 与集群级治理开关（`managementMode`） | **严禁**在 `AgiStackCluster.spec/status` 复制运行期逐插件列表或配置补丁（防 etcd 写放大与双控制面脑裂） |
| **共享集群 vs 独立集群隔离** | 默认共享集群内插件管理严格归属平台 `superadmin`（租户 `owner`/`admin` 不越权）；未来独立集群拥有独立 PG DB（或独立 `project_id` + 独立 S3 `keyPrefix` + 独立 `vaultMasterKey`） | 所有新表与 S3 路径均原生携带 `project_id` 与 `keyPrefix` 隔离维度，零 Schema 变更平滑兼容 |

### 9.2 与 Agent 工作区多副本持久化方案（RFC 0002）的严格区隔

- 插件持久化与同步（本 RFC）处理**集群级、低频、签名不可变代码/资产包向全量副本广播并门禁 `/ready`**；
- Agent 工作区持久化与故障恢复（[`RFC 0002`](./0002-cloud-multi-replica-agent-workspace-sync.md)，已批准采用 **CubeSandbox 原生持久化工作区**，默认持久 Volume + `juicefs`，废弃自研 S3 分块同步引擎）处理**租户/用户/项目/工作区级的数据面挂载（CubeSandbox）与最小业务权威状态/单写者围栏（PG）**，绝不阻塞 Pod `/ready`；
- 两者共享 PostgreSQL 基础设施、Operator 治理与 SaaS 门户读数规范，但拥有**完全独立的表集合、迁移槽位（插件候选 `0016` vs 工作区 `0017+`）、控制面与数据面职责边界**，严禁混为一个同步协议。本 RFC 的 Phase 1B–5 独立按既有计划推进。

### 9.3 在途 PR（`#256`、`#254`、`#253`）兼容性与共享文件冲突矩阵

| 在途 PR | 状态 / Head SHA | 核心关联与兼容要点 | 与本 RFC 实施的共享热点文件 | 冲突等级与处理建议 |
| :--- | :--- | :--- | :--- | :--- |
| **#257** (`fix/schedules-provider-notice-wait`) | **MERGED** @ `7a118201` | 主线 CI 修复已合入 | 无（仅 `SchedulesProvider.test.tsx`） | 已合入主线，本 worktree 已对齐至 `7a118201` |
| **#253** (`feat/bot-ds-upgrade`, Bot v0.4.0) | OPEN @ `565a3d62` | 新增路由、`isolation = "sandbox"` 与 `plugin_journal_*` 扩展；验证双版本并行与沙箱 iframe 切换 | 仅 `Cargo.lock`（零 `crates/plugins`、`crates/api`、`crates/storage-pg`、`crates/storage-s3`、`apps/operator` 重叠） | **极低（仅锁文件）**；本 RFC 不动 `agistack.bot` |
| **#254** (`feat/opensky-pr-candidate`, OpenSky) | OPEN @ `2364b47f` | 新增 Desktop-only `agistack.opensky` 及桌面原语；在 `toggle`/`uninstall`/`permissions`/`batch` 中增加 `revoke_desktop_leases_if_applicable` | `crates/plugins/src/lifecycle/{batch,mod,permissions,toggle,uninstall}.rs`, `apps/host/src/main.rs`, `apps/web/src/host/{HostAppShell.tsx,useAssemblyRecovery.ts}`, `Cargo.toml`, `Cargo.lock`, `Makefile` | **中-高（生命周期钩子与 `main.rs`）**；Phase 2+ 须在 `#254` 合入后保留其桌面租约撤销钩子 |
| **#256** (`feat/pr1-process-worker-foundation`, Schema 2.2 Process Worker) | OPEN @ `d870e534` | 引入 `agistack-plugin-host`、Schema `2.2`、`process_module`（强校验 `pkg.dir` 目录名 `== dir_sha256`）、本地 Wasmtime `code_cache`、以及 `InstalledPluginDto.execution` | `crates/plugins/src/manager.rs`, `crates/plugins/src/lifecycle/{bootstrap,disk_rows}.rs`, `crates/plugins/src/lifecycle/install/parallel.rs`, `crates/plugins/src/agipkg/{mod,binding}.rs`, `crates/api/src/contracts_plugins.rs`, `packages/plugin-contracts/src/generated/InstalledPluginDto.ts`, `Cargo.toml`, `Cargo.lock`, `Dockerfile`, `.github/workflows/ci.yml` | **高（`PluginManager`、`contracts_plugins`、生成的 TS DTO）**；必须保留 `artifacts/<dir_sha256>/` 命名、保持 `code_cache` Pod-local、将 `PluginExecutionDto` 纳入副本观测态 |
| **SaaS Admin Portal（`feature/saas-admin-portal`）** | 未推送云端分支，本地提交 `7770bb7` + 在途未提交工作 | 已占用 `0014_saas_admin_governance.sql` 与 `0015_external_resources.sql` | `crates/storage-pg/migrations/0014_*.sql`, `0015_*.sql`, `crates/storage-pg/src/lib.rs` | **高（迁移编号串行占用）**；Phase 1B 严禁使用 `0014`/`0015`，暂定预留建议 `0016`，须待 SaaS 源码可访问、顺序与最新 schema 明确后再实施 |

### 9.4 推荐串行交付次序

```mermaid
flowchart LR
    M0["origin/main (7a118201, #257 merged)"] --> P253["1. 合入 PR #253 (Bot v0.4.0)"]
    P253 --> P254["2. 合入 PR #254 (OpenSky)"]
    P254 --> P256["3. 合入 PR #256 (Schema 2.2 Process Worker)"]
    M0 --> R0["PR-RFC: 落盘 RFC 0001 + RFC 0002"]
    M0 --> R1A["PR-Phase 1A: storage-s3 不可变插件制品库 + 重试加固 (零迁移冲突)"]
    M0 -.->|"待 SaaS 0014/0015 明确顺序与 schema (暂定预留 0016+)"| R1B["PR-Phase 1B: storage-pg 注册表迁移 + Store"]
    P256 --> R2["PR-Phase 2: PluginManager 权威后端 + 集群任务队列"]
    R1A --> R2
    R1B --> R2
    R2 --> R3["PR-Phase 3: LISTEN/NOTIFY 追平 + 按需快进 + 严格 /ready"]
    R3 --> R4["PR-Phase 4: API DTO + Web 全局/部分就绪 UI"]
    R4 --> R5["PR-Phase 5: Operator DeclarativeOnly + 恢复清洗 + Kind 双副本验收"]
```

---

## 10. 分阶段 PR 拆分计划（Phase 1–5）

每个阶段拆分为独立可审阅、可单独通过 CI、可安全撤回的最小 PR：

### Phase 1A: S3 不可变插件制品适配与重试加固（零 PG 迁移冲突，可立即独立交付）
- **目标**：建立按项目与代次隔离的 S3 不可变签名 `.agipkg` 读写适配器（`[<key_prefix>/]plugins/v1/projects/<project_id>/artifacts/<archive_sha256>.g<storage_generation>.agipkg`）与有界重试配置，零改动运行路径、零占用 PG 迁移编号。
- **文件范围**：
  - `crates/storage-s3/src/config.rs`（增加可配置有界重试 `max_retry_attempts` 默认 `3` 与单次尝试超时 `operation_attempt_timeout_ms`）
  - `crates/storage-s3/src/plugin_artifact_store.rs`（新建：`S3PluginArtifactStore`、`PluginArtifactKey`、`PutPluginArtifact`、绑定校验后的 `project_id` 与 `storage_generation >= 1`、`If-None-Match: "*"`、64 MiB 上限、写后 412 字节+SHA-256 读回核验、读回 SHA-256 校验、项目与代次隔离列出及删除）
  - `crates/storage-s3/src/lib.rs`（导出模块与类型）
  - `crates/storage-s3/tests/plugin_artifact_wire.rs`（新建：离线 loopback HTTP 抓包验证项目/代次键隔离、`If-None-Match: *`、412 幂等/冲突拦截、409 不覆盖、500/503 重试与错误映射、SHA-256 篡改读回拦截）
- **前置依赖**：无（与 `#253`/`#254`/`#256` 及 SaaS Admin Portal PG 迁移零文件冲突）。
- **CI 与验收**：`cargo test -p agistack-storage-s3`、`cargo clippy -p agistack-storage-s3 --all-targets -- -D warnings`、`cargo fmt --check`。
- **风险与可撤回策略**：纯增量新模块 + 标准重试配置，无线上行为切换；单 PR 直接 revert。

### Phase 1B: PostgreSQL 权威注册表迁移与持久层（待协调确认迁移槽位归属）
- **目标**：建立 PG 权威 Schema（含活跃态复合外键 `ON DELETE RESTRICT ON UPDATE RESTRICT`、`gc_state`/`storage_generation` 墓碑代次围栏、`plugin_s3_gc_queue` 出箱与 `plugin_artifact_pins` 强引用钉住表）、`PgPluginRegistryStore`、`PgPluginSyncBroker`（`LISTEN`/`NOTIFY`）以及 `verify_migrations_present` 最低迁移版本检查，零改变现有运行路径。
- **文件范围**：
  - `crates/storage-pg/migrations/<allocated_num>_cloud_plugin_registry.sql`（新建，`<allocated_num>` 暂定预留建议 `0016`，严禁占用 SaaS 已占的 `0014`/`0015`）
  - `crates/storage-pg/src/plugin_registry/`（新建：head/desired/artifacts/pins/tasks/replicas/logs/sync_broker）
  - `crates/storage-pg/src/lib.rs`（导出新 Store + 增强 `verify_migrations_present` 核对最低迁移版本）
  - `crates/storage-pg/src/unit_tests.rs` & `crates/storage-pg/tests/plugin_registry.rs`（离线不变量测试 + `#[ignore]` 隔离 Schema 实测）
- **前置依赖**：SaaS Admin Portal（`feature/saas-admin-portal`，已占 `0014`/`0015`）源码可访问、最终迁移序列与最新 schema 确认后串行实施。
- **CI 与验收**：`cargo test -p agistack-storage-pg`、`cargo clippy -p agistack-storage-pg --all-targets -- -D warnings`、隔离测试库 `TEST_DATABASE_URL` 迁移幂等与并发 CAS/外键保护实测。
- **风险与可撤回策略**：expand-only 新表与新模块，不影响 `0001..0013`；直接 revert 即可撤回。

### Phase 2: 控制面持久化与集群任务编排（`PluginManager` 权威后端接入）
- **目标**：在 Cloud PG+S3 模式下，将期望状态（`profile.patch`、`installed-versions`、`trusted_publishers`、`market_indexes`、`compatibility`）、配置密钥逻辑作用域补偿、工作流策略意图与 `PluginTaskQueue` 切换为 PG 权威 + S3 不可变制品库；解决多副本并发首启引导竞争（单一副本执行 bootstrap）。
- **文件范围**：
  - `crates/plugins/src/cluster_backend.rs`（新建 trait 与默认 `LocalFsBackend`）
  - `crates/plugins/src/manager.rs`, `crates/plugins/src/manager_ops.rs`
  - `crates/plugins/src/config/{commit,row_removal,policy_change,secret}.rs`
  - `crates/plugins/src/lifecycle/{first_boot,install,install/parallel,uninstall,toggle,batch,permissions}.rs`
  - `crates/plugins/src/task_queue.rs`（支持可插拔持久化任务后端）
  - `apps/host/src/storage_wiring.rs`, `apps/host/src/cloud_bootstrap/`, `apps/host/src/main.rs`
- **前置依赖**：Phase 1A + Phase 1B + `#253`/`#254`/`#256` 顺序清晰并合入 `main`。
- **CI 与验收**：`make test`、`make wasm`、`make lint`、`make bench`；新增双 `PluginManager` 共享同一测试 PG + S3 的合成签名包集成测试（并发 CAS 409、S3 篡改字节拒绝挂载、崩溃任务租约接管、Desktop/SQLite 回归全绿）。
- **风险与可撤回策略**：保留 `LocalFsBackend` 独立路径与特性开关，问题可快速隔离或 revert。

### Phase 3: 数据面副本同步、按需快进与严格 `/ready` 门禁（`ReplicaSyncWorker`）
- **目标**：实现每副本 `LISTEN agistack_plugin_sync`（仅提示）+ 断线重连全量拉取 + 定期对账 + 心跳自报（`plugin_replica_state`）+ 数据面按需单飞快进（`assets/*`/`modules/*`/`/api/v1/p/{id}/*`）+ **严格 Fail-Closed `/ready` 启动追平门禁（决策 U3）** + `HostNetworkPolicyManager` 跨副本通知 + 强引用保护 S3 GC。
- **文件范围**：
  - `crates/plugins/src/cluster_sync/`（新建：reconciler、heartbeat、single-flight catch-up、pin-aware S3 GC）
  - `crates/api/src/{dynamic_router,client_assets,client_leases,routes_plugins,network_policy,metrics}.rs`
  - `apps/host/src/cloud_bootstrap/` & `apps/host/src/main.rs`
- **前置依赖**：Phase 2。
- **CI 与验收**：双进程真实 `agistack-host`（共享隔离 PG + MinIO，独立临时 `--data-dir`）集成测试：Pod A 安装/升级/启停/改配置/撤权/卸载 -> Pod B 经 `NOTIFY` 自动同步；**显式断开/丢弃 `NOTIFY` 后验证 Pod B 经周期对账追平并核验实际运行版本、摘要、资产与业务路由调用（不止看 `/ready`）**；新空目录 Pod C 追平前 `/ready == 503`，追平后 `200` 且直接调用成功。
- **风险与可撤回策略**：严防对账风暴与死锁（零跨 `.await` 持锁、有界单飞合并）；Prometheus 暴露同步延迟、漏通知追平计数与降级指标。

### Phase 4: API 契约扩展与 Web UI 全局/部分就绪体验
- **目标**：扩展 `InstalledPluginOverviewDto` / `PluginTaskDto` 暴露 `cluster_sync`（保留 PR `#256` 的 `execution` 字段），更新 Web `PluginsPanel`、`PluginTasksTab` 与 `PluginTaskWatch`，准确区分「已提交同步中（k/N 副本）」、「全局已生效」、「部分就绪/降级」与单机模式；消除多副本下 `lost-task` 误报。
- **文件范围**：
  - `crates/api/src/contracts_plugins.rs`, `crates/api/src/routes_plugins.rs`
  - `packages/plugin-contracts/src/generated/*`（由 `make export-ts` 生成）
  - `apps/web/src/components/{PluginsPanel,PluginInstalledTab,PluginOpsTabs,PluginDiagnosticsTab}.tsx`
  - `apps/web/src/host/notifications/pluginTasks.tsx`
  - `apps/web/src/i18n/dictionaries/{en,zh-CN}.ts`
- **前置依赖**：Phase 3（以及 `#256` 对 `InstalledPluginDto` 的合入）。
- **CI 与验收**：`make check-export-ts`、`make test-web`、`make ci-web-bundle`（严格 `< 500 KB` gzip）、`pnpm -r typecheck`；覆盖单机模式隐藏集群徽章与多副本四态渲染的 Vitest 单测。
- **风险与可撤回策略**：DTO 新字段全为 `#[ts(optional)]` + `skip_serializing_if = "Option::is_none"`，严格向后兼容。

### Phase 5: Operator `DeclarativeOnly` 治理模式、强引用备份门禁与 Kind 双副本验收
- **目标**：
  1. 在 `AgiStackCluster.spec.plugins` 增加 `managementMode: Dynamic | DeclarativeOnly`（默认 `Dynamic`，吸收方案 A 为治理策略模式，落实决策 U1）并同步 CRD + `check-k8s-chart.mjs`；
  2. 在 `AgiStackBackup` `backup-exec` 接入 `plugin_artifact_pins` 备份期引用屏障与 `manifest.json` 发布前全量插件引用闭环校验；
  3. 在 `AgiStackRestore` `restore-exec` 中增加恢复后陈旧 `plugin_replica_state` 清理、遗留 `backup_snapshot` 屏障清理与中断 `plugin_tasks` 终结；
  4. 新增独立合成签名插件 Kind 双副本端到端验收脚本（禁止触碰既有日常集群或 `agistack-e2e` 保留环境）；补充运维文档 `docs/kubernetes-operator.md` 与 `docs/recovery.md`。
- **文件范围**：
  - `apps/operator/src/crd/cluster.rs`, `apps/operator/src/builders/deployment.rs`, `apps/operator/src/backup_exec/mod.rs`
  - `charts/agistack-operator/crds/agistackclusters.yaml`（`make generate-crds` 生成）
  - `scripts/check-k8s-chart.mjs`, `scripts/check-k8s-chart.test.mjs`, `scripts/test-k8s-kind-plugins.sh`
  - `docs/kubernetes-operator.md`, `docs/recovery.md`
- **前置依赖**：Phase 4。
- **CI 与验收**：`make test-k8s`（含 `crd_parity`、`helm lint --strict`、`helm template` 全矩阵）、`make ci`，以及独立临时 Kind 集群双副本全场景验收。
- **风险与可撤回策略**：新 CRD 字段全可选且默认 `Dynamic`，不破坏存量 `AgiStackCluster` CR。

---

## 11. 验证与验收矩阵（严格区分本机/Mock 与真实 Kind 证据，补齐漏通知追平实证）

所有测试**严格使用仓库内临时生成的合成 Ed25519 密钥对、合成签名 `.agipkg` 插件（如 `test.echo-v1`、`test.echo-v2` 含 `sandbox_iframe` UI + 版本回显路由 `GET /api/v1/p/test.echo/version`）与隔离测试数据库/临时桶**，不依赖外网在线市场、不触碰真实用户项目、生产凭据或付费云资源。

| 验收场景 | 阶段性自动化证据（本机独立隔离双进程真实 Host + 临时 PG/MinIO） | 独立 Kind + 浏览器 UI 验收证据（上线前门禁） |
| :--- | :--- | :--- |
| **1. 双副本安装与跨 Pod 读取** | 启动 Pod A (`18001`) 与 Pod B (`18002`) 共享隔离 PG+MinIO、独立 `--data-dir`；向 Pod A `POST /install` 合成签名插件 v1 -> 轮询 Pod B `/tasks` 看到 `succeeded` -> 直连 Pod B 验证 `/plugins`、`POST /asset-ticket`、`/assets/*`、`/api/v1/p/test.echo/version` 全返回 `200` 且返回 v1 摘要 | 独立 2 副本 Kind 集群：浏览器经无 sticky Service 登录 `superadmin` -> Plugin Hub 安装合成签名包 v1 -> 观察同步进度 `1/2 -> 2/2 全局生效` -> 端口转发直连 Pod 0 与 Pod 1 分别渲染 `sandbox_iframe` 与调用 `/version` 均 `200 OK` |
| **2. 错过 `NOTIFY` 后的对账追平（硬证据，不得仅看 `/ready`）** | 断开/屏蔽 Pod B 的 `PgListener`（或在 Pod C 尚未启动/重连间隙向 Pod A 连续提交 v1 -> v2 与配置更新）-> 恢复连接后等待周期对账/重连全量同步 -> **必须同时核验 4 项硬证据**：(a) `plugin_replica_state` 中该副本 `applied_revision >= desired_revision` 且 `sync_phase == 'synced'`；(b) 该副本实际运行插件 `version == v2`、`dir_sha256` 与 PG/S3 提交摘要一致且响应头返回 `det-v2-*`；(c) 直连该副本 `/assets/*` 与 `/modules/*` 返回 `200` 且内容哈希匹配 v2；(d) 直连该副本调用 `/api/v1/p/test.echo/version` 正常执行返回 v2 载荷与更新后配置值 | 独立 Kind 集群：在扩容新 Pod C（或模拟网络策略短暂中断单 Pod PG 连接）期间在另一 Pod 提交 v1->v2 升级 -> 等待 Pod C 就绪并对账完成 -> **直连 Pod C（绕过 Service）**核验 `/api/v1/plugins` 运行版本与摘要、加载 `sandbox_iframe` 资产并实际调用插件业务接口返回 v2，严禁仅以 `kubectl wait --for=condition=Ready` 判定通过 |
| **3. 在线升级与离线回滚（强引用保护）** | 向 Pod A 触发 v1->v2 升级 -> 验证旧代次租约/绑定不中断、Pod A/B 均返回 `det-v2-*`；验证 GC 尝试清理时 `previous`（v1）受 PG 外键保护不可删除；触发离线回滚 -> 双进程无外网回归 v1；验证篡改 S3 对象字节被消费副本验签拒绝并报 `degraded` | Kind 浏览器执行 v1->v2 升级与回滚 -> 验证跨 Pod 切换无 `409`/白屏/`lost-task`，回滚后双 Pod 均恢复 v1 且实际接口返回 v1 |
| **4. 新 Pod 严格就绪门禁与重启扩容（决策 U3）** | 杀掉 Pod B 并清空 `--data-dir` 重启；拉起全新空目录 Pod C -> 注入延迟/阻断验证在追平完成前 `/ready` 严格返回 `503`（不提前放行接流）-> 放通后验证 Pod B/C 经 S3 重验签恢复 v2、非密配置与信任发布者，随后 `/ready == 200` 且立即可调用 | `kubectl delete pod` 与 `kubectl scale --replicas=3` -> 验证新 Pod 在追平前不进入 Service Endpoints -> 就绪后直连新 Pod 验证版本、摘要、自定义配置、`sandbox_iframe` 与业务路由全绿 |
| **5. 故障恢复与强引用备份恢复** | 注入 S3 503：在役 Pod 继续服务，新安装 Fail-Closed 返回 `503` 不污损 PG；验证 `plugin_artifact_pins` 存在时 GC 冻结且缺失 S3 引用时备份直接拒绝发布 `manifest.json` | 独立 Kind 执行 `AgiStackBackup` -> 卸载/升级插件制造漂移 -> 执行静默 `AgiStackRestore` -> 恢复 2 副本 `Ready` 后核验双 Pod 自动恢复备份时刻精确版本、摘要、配置与密钥，且无陈旧 `plugin_replica_state` 幽灵行 |
| **6. 权限、`DeclarativeOnly`、签名与隔离不退化** | 验证普通 `member` / 租户 `owner`/`admin` 调用插件管理写接口全返回 `403`；验证 Cloud `accept_risk: true` 被拒绝；验证 `DeclarativeOnly` 模式下即使 `superadmin` 调用运行期安装/修改亦返回 `403`；验证登出吊销跨 Pod `asset-ticket` | Kind 验证 `superadmin` vs 非超管、只读 `DeclarativeOnly` 策略锁定、`#255` 沙箱 iframe 跨 Pod 鉴权与登出失效 |
| **7. Operator 与单机/Desktop 不退化** | `make test`、`make test-desktop`、`make test-k8s`、`make wasm`、`make bench`、`make ci-web-bundle` 全绿，验证 Desktop/SQLite/Headless 零额外 PG/S3 依赖 | 独立临时 Kind 集群执行既有 `scripts/test-k8s-kind.sh` 全部 7 步 100% 通过 |

---

## 12. 决策确认闭环记录（替代原稿待确认项 D1–D5）

| 原决策项 | 最终裁决（用户确认） | 执行状态与门禁 |
| :--- | :--- | :--- |
| **D1 — 总体架构与治理开关** | **已定案**：采用方案 C + 将方案 A 吸收为 `managementMode: Dynamic \| DeclarativeOnly`；正式否决整目录 `data-dir` RWX（方案 B）。 | Phase 1A/1B 按方案 C 推进；`managementMode` 于 Phase 5 落入 Operator CRD。 |
| **D2 — SaaS 门户与 Operator 读数边界** | **已定案**：SaaS 门户作为唯一管理读数与受审操作入口，**不复制独立权威状态库**；PG/Host 为权威底座与同一受控写入链路；`AgiStackCluster.status` 严守基础设施职责，不回写逐插件列表至 etcd；不新增越权或万能凭据。 | 全阶段统一约束。 |
| **D3 — 新 Pod 启动 `/ready` 策略** | **已定案**：**严格 Fail-Closed**，新 Pod 必须完全追平并本地验签激活所有已启用插件后 `/ready` 才返回 `200` 接任务，禁止降级放行未就绪 Pod。 | Phase 3 实现并由漏通知与冷启动硬验收证明。 |
| **D4 — 存量单机部署迁移** | **已定案**：**存量可不处理**（无实际生产实例），不建设历史本地 `--data-dir` 迁移工具；保留 Desktop / Loopback SQLite 零退化。 | Phase 2 简化首启引导实现。 |
| **D5 — 实施排期与扩展范围** | **已定案**：(1) Phase 1 拆分推进：Phase 1A（S3 不可变制品库）已通过 `#259` 合并至 `main`（`afe40ffb5f`）；Phase 1B（PG 迁移）严禁使用 SaaS 已占的 `0014`/`0015`，暂定预留建议 `0016`，待 SaaS 源码可访问、确定顺序与最新 schema 后再改共享迁移；(2) Phase 2–5 按既有计划在 `#256`（已合入）及 `#253`/`#254` 顺序明确后独立串行推进；(3) 配套 Agent 工作区方案（[`RFC 0002`](./0002-cloud-multi-replica-agent-workspace-sync.md)）已获批准切换为 CubeSandbox 原生持久化路线并独立分阶段推进。 | Phase 1A 已合并；Phase 1B–5 按原计划独立等待协调；RFC 0002 独立推进。 |
