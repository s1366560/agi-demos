# RFC 0002: AGI Stack Cloud / Kubernetes 多副本 Agent 工作区持续使用与故障恢复（CubeSandbox 原生持久化方案）

- **状态**: **Accepted**（`v1.0` 架构路线已由用户正式批准：废弃原 `v0.1`/`v0.2` W2 自研 S3 分块同步引擎路线，全面切换为 **CubeSandbox Provider-Native 持久化工作区**；按阶段拆分为独立可逆 PR 推进，每阶段须经 CI 与评审合并后再进入下一阶段）
- **仓库路径**: `docs/rfcs/0002-cloud-multi-replica-agent-workspace-sync.md`
- **关联配套 RFC**: [`0001-cloud-multi-replica-plugin-persistence-and-sync.md`](./0001-cloud-multi-replica-plugin-persistence-and-sync.md)（多副本插件持久化与同步，**严格独立协议、独立演进，不混为一谈**）
- **代码审计基线**: `origin/main` @ `53cf498eaeced6e9c093d05d05e3c0365b102e00`（已含 `#258` `d8d94a803d`、`#259` `afe40ffb5f`、`#256` `53cf498eae`）
- **上游参考基线（已逐一核对源码/文档，严禁将 `master` 文档等同于已安装能力）**: `TencentCloud/CubeSandbox` `master` @ `0313a2b9c4af`（最新 Release `v0.9.1`，`2026-12-23`）：
  - [Using Volumes (`docs/guide/volume.md`)](https://github.com/TencentCloud/CubeSandbox/blob/master/docs/guide/volume.md)
  - [Cubestor Cross-Node Storage (`docs/architecture/cubestor-storage.md`)](https://github.com/TencentCloud/CubeSandbox/blob/master/docs/architecture/cubestor-storage.md)
  - [Snapshot, Rollback & Clone (`docs/guide/snapshot-rollback-clone.md`)](https://github.com/TencentCloud/CubeSandbox/blob/master/docs/guide/snapshot-rollback-clone.md)
  - [JuiceFS Volume Plugin (`examples/volume/juicefs`)](https://github.com/TencentCloud/CubeSandbox/tree/master/examples/volume/juicefs)
  - 辅助核对：`docs/guide/cross-node-snapshot/requirements.md`、`docs/guide/authentication.md`、`docs/guide/volume-plugin.md`、`sdk/go/{volume,snapshot,models,sandbox}.go`
- **适用范围**: `agistack-host --profile cloud`（PostgreSQL + S3/MinIO 多副本模式，默认以 **CubeSandbox** 为持久化工作区运行环境；`DinD` 仅保留为显式本地开发/单机配置，严禁自动降级并误报持久化）。严格保护 Desktop 本地工作区（`agistack.dev-workspace`）与 PC Connector（`agistack.cloud-edge`）外部目录不被隐式迁移或同步。
- **明确非目标**: 不在 AGI Stack 内重复实现分块/扫描/水化/本地缓存/S3 Blob GC 的自研文件同步引擎；不扩大 Kubernetes Operator RBAC 或容器 Linux 特权（保持 `runAsNonRoot: true`、`cap_drop: ["ALL"]`、`allowPrivilegeEscalation: false`）；不自动降级到 DinD 并假称持久化；不隐式迁移 Desktop/PC Connector 目录或处理明文凭据；不与插件同步（RFC 0001）混用协议或抢占 SaaS 迁移槽位 `0014`/`0015`。

---

## 修订记录（Revision History）

| 版本 | 日期 | 基线 / 来源 | 修订摘要 |
| :--- | :--- | :--- | :--- |
| `v0.1`（已替代） | 2026-12-23 | `origin/main` @ `7a118201b8` | 初版 Draft，提出策略 W2（AGI Stack 自研 S3 16 MiB 分块 + 扫描 + 水化 + 本地 LRU 缓存 + S3 GC 同步引擎）。 |
| `v0.2`（已替代） | 2026-12-23 | PR `#258` Codex Review (`5027581593` / `5027581598`) | 对原 W2 Draft 补充作用域隔离与墓碑/代次围栏不变量，保持 `Draft (Pending Review)`。 |
| `v1.0`（**Accepted — 架构切换**） | 2026-12-23 | 用户正式批准；`origin/main` @ `53cf498eae`；CubeSandbox `master` @ `0313a2b9` / `v0.9.1` | **正式替代原 W2 自研同步路线**，改为 **CubeSandbox Provider-Native 持久化工作区**：(1) 逐项核对上游 CubeSandbox 文档/SDK 与当前 AGI Stack 仓库实装能力缺口，严禁将 `master` 文档等同于已部署能力；(2) 普通 Agent 工作区优先评估持久 Volume + `juicefs` 驱动；(3) 严格分离 **VM 快照** 与 **外置 Volume** 的版本/备份/回滚语义，明确未确认远端持久化完成前不得报「已保存」；(4) 如实披露上游 Volume 级版本恢复与 `juicefs` 直读缺口，仅引入必要存储原生能力，不预造并行同步链路；(5) 复用 `sandbox-provider` 与 PG 设计最小业务权威状态、单写者围栏（含防旧沙箱残存双写围栏）与资源生命周期，锁定 Cloud 持久模式默认 CubeSandbox、严禁自动降级 DinD；(6) 明确与 RFC 0001 独立边界、分阶段 PR 文件/依赖矩阵及实测/Mock/Mac 未验证验收分类。 |
| `v1.1`（评审加固） | 2026-12-23 | PR `#261` Codex Review (`6475169655`, comments `5029289071` & `5029289079`) | 修复两项架构与分布式一致性发现：(1) **P1 — 严格遵守 Zero-Privilege Host 5 项平台职责不变量（`AGENTS.md`）**：明确将 Stage 5 的工作区状态/配额/版本/管理路由与 `ts-rs` 契约全部归属作用域插件（`plugins/agistack.cloud-sandbox/` 动态挂载 `/api/v1/p/agistack.cloud-sandbox/*` 或独立作用域工作区插件），`crates/api/` 零新增业务路由、仅保留鉴权动态分发；(2) **P2 — 补齐 `POST /sandboxes` 创建中断的持久化意图与对账围栏**：在 `agent_workspaces` 增加 `pending_create_intent_id`/`pending_create_lease_epoch`/`pending_create_started_at_ms`，调用 `POST /sandboxes` 前落盘创建意图并注入关联 `metadata`，接管或删卷前（含遇 `409 VolumeInUse`）必须调用 Cube 原生 `GET /sandboxes`（覆盖 `running`/`paused`/`unknown` 创建中状态）扫描并 `DELETE` 所有未落库孤儿或过时代次挂载，确认清空前 Fail-Closed 禁止新建第二个读写挂载，并纳入 `WS-V2` 验收。 |
| `v1.2`（复审加固） | 2026-12-23 | PR `#261` Codex Re-Review (`6475478721`, comment `5029538636`) | 修复 P2 `delayed-create-after-empty-list` 竞态：明确**严禁将空的 `GET /sandboxes` 列表或本地时间窗口视为在途 `POST /sandboxes` 已终结的证明**（客户端短超时与 `metadata` 标签均不能阻止延迟请求在服务端完成并产生第二个读写挂载）；规定自动清理未决创建意图必须严格满足**(a) Provider 确认终态/取消结果**（发现并确认 `DELETE` 或确认拒绝/取消）或**(b) Provider 侧强制围栏**（代理/网关或未来 CubeSandbox 原生按卷 epoch/独占挂载拒绝过期建箱），否则在标准 CubeSandbox `v0.9.1` 遇空列表时严格保持 Fail-Closed `reconciling`（`409 WORKSPACE_RECONCILING`），持续轮询捕获并删除迟到沙箱，仅在管理员核查 CubeAPI/CubeMaster 无在途建箱后通过显式审计恢复命令方可人工解除；同步在 `WS-V2` 增加 `delayed-create-after-empty-list` 验收子项。 |

---

## 1. 架构切换背景与策略重评（为何替代原 W2）

原 `v0.1`/`v0.2` 提出的策略 W2 在 AGI Stack Host 内自建了一整套类 Git/对象存储的「分块切分 -> 扫描守卫 -> S3 条件上传 -> 树清单 -> 本地安全 LRU 缓存 -> 沙箱水化 -> 三阶段 S3 GC」文件同步引擎。结合项目已深度集成 `TencentCloud/CubeSandbox` 作为 Cloud 默认 MicroVM 沙箱底座的现状，重新评估后发现：

1. **避免重复造轮子与高维护成本**：CubeSandbox 原生已提供 CSI 风格的 Control Plane / Data Plane 持久 Volume 架构（`CubeAPI` + `CubeMaster` 引用计数 + `Cubelet` 节点级挂载 + `virtiofs` 进 MicroVM）以及 `juicefs`（全 POSIX + 对象存储数据 + 分布式元数据引擎）和 `cubestor`（本地 XFS 热路径 + 后台增量同步共享 JuiceFS 基线）两大原生持久层，直接解决跨 Pod、跨节点、沙箱销毁重建后的工作区持续使用问题。
2. **彻底消除水化/扫描窗口与工具延迟**：使用 CubeSandbox 持久 Volume（`juicefs`）后，MicroVM 挂载即见工作区文件，无需每次跨 Pod 切换都整树拉取分块水化或回合结束全目录扫描上传，也无需在 Host Pod `emptyDir` 维护额外的 Blob LRU 缓存和自研 S3 Blob GC。
3. **更清晰的控制面与数据面职责边界**：
   - **CubeSandbox（数据面）**：负责 MicroVM 运行、持久 Volume 挂载/卸载、`juicefs`/`cubestor` 远端持久化与原生 VM 快照/暂停/恢复/回滚；
   - **AGI Stack Host + PostgreSQL（业务权威控制面）**：只管最小业务权威状态——工作区身份、租户/项目绑定、访问鉴权、任务/持久化状态机、单写者围栏租约、分离的版本引用与资源生命周期；
   - **SaaS 门户 / Operator（治理与基础设施）**：管理配额、全局状态观测、集群声明式配置与备份恢复编排。

### 1.1 修订后的核心决策对比

| 维度 | 原 W2（已废弃：AGI Stack 自研 S3 分块同步） | **新方案 W-Native（已批准：CubeSandbox 原生持久化）** |
| :--- | :--- | :--- |
| **数据面实现** | Host 自建扫描器、16 MiB 分块、清单、LRU 缓存、水化器、S3 Blob GC | **零自研同步引擎**：直接复用 CubeSandbox 持久 Volume（优先 `juicefs`）与原生 `virtiofs` 挂载 |
| **跨 Pod 切换成本** | 每次换 Pod 需拉取缺失分块并水化整树 | **秒级挂载/复连**：同一 `volumeID` 由目标节点 Cubelet 复用或挂载，数据零搬运 |
| **POSIX / `git` / `SQLite` 语义** | 水化后本地 POSIX，但提交前未落远端且受扫描规则约束 | `juicefs` 原生提供全 POSIX（实测 `git init+commit` 1.4s、`SQLite` 可用、目录列举 39ms），凭据留在宿主机不进沙箱 |
| **VM 快照 vs 工作区文件** | 全部绑定到自研 S3 树清单 | **语义显式解耦**：VM 快照管内存+rootfs，外置 Volume 独立持久化（不随 VM 回滚），避免误导用户 |
| **DinD 角色** | 允许与 CubeSandbox 混合降级 | **Cloud 持久模式锁定 CubeSandbox 默认且 Fail-Closed**；DinD 仅保留为显式本地开发/单机模式，绝不自动降级并误报持久化 |
| **权限与安全面** | 无 Operator RBAC 扩张，但需处理 Host 侧缓存与跨租户去重风险 | **同样零 Operator RBAC 扩张、零容器特权扩张**；Host 作为 CubeAPI 唯一受控代理，补齐 CubeSandbox 自身缺失的多租户属主隔离 |

---

## 2. 上游 CubeSandbox 能力与当前 AGI Stack 代码实装差距核对

> **硬原则（防文档幻觉）**：上游 `TencentCloud/CubeSandbox` `master` 文档代表上游最新演进能力，**绝不等同于目标集群已安装版本，更不等同于当前 AGI Stack 代码已接入能力**。每一项能力都必须在接入时声明最低 CubeSandbox 平台版本并在启动/探测阶段 Fail-Closed 校验。

### 2.1 上游官方能力与版本门槛核对（`master` @ `0313a2b9` / Release `v0.9.1`）

| 能力域 | 上游 REST 端点 / 驱动契约 | 最低 CubeSandbox 平台版本 | 上游关键行为与约束（已核对文档与 Go SDK 源码） |
| :--- | :--- | :--- | :--- |
| **基础持久 Volume CRUD 与建箱挂载** | `POST /volumes`、`GET /volumes`、`GET /volumes/{id}`、`DELETE /volumes/{id}`、`POST /sandboxes`（请求体 `volumeMounts: [{name, path, readOnly}]`） | **>= 0.6.0**（CubeAPI + CubeMaster + Cubelet 全部升级） | `name`/`volumeID` 匹配 `^[a-zA-Z0-9_-]{1,128}$`；`GET /volumes` 不返回 `token`；`DELETE /volumes/{id}` 在任意沙箱挂载中（`refcount != 0`）返回 **`409`** 拒绝删除；读写/只读是**每次挂载属性（per-attachment）**，非全局只读快照；同沙箱不可重复挂载同一 Volume。 |
| **动态每卷参数绑定 `private_data`** | `POST /v2/volumes`（可选 `private_data <= 1024B` UTF-8 BMP） | **>= 0.8.0**（CubeAPI + 全部 CubeMaster + Cubelet；绝不回退 `/volumes`） | 主要用于 `s3` 插件按卷指定 `bucket`/`prefix`/`cred_ref`（严禁传明文密钥）；**实查 `examples/volume/juicefs/cube-volume-juicefs.sh:377`：`juicefs` 驱动忽略 `--private-data`，目录严格按 `volumes/<volume_id>/` 派生**。 |
| **运行中沙箱热挂载 Volume** | `POST /sandboxes/{id}/volumes`（`{volumeID, path, readOnly}`） | **>= 0.9.0**（需 `HotplugVirtioFs` 支持） | 仅支持运行中沙箱（暂停态返回 `409`）；幂等重发同参数成功、不同路径/模式返回 `409`；**无运行期卸载（No Detach）**——一旦热挂载直到沙箱销毁才解挂，且会导致既有 VM 快照回滚失败（`409 snapshot_rollback_volume_mounts_changed`）。 |
| **无沙箱直读 Volume 内容** | `POST /volumes/{id}/content-url` | **>= 0.9.0** + 插件实现 `Presign` Hook | 返回 15 分钟只读预签名 URL（单 Key 或单前缀列表）。**实查 `cube-volume-juicefs.sh:386`：`juicefs` 插件仅实现 `create`/`destroy`/`attach`/`detach`，未实现 `presign`**，调用返回 `500`/`501`；目前仅 `s3` 插件内置支持。 |
| **JuiceFS Volume 驱动（`driver="juicefs"`）** | 控制面 `mkdir`/`juicefs rmr`（Helm 用独立非特权 controller Pod）；数据面 `juicefs mount --subdir volumes/<id>`、`juicefs umount --flush` | 同基础 Volume（>= 0.6.0），`--flush` 需 `juicefs >= 1.4.0`；已内置于上游 one-click 与 Helm | 全 POSIX（`git`、`SQLite`、文件锁、目录列举）；每卷以 `--subdir` 隔离，沙箱看不到根目录也无对象存储凭据；默认**关闭文件时同步上传对象存储**；若配 `MOUNT_OPTS='--writeback'` 虽提升小文件写 5x，但数据滞留节点 `CACHE_DIR` 直到异步上传或卸载 `--flush`（节点缓存盘丢失会丢数据）；删除进 JuiceFS Trash（`--trash-days` 默认 1 天）。 |
| **S3 Volume 驱动（`driver="s3"`）** | 内置默认插件（静态 Go + `s3fs`） | >= 0.6.0（动态 `cred_ref` >= 0.8.0，`Presign` >= 0.9.0） | 适合一次写入/多次读取的数据集、交付物与多租户自定义桶；**不适合普通代码 Agent 工作区**（实测 `SQLite` 写入直接失败，`git init+commit` 12.4s vs `juicefs` 1.4s，200 小文件 31.6s vs `juicefs` 6.6s）。 |
| **VM 快照 / 回滚 / 克隆 / Fork** | `POST /sandboxes/{id}/snapshots`（`name`, `ttlSeconds`, `mode: full\|fs-only`）、`GET /snapshots`、`DELETE /snapshots/{id}`、`POST /sandboxes/{id}/rollback`、`POST /sandboxes/{id}/fork` | >= 0.2.0（`ttlSeconds`/`fs-only`/`remoteStatus` 需对应新版本 CubeAPI/CubeMaster/Shim） | **跨节点 Resume / FromSnap 必须使用共享 VM 后端 `--backend cubestor` 或 `--backend jfs`**（`xfs` 仅限源节点；`CubeS3lvol`/`backend=s3` 已在上游 `v1.0.0` 移除）且满足 CPU/内核兼容及 **`remoteStatus == "ready"` / `pauseRemoteStatus == "ready"`**。 |
| **多租户鉴权边界** | `CUBE_API_KEY`（单密钥）或 `AUTH_CALLBACK_URL`（透传头认证） | 全版本 | **关键安全边界（已核对 `docs/guide/authentication.md`）**：CubeSandbox Volume **无内置 owner 字段**；`AUTH_CALLBACK_URL` **只转发 HTTP 头不转发 JSON 请求体**，无法校验 `POST /sandboxes` 的 `volumeMounts`、`POST /v2/volumes` 的 `private_data`，也无法按租户过滤 `GET /volumes`。上游文档明确建议由业务后端代理并网络隔离 CubeMaster/CubeAPI。 |

### 2.2 当前 AGI Stack 代码实装能力与缺口审计（`origin/main` @ `53cf498eae`）

| 组件 / 文件 | 当前真实实装状态 | 面向 CubeSandbox 持久化工作区的实际缺口 |
| :--- | :--- | :--- |
| [`crates/sandbox-provider/src/provider.rs`](../../crates/sandbox-provider/src/provider.rs) | 定义 `CloudSandboxProvider` SPI：`health_check`, `create_sandbox`, `get_sandbox`, `pause_sandbox`, `resume_sandbox`, `destroy_sandbox`, `list_sandboxes`, `exec`, `fs_op`；`SandboxCreateSpec` 仅含 `tenant_id`, `session_id`, `template_id`, `timeout_secs`, `allow_internet_access`, `workdir`, `env_vars`, `metadata` | **无** Volume 生命周期接口、`volumeMounts` 挂载描述、VM 快照/回滚接口、远端持久化状态（`remote_status`/`pause_remote_status`）字段、也无 `supports_volumes`/`supports_volume_content_read` 细分能力声明。 |
| [`crates/sandbox-provider/src/cubesandbox.rs`](../../crates/sandbox-provider/src/cubesandbox.rs) 与 [`cubesandbox_config.rs`](../../crates/sandbox-provider/src/cubesandbox_config.rs) | 已对接 `/sandboxes`（不含 `volumeMounts`）、`/sandboxes/{id}`（仅解析 `sandboxID/templateID/state/metadata`）、`/pause`、`/resume`、`DELETE /sandboxes/{id}` 及 `envd` `/health`/`/files`/`/filesystem.Filesystem/*`/`/process.Process/Start` | (1) 未对接任何 `/volumes`、`/v2/volumes`、`/sandboxes/{id}/volumes`、`/snapshots`、`/rollback` 端点；(2) **`capabilities()` 硬编码声明 `supports_snapshots: true` 但实际未实现任何快照方法**（须修正为真实能力探测/实现一致）；(3) `instances`（含 `envdAccessToken`）纯内存驻留于单 Pod，`get_sandbox()` 返回 `access_token: None` 导致跨 Pod `exec`/`fs_op`/`resume` 直接报 `NotFound`。 |
| [`crates/sandbox-provider/src/session_manager.rs`](../../crates/sandbox-provider/src/session_manager.rs) 与 [`session_fallback.rs`](../../crates/sandbox-provider/src/session_fallback.rs) | 内存中 `leases: RwLock<HashMap<(tenant_id, session_id), SessionSandboxLease>>`；**默认配置 `fallback_provider: Some("docker")`, `fallback_enabled: true`**，主 Provider 不可用时熔断自动降级到 Docker | (1) 租约与会话绑定纯单 Pod RAM，无跨 Pod 持久协调；(2) **静默降级风险**：当 CubeSandbox 不可用时若未显式关闭 `fallback_enabled`，会自动切到单 Pod 临时 Docker 容器并继续执行，违背「不自动降级并误报持久化」硬红线。 |
| [`plugins/agistack.cloud-sandbox/`](../../plugins/agistack.cloud-sandbox/agistack-plugin.toml) 与 [`profiles/cloud.yaml`](../../profiles/cloud.yaml) | `agistack-plugin.toml:147-149` 与 `backend/src/config.rs:19-24` 默认 `active_provider = "cubesandbox"` 但 **`fallback_provider = "docker"`, `fallback_enabled = true`**；`profiles/cloud.yaml:24` 仍写 `sandbox.mode: docker`；`plugin.rs:265-270` 的 `on_dispose_async` 在关闭时无条件调用 `destroy_all_sandboxes()`；`routes.rs` `POST /configure` 允许将 `fallback_enabled` 重开为 `true` | (1) 需在 Cloud 持久模式下锁定 `fallback_enabled = false` 并拒绝启用 `docker` 自动降级；(2) Pod 优雅退出不得在未排空/未确认远端持久化前粗暴丢弃工作状态，且销毁沙箱时须严格保持持久 Volume 不被误删。 |
| [`apps/operator/src/crd/cluster.rs`](../../apps/operator/src/crd/cluster.rs) 与 [`builders/deployment.rs`](../../apps/operator/src/builders/deployment.rs) | `AgiStackCluster.spec.sandbox.mode` **已默认 `CubeSandbox`**，并在 `deployment.rs:414-449` 注入 `AGISTACK_SANDBOX_ACTIVE_PROVIDER=cubesandbox` + `AGISTACK_SANDBOX_FALLBACK_ENABLED=false`；`SandboxMode::DinD` 为显式可选并挂载 `dind-storage` `emptyDir` | 已有良好的默认基础，后续按需补充声明式 Volume 驱动/持久策略配置项（如 `defaultVolumeDriver: juicefs`、`requireDurableWorkspace: true`）与状态观测，**不新增 Operator RBAC 或容器特权**。 |
| [`plugins/agistack.tools-workspace/`](../../plugins/agistack.tools-workspace/backend/src/plugin.rs) 及关联工具插件 | `remote_fs_enabled` 时仅 `read/write/edit/list/glob/grep` 走 `sandbox_fs`；`patch`/`worktree`/`skills-rules`/`lsp`/`deliverables` 仍读 Host Pod `--workspace` (`emptyDir`) | 必须在后续阶段将剩余工作区工具收敛至同一 CubeSandbox `/workspace` 视图，消除单 Pod 内沙箱与 Host `emptyDir` 的文件割裂。 |
| **本地 / macOS 环境现实** | 仓库未内置或固定特定版本的 CubeSandbox 服务端镜像；macOS 无法原生运行 Linux KVM + `/dev/fuse` + Cubelet + JuiceFS | 本机可完整验证 HTTP 线协议（回环 Mock CubeAPI + `envd`）、版本降级/报错 Fail-Closed、PG 租约与状态机；**真实 Linux KVM CubeSandbox + JuiceFS 集群 E2E 在 macOS 上无法实测，必须明确标注「未在 macOS 实测，需 Linux KVM 集群验收」**。 |

---

## 3. 核心语义设计：持久 Volume（JuiceFS）、VM 快照分离与持久化诚实汇报

### 3.1 普通 Agent 工作区驱动选型：优先持久 Volume + JuiceFS

对于 Cloud 普通 Agent 工作区（代码编辑、命令执行、`git`、测试、包构建、轻量 `SQLite`）：

1. **首选驱动：`juicefs` 持久 Volume**
   - **理由**：完整 POSIX 语义 + 跨节点实时可见 + 数据落对象存储（S3/COS/MinIO）+ 元数据落高可用 PG/Redis/TiKV + 凭据全留宿主机；相比 `s3` (`s3fs`) 在小文件写入、`git` 与 `SQLite` 上具备数量级优势且无功能缺失。
   - **大依赖目录建议**：遵循上游 `examples/volume/juicefs/README.md` 性能建议，超高频/海量小文件依赖目录（如 `node_modules`、`.venv`、`target`）可按需置于沙箱本地临时盘或缓存卷（通过环境变量如 `CARGO_TARGET_DIR=/tmp/cargo-target`、`PIP_CACHE_DIR=/tmp/pip-cache` 引导），避免放大 FUSE/元数据延迟，同时用户代码与交付物全部稳固留在挂载于 `/workspace` 的 `juicefs` 持久 Volume。
   - **挂载参数硬约束**：
     - **默认禁止非安全 `--writeback`**：Cloud 持久工作区默认要求 Cubelet 挂载 `juicefs` 时**不开启 `--writeback`**（文件 `close()` 即同步上传对象存储，节点缓存盘损坏不丢已关闭文件）；
     - 若某集群运维显式启用 `--writeback` 以换取极速小文件写入，AGI Stack 必须在配置中显式标注 `volume_writeback_mode = async_buffered`：**在执行完 `fsync` 并在沙箱退出触发 `juicefs umount --flush` 确认前，绝不得上报 `persistence_status = durable_confirmed`**（只能报 `buffered_pending_flush`）。
2. **其他驱动定位（不作为默认代码工作区）**
   - **`s3` (`s3fs`)**：仅推荐用于只读/写一次大数据集、模型权重、归档产物卷或需 `POST /volumes/{id}/content-url` 预签名直读的独立数据卷；
   - **`nfs`**：仅限已有企业级 NAS 的集群按需显式配置；
   - **`cubestor`**：是 **CubeSandbox VM 根盘+内存的跨节点快照/暂停存储层**，**不是 Volume Plugin**；推荐与 `juicefs` 持久 Volume 组合使用——**`juicefs` Volume 持久化 `/workspace` 业务文件，`cubestor` 加速可选的 VM 热暂停/跨节点恢复（进程与运行环境状态）**。

### 3.2 严格分离：VM 快照 vs 外置 Volume 的版本与备份语义

**严禁将 CubeSandbox VM 快照包装或误导为「工作区文件版本快照」**。两者在数据对象、回滚行为与约束上必须彻底拆开：

| 对比维度 | **VM 快照（`vm_snapshot_ref`）** | **外置持久 Volume（`cube_volume_id` + `volume_version_ref`）** |
| :--- | :--- | :--- |
| **捕获范围** | MicroVM 内存（`mode="full"`）+ 根文件系统（系统包、工具链、`/tmp`、运行进程）；仅记录外置 Volume 的 `(volumeID, path, readOnly)` 引用元数据 | 工作区业务文件树（挂载在 `/workspace` 下的持久 `juicefs` 数据） |
| **执行 `POST /sandboxes/{id}/rollback` 时** | 将 MicroVM 内存与 rootfs 原地回滚至快照点 | **外置 Volume 文件绝对不会回滚！** 文件仍停留在最新写入状态；若快照后热挂载过新 Volume，回滚直接失败（`409 snapshot_rollback_volume_mounts_changed`） |
| **`mode="fs-only"` 快照限制** | 仅捕获 rootfs | **若沙箱挂载了可写 Plugin Volume，上游直接拒绝并返回 `409 snapshot_filesystem_only_shared_volume_unsupported`** |
| **执行 `clone` / `fork` / `FromSnap` 时** | 派生新 MicroVM 内存与 rootfs 副本 | **共享同一外置 Volume**！除非以 `readOnly: true` 挂载或新建独立 Volume，否则多沙箱会并发写同一目录（必须由 AGI Stack 单写者租约拦阻） |
| **跨节点持久化确认条件** | 必须使用共享后端（`cubestor`/`jfs`）且轮询 **`remoteStatus == "ready"`**（暂停包须 **`pauseRemoteStatus == "ready"`**）；`xfs` 仅源节点本地可用 | `juicefs` 非 `--writeback` 下文件关闭即落远端对象存储 + 元数据引擎；`--writeback` 下须经卸载 `--flush` 确认 |
| **面向用户的明确文案/契约** | 标注为「运行环境检查点（仅 VM 内存与系统盘，不含外置工作区文件回滚）」 | 标注为「持久化工作区存储（跨 Pod/重建留存）」；文件级版本回溯仅通过明确支持的存储/工作区原生机制提供 |

### 3.3 版本恢复能力缺口如实披露与存储原生演进策略

**如实核对后的上游缺口**：
1. **CubeSandbox 无 Volume 级版本快照/回滚 REST API**：截至上游 `v0.9.1` / `master @ 0313a2b9`，Volume Plugin 协议仅含 `create`/`destroy`/`attach`/`detach`（及可选 `presign`），不提供「把 `volumeID` 回滚到 10 分钟前」的 API。
2. **`juicefs` Volume 插件无 `presign` 能力**：`POST /volumes/{id}/content-url` 对 `juicefs` 返回 `500`/`501`，因此无活跃沙箱时无法通过预签名 URL 直接读取 JuiceFS 工作区文件（须按需复用/短启只读沙箱经 `envd` 读取，或等待上游补齐只读访问接口）。

**应对原则（绝不预先另造同步链路）**：
- **不为了弥补 Volume 快照缺口而在 AGI Stack 内部重新开发自研分块/扫描/水化同步引擎**；
- 仅引入必要的**存储原生与工作区原生能力**，并明确区分不同恢复粒度：
  1. **代码/文档级逻辑版本恢复（工作区原生）**：对 Git 工作区利用真实 POSIX JuiceFS 卷内原生 `git commit`/`tag`/`ref` 实现精确版本回溯，AGI Stack 在 PG `workspace_volume_versions` 中记录逻辑版本引用（`kind = 'git_commit'`, `ref_value = <sha>`），与 `vm_snapshot_ref` 严格隔离；
  2. **误删与集群级灾备恢复（存储原生）**：依赖 JuiceFS Trash（`--trash-days >= 1`）、JuiceFS 元数据引擎定时备份（托管 PG/Redis PITR 或 `juicefs dump`）、底层对象存储桶版本控制（S3 Versioning）以及 Operator `AgiStackBackup` 备份 AGI Stack PG 业务元数据（与集群 DR 手册协同）；
  3. **未来存储原生 Volume 快照/克隆（按需扩展槽位）**：若未来上游 CubeSandbox 或集群 JuiceFS Controller 原生暴露基于 `juicefs clone`（元数据级 CoW 目录克隆）的只读快照/克隆能力，AGI Stack 仅通过 `CloudSandboxProvider` 可选扩展接口接入，并在 PG `workspace_volume_versions` 中记录 `kind = 'storage_native_clone'`，无需重写控制面。

### 3.4 远端持久化状态诚实汇报不变量（Fail-Closed）

**铁律：未确认远端持久化完成前，严禁向 API/UI 或日志汇报 `saved` / `durable_confirmed`。**

| 场景 | 未确认态（上报给用户/调用方） | 确认条件（满足后才允许切换为 `durable_confirmed`） | 失败/不支持时行为 |
| :--- | :--- | :--- | :--- |
| **JuiceFS Volume 写入（默认非 `--writeback`）** | `writing` | 文件写工具返回成功且 `fsync`/关闭完成（若启用 `--writeback`，则只能报 `buffered_pending_flush`，直至沙箱卸载 `juicefs umount --flush` 确认） | I/O 或挂载错误立即返回 `error` / `interrupted`，不报已保存 |
| **VM 暂停（跨节点就绪）** | `pausing_uploading`（仅源节点本地可用） | 轮询 `GET /sandboxes/{id}` 确认 `state == "paused"` 且 **`pauseRemoteStatus == "ready"`** | `pauseRemoteStatus == "failed"` 或超时 -> 报 `remote_sync_failed`；`backend == "xfs"`（空状态）-> 显式报 `node_local_only` |
| **VM 快照（跨节点就绪）** | `snapshotting_uploading` | 轮询 `GET /snapshots?name=<snapshot_id>` 确认 **`remoteStatus == "ready"`** | `remoteStatus == "failed"` 或空状态 -> 严禁标记跨节点可恢复 |
| **Cloud 持久模式遇 CubeSandbox 故障** | `provider_unavailable`（HTTP `503`） | CubeSandbox 恢复健康且重新通过探测 | **严禁静默降级至 DinD/Docker** 并返回 `saved` |
| **显式本地开发 DinD 模式** | `ephemeral_local_dev` | 永不上报 `durable_confirmed`（明确标记单机非持久） | 任何要求 `require_durable = true` 的工作区请求直接返回 `409 WORKSPACE_DURABILITY_UNAVAILABLE` |

---

## 4. 控制面与数据面职责边界及核心架构

### 4.1 三方职责严格分层（与 SaaS 门户、Operator 零越权协同）

| 层级 / 组件 | 权威职责 | 明确禁止行为 |
| :--- | :--- | :--- |
| **CubeSandbox（数据面）** | MicroVM 生命周期、持久 Volume（优先 `juicefs`）创建/挂载/卸载/销毁、`virtiofs` 挂载至 `/workspace`、JuiceFS 对象存储+元数据持久化、原生 VM 暂停/恢复/快照/回滚与 `remoteStatus` 汇报 | 不承担多租户业务 ACL（CubeSandbox 无原生 Volume owner 字段）；不对终端用户直接暴露 CubeAPI 或 `CUBE_API_KEY` |
| **AGI Stack Host + PostgreSQL（业务权威控制面）** | 工作区身份与租户/项目绑定、实时访问授权（PG `memberships` + Workspace ACL）、任务与持久化状态机、单写者围栏租约（`workspace_leases`）、分离的版本引用账本（`vm_snapshot_refs` vs `volume_version_refs`）、沙箱防双写围栏与资源生命周期/孤儿对账；`envdAccessToken` 仅加密存 PG `plugin_encrypted_secrets` | 不在 Host 内自建文件同步/分块/水化引擎；不信任客户端传入的原始 `volumeID`；不在未围栏旧读写沙箱前挂起第二个读写沙箱；不在 `DELETE /volumes/{id}` 确认前删掉 PG 资源追踪行 |
| **SaaS 门户（治理与读数入口）** | 唯一平台级管理读数与配额治理入口：聚合查看各集群/租户工作区数量、驱动类型、持久化状态、异常/孤儿卷与配额占用；经 Host 受控 API 调整配额或触发受审清理 | 不复制第二份权威工作区状态库；不直连 CubeMaster/CubeAPI 绕过 Host 审计；不新增越权或万能凭据 |
| **Kubernetes Operator（基础设施）** | 管理 `AgiStackCluster.spec.sandbox`（默认 `mode: CubeSandbox` + `AGISTACK_SANDBOX_FALLBACK_ENABLED=false`；显式 dev 才启用 `mode: DinD`）、`NetworkPolicy`（仅放行至 CubeAPI/CubeProxy/PG/S3 必要出站）、`AgiStackBackup`/`AgiStackRestore` PG 业务状态备份与集群 DR 编排 | 不扩大 Operator RBAC（无 PVC/PV 扩张、无宿主特权扩张）；不在 `AgiStackCluster.status` 堆砌逐工作区明细 |

### 4.2 整体架构图

```mermaid
flowchart TB
    subgraph Clients["客户端与治理入口"]
        Web["Web SPA (会话 / 文件操作 / 持久化状态展示)"]
        SaaS["SaaS 管理门户 (配额治理 / 状态读数 / 受审操作)"]
        PC["Desktop / PC Connector (本机目录主权，严禁隐式迁移)"]
    end

    subgraph K8s["Kubernetes 无状态多副本 Host 集群"]
        SVC["ClusterIP Service / Ingress (无 Sticky Session)"]
        PodA["Host Pod A (agistack.cloud-sandbox + WorkspaceCoordinator)"]
        PodB["Host Pod B (agistack.cloud-sandbox + WorkspaceCoordinator)"]
        Op["agistack-operator (默认 mode=CubeSandbox, fallback=false; 零 RBAC 扩张)"]
    end

    subgraph ControlPlane["AGI Stack 业务权威控制面 (PostgreSQL)"]
        PG["PostgreSQL (agent_workspaces / workspace_leases / workspace_vm_snapshots / workspace_volume_versions / workspace_volume_gc_queue)"]
        Vault["PG plugin_encrypted_secrets (AES-256-GCM 加密存 envdAccessToken 与 CUBE_API_KEY)"]
    end

    subgraph DataPlane["CubeSandbox 数据面 (外部集群服务，网络隔离)"]
        CubeAPI["CubeAPI / CubeMaster (Volume CRUD + RefCount + VM Snapshot/Pause + remoteStatus)"]
        Node1["Cubelet Node 1 (MicroVM A + virtiofs /workspace)"]
        Node2["Cubelet Node 2 (MicroVM B + virtiofs /workspace)"]
        JFS["JuiceFS Volume 后端 (对象存储数据 + 高可用元数据引擎，默认非 writeback)"]
        CubeStor["Cubestor 共享层 (可选：加速跨节点 VM Pause/Snapshot)"]
    end

    Web --> SVC
    SaaS -->|"受控 Host API / 读模型"| SVC
    PC -.->|"反向 WS 隧道就地执行，绝不隐式上云"| SVC
    SVC --> PodA
    SVC --> PodB
    Op -.->|"声明式 env / NetworkPolicy / PG Backup"| PodA
    Op -.->|"声明式 env / NetworkPolicy / PG Backup"| PodB

    PodA <-->|"ACL / 单写者租约 / 生命周期 / 版本引用"| PG
    PodB <-->|"ACL / 单写者租约 / 接管围栏 / 版本引用"| PG
    PodA <--> Vault
    PodB <--> Vault

    PodA <-->|"CubeAPI REST + envd (受控代理)"| CubeAPI
    PodB <-->|"CubeAPI REST + envd (受控代理)"| CubeAPI
    CubeAPI --> Node1
    CubeAPI --> Node2
    Node1 <-->|"juicefs mount --subdir volumes/<id>"| JFS
    Node2 <-->|"juicefs mount --subdir volumes/<id>"| JFS
    Node1 -.->|"cubestorcli sync (remoteStatus=ready)"| CubeStor
    Node2 -.->|"on-demand prepare"| CubeStor
```

### 4.3 时序 1：跨 Pod 交替执行与沙箱销毁重建（同一持久 Volume 无缝接力）

```mermaid
sequenceDiagram
    participant U as 用户 / Web SPA
    participant A as Host Pod A
    participant PG as PostgreSQL (权威状态 + 单写者租约 + 加密金库)
    participant C as CubeAPI / CubeMaster
    participant N1 as Cubelet Node 1 (MicroVM A)
    participant N2 as Cubelet Node 2 (MicroVM B)
    participant J as JuiceFS (volumes/<cube_volume_id>)
    participant B as Host Pod B

    Note over U,J: Turn 1 命中 Pod A：创建工作区并绑定 JuiceFS 持久 Volume
    U->>A: 启动会话 Turn 1 (workspace W)
    A->>PG: 校验 (tenant,project,user,W) ACL + 抢占 workspace_leases (epoch=E1)
    A->>PG: 登记 cube_volume_id = ws-<thash>-<uuid> (lifecycle=provisioning)
    A->>C: POST /volumes {name: cube_volume_id, driver: "juicefs"}
    C->>J: Control Plane mkdir volumes/<cube_volume_id>
    C-->>A: 201 {volumeID}
    A->>PG: 更新 lifecycle=ready
    A->>PG: TX-Intent：落盘 pending_create_intent_id=I1 (epoch=E1)
    A->>C: POST /sandboxes {templateID, metadata: {agistack_workspace_id, agistack_volume_id, agistack_create_intent_id: I1, agistack_lease_epoch: E1}, volumeMounts: [{name: cube_volume_id, path: "/workspace", readOnly: false}]}
    C->>N1: Node Attach (juicefs mount --subdir) + virtiofs /workspace
    C-->>A: 201 {sandboxID: sbx-A, envdAccessToken}
    A->>PG: 加密存 envdAccessToken 至 plugin_encrypted_secrets; TX-Commit：active_sandbox_id=sbx-A, lifecycle=attached, pending_create_intent_id=NULL
    A->>N1: envd 写入 /workspace/app.py 并执行测试 (文件关闭同步落 JuiceFS 远端)
    A->>PG: 更新 persistence_status=durable_confirmed; 释放租约 E1
    A-->>U: Turn 1 完成

    Note over N1,B: 场景 A：Pod A 重启或 sbx-A 空闲销毁/节点故障；Turn 2 路由至 Pod B
    U->>B: 发送 Turn 2 (同一 workspace W)
    B->>PG: 校验 ACL + 抢占 workspace_leases (epoch=E2 > E1)
    B->>PG: 读取 cube_volume_id、active_sandbox_id=sbx-A 及 pending_create_intent_id
    B->>C: 对账围栏：GET /sandboxes 核查无残存意图/读写挂载 + 确认 sbx-A 已销毁 (必要时先 DELETE /sandboxes/sbx-A)
    B->>PG: 删除旧 sbx-A 加密 token 密钥; TX-Intent：落盘 pending_create_intent_id=I2 (epoch=E2)
    B->>C: POST /sandboxes {templateID, metadata: {..., agistack_create_intent_id: I2, agistack_lease_epoch: E2}, volumeMounts: [{name: cube_volume_id, path: "/workspace", readOnly: false}]}
    C->>N2: Node Attach (juicefs mount --subdir volumes/<cube_volume_id>) -> 立刻可见 app.py!
    C-->>B: 201 {sandboxID: sbx-B, envdAccessToken}
    B->>PG: 加密存 sbx-B token; TX-Commit：active_sandbox_id=sbx-B, pending_create_intent_id=NULL
    B->>N2: envd 读取并修改 /workspace/app.py -> 验证内容延续
    B->>PG: 确认写入完成 -> persistence_status=durable_confirmed; 释放租约 E2
    B-->>U: Turn 2 完成 (跨 Pod + 沙箱重建零丢失)
```

### 4.4 时序 2：热沙箱跨 Pod 复用、创建中断对账与单写者崩溃接管围栏

```mermaid
sequenceDiagram
    participant A as Host Pod A (中途崩溃)
    participant PG as PostgreSQL (lease_pool + clock_timestamp)
    participant B as Host Pod B (接管者)
    participant C as CubeAPI / CubeMaster

    Note over A,C: 崩溃窗口：Pod A 在 POST /sandboxes 返回 201 后、PG 提交 active_sandbox_id 前突发 SIGKILL (或在执行命令中崩溃)
    A--xPG: 心跳停止，pending_create_intent_id=I1 滞留 PG，且孤儿沙箱 sbx-A 可能已在 Cubelet 读写挂载 Volume!

    B->>PG: 尝试抢占 workspace_leases -> 旧租约未过期则返回 409 WORKSPACE_LEASE_HELD
    Note over PG,B: 租约到期 (<= 30s, 严格用 PG clock_timestamp())
    B->>PG: 抢占成功 (epoch=E2 > E1, owner=pod-b:session)
    B->>PG: 读取 active_sandbox_id、pending_create_intent_id=I1 与上次任务状态
    Note over B,C: 单写者硬围栏：严禁把空的 GET /sandboxes 当作在途建箱已失败，未获 Provider 终态确认或 Provider 侧围栏前绝不新建第二个读写挂载!
    B->>C: 调用 Cube 原生 GET /sandboxes (含 running/paused/unknown 创建中状态) 扫描匹配 I1、workspace_id 或 cube_volume_id 读写挂载的沙箱
    alt 发现匹配沙箱 sbx-A (或已知旧沙箱) 且 DELETE /sandboxes/<id> 确认 204 / 404
        B->>C: DELETE /sandboxes/<id> (触发 Cubelet juicefs umount --flush)
        C-->>B: 204 / 404 (Provider 已确认终态销毁)
        B->>PG: 清理旧 token、active_sandbox_id 与 pending_create_intent_id=NULL; 若存在未闭环执行则标 interrupted_requires_review
        B->>PG: TX-Intent：写入新意图 I2 (epoch=E2)
        B->>C: 经用户确认恢复后 POST /sandboxes 挂载同一 cube_volume_id (readOnly: false)
    else Provider 已启用服务端 epoch/独占卷围栏 (旧 epoch 建箱必被服务端 409 拒绝)
        B->>PG: 记录 Provider 围栏放行并推进至新意图 I2 (epoch=E2)
        B->>C: POST /sandboxes (携带围栏 epoch=E2; 若迟到 I1 到达服务端将被直接 409 拒绝)
    else GET /sandboxes 为空但意图 I1 仍未获 Provider 终态/取消确认 (或 GET/DELETE 遇 5xx/unknown)
        C-->>B: empty list (ambiguous in-flight create) / 5xx / still-creating
        B->>PG: 置 lifecycle_state=reconciling，保留 pending_create_intent_id=I1
        B-->>B: Fail-Closed (409 WORKSPACE_RECONCILING)! 拒绝新建 sbx-B，持续轮询直到迟到 sbx-A 出现并确认 DELETE，或由管理员核查 CubeMaster 无在途建箱后显式审计恢复
    end
```

---

## 5. 最小 PG 业务权威模型、权限隔离与生命周期设计

> **迁移槽位纪律**：本节概念模型仅在 **Stage 3**（且须等待 SaaS `0014`/`0015` 与 RFC 0001 Phase 1B 候选 `0016` 最终序列落定后，使用独立未分配槽位如 `0017+`）才编写 SQL 迁移文件。Stage 1（本 RFC PR）与 Stage 2（Provider 适配 PR）均**零 PG 迁移改动**。

### 5.1 最小核心实体设计（完全复用既有 PG 租约围栏与加密金库）

1. **`agent_workspaces`**（工作区权威身份与绑定表）
   - 主键：`(tenant_id, project_id, workspace_id)`
   - 核心列：
     - 归属与权限：`owner_user_id TEXT NOT NULL`、`name TEXT NOT NULL`、`visibility TEXT NOT NULL CHECK (visibility IN ('private', 'project_shared'))`
     - Provider 与持久化绑定：`provider_id TEXT NOT NULL`（Cloud 持久模式默认 `'cubesandbox'`）、`persistence_mode TEXT NOT NULL CHECK (persistence_mode IN ('durable_volume', 'ephemeral_local_dev'))`、`cube_volume_id TEXT UNIQUE`（Host 生成的不可猜测唯一 ID `ws-<tenant_hash12>-<uuid32>`，严禁采用用户原始输入以防跨租户撞名）、`volume_driver TEXT`（默认 `'juicefs'`）、`mount_path TEXT NOT NULL DEFAULT '/workspace'`、`writeback_mode TEXT NOT NULL DEFAULT 'sync_on_close' CHECK (writeback_mode IN ('sync_on_close', 'async_buffered'))`
     - 活跃沙箱引用与创建意图围栏：`active_sandbox_id TEXT`、`active_sandbox_state TEXT`（`starting|running|paused|stopped|unknown`）、`active_sandbox_backend TEXT`（`cubestor|jfs|xfs`）、`active_pause_snapshot_id TEXT`、`active_pause_remote_status TEXT`（`pending|inprogress|ready|failed`）、`pending_create_intent_id TEXT`、`pending_create_lease_epoch BIGINT`、`pending_create_started_at_ms BIGINT`
     - 任务与持久化状态：`lifecycle_state TEXT NOT NULL CHECK (lifecycle_state IN ('provisioning', 'ready', 'attached', 'reconciling', 'detaching', 'deleting', 'deleted', 'failed'))`、`persistence_status TEXT NOT NULL CHECK (persistence_status IN ('durable_confirmed', 'buffered_pending_flush', 'remote_uploading', 'node_local_only', 'ephemeral_local_dev', 'interrupted', 'unavailable'))`
     - 配额与时间：`quota_max_bytes BIGINT`（SaaS/租户级配额治理参考）、`created_at_ms BIGINT NOT NULL`、`updated_at_ms BIGINT NOT NULL`
   - 机密隔离：**严禁在该表存 `envdAccessToken` 或 `CUBE_API_KEY`**；每个活跃沙箱的 `envdAccessToken` 严格加密存入既有 `plugin_encrypted_secrets`（`record_key = "tenant:<tid>:plugin:agistack.cloud-sandbox:ws_sbx_token:<sandbox_id>"`，AES-256-GCM + AAD），沙箱销毁时立即删除。

2. **`workspace_leases`**（单写者围栏表，复用 `crates/storage-pg/src/session_store_leases.rs` 范式与独立 `lease_pool`）
   - 主键：`(tenant_id, project_id, workspace_id)`（外键引用 `agent_workspaces`）
   - 列：`lease_owner TEXT`（`replica_id:session_id:turn_id`）、`lease_epoch BIGINT NOT NULL DEFAULT 0`、`lease_expires_at_ms BIGINT`（严格由 PG `clock_timestamp()` 计算）、`heartbeat_at_ms BIGINT`、`dirty_exec_in_flight BOOLEAN NOT NULL DEFAULT FALSE`
   - 契约：
     - 默认严格单写者：同工作区同时仅允许 1 个活跃读写写者；竞争写入返回 `409 WORKSPACE_LEASE_HELD`（返回持有者会话与状态）；
     - 多会话只读并发：允许任意已授权只读会话以 `volumeMounts: [{name: cube_volume_id, path: "/workspace", readOnly: true}]` 并发只读挂载（若需读一致点则明确提示读到的是活卷实时视图）；
     - 写操作与状态更新强围栏：所有更改 `active_sandbox_id`、`pending_create_intent_id`、`lifecycle_state`、`persistence_status` 或登记版本/快照引用的 PG 事务，均须在同一事务内校验 `workspace_leases(lease_owner, lease_epoch)` 匹配且未过期；若旧 Pod 发生网络分区导致租约续期失败，`TurnLeaseGuard` 立即中止写操作，防僵尸 Pod 覆写元数据或新建第二个读写沙箱；
     - 持久化沙箱创建意图与中断对账（同时关闭「`POST /sandboxes` 返回 201 后崩溃」与「`POST /sandboxes` 客户端超时后服务端延迟完成」两个窗口）：
       1. **TX-Intent（调用前落盘）**：发起读写 `POST /sandboxes` 前，必须确认 `pending_create_intent_id IS NULL`（非空则先跑步骤 4 对账），并在受 `lease_epoch` 围栏的 PG 事务内写入新 UUID `pending_create_intent_id`、`pending_create_lease_epoch`、`pending_create_started_at_ms`；
       2. **带标签建箱与结果区分**：调用 `POST /sandboxes` 时写入关联 `metadata`（`agistack_tenant`、`agistack_project`、`agistack_workspace_id`、`agistack_volume_id`、`agistack_create_intent_id`、`agistack_lease_epoch`）。**上游事实核对**：标准 CubeSandbox `v0.9.1` 支持多沙箱共享同一 Volume，且 `POST /sandboxes` **不支持幂等键、建箱取消接口或基于 `metadata` 拒绝过期请求**；因此客户端超时或仅收到网络断连都属于**未决态（ambiguous）**，绝不能仅凭客户端短超时或 `metadata` 标签假定服务端不会稍后完成建箱。只有明确收到非 `5xx` 的终态拒绝（如 `400`/`403`/`404`/`409`/`422` 且未创建沙箱）才允许当场清空 `pending_create_intent_id`；
       3. **TX-Commit（提交前零执行原则）**：任何 Pod 在 `TX-Commit` 事务成功前**严禁向新建沙箱发送任何 `envd` 写/执行命令**。仅当加密保存 `envdAccessToken` 至 `plugin_encrypted_secrets` 且在同一 PG 事务内验证 `(lease_owner, lease_epoch)` 与 `pending_create_intent_id` 均匹配后，原子置 `active_sandbox_id = $id`、`lifecycle_state = 'attached'`、`pending_create_intent_id = NULL`；若提交失败（租约已被抢占），立即尽力调 `DELETE /sandboxes/$id` 并删除密文 token；
       4. **清理未决意图的硬条件（严禁仅凭空的 `GET /sandboxes` 直接清理！）**：当 `pending_create_intent_id IS NOT NULL`、发生崩溃接管、或 `DELETE /volumes/{id}` 返回 `409 VolumeInUse` 时，必须先调用 Cube 原生 `GET /sandboxes`（覆盖 `running`/`paused`/`unknown` 创建中状态，严禁使用省略 `unknown` 的 `GET /v2/sandboxes`），并严格满足以下**二选一硬条件**之一，才允许清空 `pending_create_intent_id` 并发起新的读写挂载或删卷：
          - **条件 A（Provider 确认终态/取消结果）**：在 `GET /sandboxes` 中发现了对应 `agistack_create_intent_id` / `agistack_workspace_id` / `cube_volume_id` 读写挂载（或删卷时的全部挂载）的沙箱，对其全部执行 `DELETE /sandboxes/<id>` 收到 `200`/`204`/`404` 确认且复查清空；或 Provider 显式返回该创建意图的终态取消/拒绝确认；
          - **条件 B（Provider 侧强制围栏）**：集群已在 CubeAPI 前置薄围栏代理/网关（或未来升级至支持原生独占卷挂载 / `fence_epoch` 的 CubeSandbox 版本），在服务端对 `POST /sandboxes` 原子校验 `(cube_volume_id, agistack_lease_epoch)` 并在挂载前直接以 `409` 拒绝任何过期 epoch 的迟到建箱；
          - **无条件 A 且无条件 B 时的 Fail-Closed 策略（标准 CubeSandbox `v0.9.1` 遇空列表）**：若 `GET /sandboxes` 返回空列表且未开启 Provider 侧围栏，**绝不将空列表或本地等待超时当作自动清空依据**——工作区严格保持 `lifecycle_state = 'reconciling'` 并对所有新建读写挂载返回 `409 WORKSPACE_RECONCILING`（绝不自动新建第二个读写沙箱），同时后台持续轮询 `GET /sandboxes` 以便一旦迟到沙箱落地即刻 `DELETE`（命中条件 A 从而安全自动解锁）；若迟到请求从未到达服务端，仅允许平台管理员核实 CubeAPI/CubeMaster 无该在途建箱后，通过受审计的显式运维恢复命令人工解除 `reconciling`。如遇 `GET`/`DELETE` 返回 `5xx`/超时或目标沙箱滞留 `unknown`，始终保持 Fail-Closed；
     - Pod 优雅退出（`SIGTERM` pre-drain）契约：不再对持久化工作区无条件调用全局 `destroy_all_sandboxes()` 丢弃任务状态；须先停止接新请求并排空/中止在途执行，随后按配置选择保留健康/已暂停沙箱供其他 Pod 经 PG 加密 `envdAccessToken` 复连，或先安全销毁临时 MicroVM（同步清空 `active_sandbox_id` 与旧 token，保持 `cube_volume_id` 完好）再干净释放 `workspace_leases`。

3. **`workspace_session_bindings`**（会话/任务绑定）
   - 主键：`(tenant_id, project_id, session_id)` -> `workspace_id`, `access_mode ('read_write'|'read_only')`, `task_state ('idle'|'running'|'paused_uploading'|'interrupted'|'failed')`, `updated_at_ms`。

4. **`workspace_vm_snapshots`**（VM 快照引用表 — **明确仅覆盖 VM 内存/rootfs，不含外置 Volume**）
   - 主键：`(tenant_id, project_id, workspace_id, vm_snapshot_id)`
   - 列：`mode TEXT NOT NULL CHECK (mode IN ('full', 'fs-only'))`、`backend TEXT`（`cubestor|jfs|xfs`）、`remote_status TEXT`（`pending|inprogress|ready|failed|local_only`）、`attached_volume_ids_json JSONB NOT NULL`、`covers_external_volume BOOLEAN NOT NULL DEFAULT FALSE CHECK (covers_external_volume = FALSE)`、`expires_at_ms BIGINT`、`created_by_user_id TEXT`、`created_at_ms BIGINT NOT NULL`。

5. **`workspace_volume_versions`**（工作区/存储原生版本引用表 — 与 VM 快照严格解耦）
   - 主键：`(tenant_id, project_id, workspace_id, version_id)`
   - 列：`version_kind TEXT NOT NULL CHECK (version_kind IN ('git_commit', 'storage_native_clone', 'backup_checkpoint'))`、`ref_value TEXT NOT NULL`（如 Git commit SHA / 未来 JuiceFS clone ref / 备份清单 ID）、`verified_durable BOOLEAN NOT NULL DEFAULT FALSE`、`summary_json JSONB`、`created_by_user_id TEXT`、`created_at_ms BIGINT NOT NULL`。

6. **`workspace_volume_gc_queue`**（三阶段安全销毁与孤儿清理出箱表）
   - 主键：`(tenant_id, project_id, workspace_id, cube_volume_id)`
   - 列：`reason TEXT NOT NULL`（`user_delete|provision_aborted|tenant_offboard`）、`enqueued_at_ms BIGINT NOT NULL`、`last_attempt_ms BIGINT`、`attempt_count INT NOT NULL DEFAULT 0`、`last_error TEXT`
   - 生命周期闭环：
     - **正常删除**：`agent_workspaces.lifecycle_state` 置为 `deleting`（封锁新租约与新沙箱）-> 销毁 `active_sandbox_id` 及经 `GET /sandboxes` 对账发现的所有未落库/孤儿绑定沙箱（清理加密 token 与 `pending_create_intent_id`）-> 写 `workspace_volume_gc_queue` -> 后台 Worker 调 `DELETE /volumes/{cube_volume_id}` -> 遇 `409 VolumeInUse` 触发一次 `GET /sandboxes` 挂载核对并终止残存孤儿后退避重试，仅当 `200`/`204`/`404` 确认后才移除队列并更新 `lifecycle_state = 'deleted'`（严禁在 CubeSandbox 确认删卷前删除 PG 追踪行）；
     - **创建中断对账（Volume `provisioning` 与沙箱 `pending_create_intent_id` 崩溃恢复）**：(a) 若 Host 在写入 `lifecycle_state = 'provisioning'` 与 `cube_volume_id` 后、调用 `POST /volumes` 期间崩溃，超时对账 Worker 先查 `GET /volumes/{cube_volume_id}`：若卷已创建则按业务状态补转为 `ready` 或入队 `reason = 'provision_aborted'` 执行安全清理；(b) 若 Host 在落盘 `pending_create_intent_id` 后、调用 `POST /sandboxes` 期间崩溃，按本节 `workspace_leases` 步骤 4 经 Cube 原生 `GET /sandboxes` 对账并清除未落库孤儿沙箱，避免双写或永久 `409 VolumeInUse` 泄漏。

### 5.2 访问授权与 Desktop / PC Connector 隔离边界

1. **实时租户/项目/工作区 ACL（弥补 CubeSandbox 无 owner 字段）**：
   - 所有工作区、沙箱、快照、文件 API 每次请求均在 Host 层核验 PG `memberships`（`(tenant_id, user_id, role)`）+ `agent_workspaces` 归属（`private` 仅 `owner_user_id`；`project_shared` 仅同 `(tenant_id, project_id)` 授权成员）；跨租户统一返回 `403`/`404` 不泄露存在性；
   - 终端用户永不接触 `CUBE_API_KEY`、CubeAPI URL 或 `volumeID` 的跨租户列表接口（`GET /volumes` 仅限 Host/Operator 后台对账，绝不透传给租户 API）。
2. **Cloud 持久模式默认 CubeSandbox、绝不自动降级 DinD**：
   - Cloud 多副本模式默认 `active_provider = "cubesandbox"` 且 **`fallback_enabled = false`**；
   - 在 Cloud 持久模式下，`POST /api/v1/p/agistack.cloud-sandbox/configure` 拒绝开启指向 `docker`/`dind`/`os_local` 的自动降级（返回 `400` Fail-Closed）；
   - `DinD`（`AgiStackCluster.spec.sandbox.mode: DinD` 或显式单机开发 `active_provider = "docker"`）仅限本地开发/单机场景，启动及 `/status` 明确声明 `persistence_mode = "ephemeral_local_dev"`、`durable_workspace_supported = false`，绝不误报持久化。
3. **Desktop 与 PC Connector 硬隔离（严禁隐式迁移）**：
   - `agistack.dev-workspace`（Desktop 本机目录与 `../.agistack-worktrees`）与 `agistack.cloud-edge`（PC Connector 经反向 WS 隧道就地执行的用户 PC 目录）属于用户设备主权数据，**严禁隐式上传、镜像或迁移至 CubeSandbox Volume**；
   - Host 私有目录（`BLOCKED_SYSTEM_ROOTS`、`BLOCKED_HOME_SUBDIRS`、`data_dir/credential-vault`）与明文凭据永不挂载或复制到 CubeSandbox Volume。

---

## 6. 与插件持久化（RFC 0001）的严格边界

| 维度 | RFC 0001（多副本插件持久化与同步） | RFC 0002（CubeSandbox 原生持久化 Agent 工作区） |
| :--- | :--- | :--- |
| **定位与作用域** | 平台/集群/Profile 级，低频不可变 Ed25519 签名 `.agipkg` | 租户/用户/项目/工作区级，高频可变 Agent 业务文件与沙箱 |
| **同步/持久化机制** | PG 权威期望态 + S3 不可变签名制品库 + 全量副本扇出收敛（阻塞 `/ready`） | **CubeSandbox 数据面原生持久 Volume（JuiceFS）** + PG 最小业务控制面（不阻塞 Pod `/ready`） |
| **存储与表隔离** | `crates/storage-s3` `plugins/v1/` + PG `plugin_*`（候选迁移 `0016`，等待 SaaS `0014`/`0015`） | 外部 CubeSandbox + JuiceFS + PG `agent_workspaces*`（独立后续迁移槽位 `0017+`，绝不与 `0014`/`0015`/`0016` 混用） |
| **演进独立性** | RFC 0001 Phase 1A 已合并（`#259` `afe40ffb5`），Phase 1B–5 按原计划独立推进 | RFC 0002 按本 RFC 第 7 节 Stage 1–5 独立推进，两者仅共享 PG 基础设施治理与 SaaS 门户读数规范 |

---

## 7. 分阶段实施计划、文件范围与在途 PR 依赖矩阵

每阶段严格按「独立最小可逆 PR -> 完整 CI + Codex 复审通过 -> 协调合并到 `main` -> 再切下一阶段」串行推进。

### 7.1 分阶段 PR 拆分与文件范围

| 阶段 | PR 目标 | 精确文件范围 | 是否含 PG 迁移 | 前置依赖与门禁 |
| :--- | :--- | :--- | :--- | :--- |
| **Stage 1（当前 PR）** | **RFC 文档定稿与能力差距核对** | `docs/rfcs/0002-cloud-multi-replica-agent-workspace-sync.md`, `docs/rfcs/README.md`, `docs/rfcs/0001-cloud-multi-replica-plugin-persistence-and-sync.md` | **无** | 仅基于最新 `origin/main`（`53cf498ea`）；零代码改动，与 `#253`/`#254`/`#260` 零文件重叠 |
| **Stage 2** | **Provider 原生能力适配、Fail-Closed 持久化防降级与线协议验证** | `crates/sandbox-provider/src/{provider.rs, cubesandbox.rs, cubesandbox_config.rs, cubesandbox_volumes.rs, cubesandbox_snapshots.rs, session_fallback.rs, session_manager.rs}` + 回环线协议测试；`plugins/agistack.cloud-sandbox/{agistack-plugin.toml, backend/src/{config.rs, plugin.rs, routes.rs, plugin_tests.rs}, contracts/src/lib.rs}`（+ 生成 TS DTO） | **无** | **等待 Stage 1 PR 合入 `main`**；与 `#253`/`#254`/`#260`、SaaS `0014`/`0015`、`apps/host/src/main.rs` 均**零文件重叠**；可独立合入且随时可逆 |
| **Stage 3** | **PG 最小业务权威存储、单写者围栏与资源生命周期** | `crates/storage-pg/migrations/0017+_cloud_agent_workspaces.sql`（具体槽位待协调确认）、`crates/storage-pg/src/workspace_store*.rs`、`crates/storage-pg/src/lib.rs` | **有（独立新槽位 `0017+`）** | **等待 Stage 2 合入 + SaaS `0014`/`0015` 与 RFC 0001 Phase 1B `0016` 迁移序列最终确认** |
| **Stage 4** | **Host 控制面编排、跨 Pod 沙箱接力、单写围栏与工作区工具收敛** | `apps/host/src/{cloud_bootstrap.rs, adapters/sandbox_adapter.rs, workspace_coordinator.rs}`、`plugins/agistack.tools-workspace/`、`plugins/agistack.deliverables/`、`plugins/agistack.skills-rules/`、`profiles/cloud.yaml`（对齐默认 `CubeSandbox`） | **无** | **等待 Stage 3 合入 + `#254` 合入（避免 `apps/host/src/main.rs` 冲突）** |
| **Stage 5** | **作用域插件工作区路由、SaaS 状态读数、Operator 声明式 Volume 配置与隔离验收** | `plugins/agistack.cloud-sandbox/`（含 `agistack-plugin.toml` 声明权限与动态路由 `/api/v1/p/agistack.cloud-sandbox/workspaces/*`、`backend/src/` 工作区状态/配额/版本/管理处理器、`contracts/` `ts-rs` 生成 DTO 及 `ui/`，或独立作用域云工作区插件；**严格遵守 `AGENTS.md` Zero-Privilege Host 5 项平台职责不变量，`crates/api/` 零新增业务路由，仅承担既有 `/api/v1/p/{plugin_id}/*` 鉴权动态分发**）、`apps/web/`（仅按生成契约装配插件视图与持久化/快照语义分离展示）、`apps/operator/`（可选 `spec.sandbox.cubeSandbox.{defaultVolumeDriver, requireDurableWorkspace}`，零 RBAC 扩张） | **无** | **等待 Stage 4 合入**；遵循 `AgiStackBackup` 协同手册，不动真实集群或付费资源 |

### 7.2 与在途 PR / 并行流的共享文件冲突核对（基于 `origin/main` @ `2fe63ae30`）

| 并行流 / PR | 状态 | 关键触达路径 | 与 Stage 1 / Stage 2 冲突评估 |
| :--- | :--- | :--- | :--- |
| **#256** (`feat/pr1-process-worker-foundation`) | **MERGED** @ `53cf498ea` | `crates/plugins`, `crates/ptc-wasm`, `crates/runtime`, `packages/plugin-contracts` | 已合入主线 |
| **#260** (`apple_windows_signing`) | **MERGED** @ `2fe63ae30` | `.github/workflows/desktop-release.yml`, `Makefile`, `apps/desktop/electron-builder.yml`, `scripts/desktop-*` | 已合入主线，零重叠 |
| **#253** (`feat/bot-ds-upgrade`) | OPEN | `crates/bot-protocol`, `crates/bot-runtime`, `plugins/agistack.bot`, `apps/web/src/styles/tokens.css`, `Cargo.lock` | **零重叠**（Stage 1 & Stage 2 均不碰 Bot 与 `Cargo.lock`） |
| **#254** (`feat/opensky-pr-candidate`) | OPEN | `apps/desktop`, `apps/host/src/main.rs`, `apps/host/src/desktop_control.rs`, `crates/desktop-control`, `crates/harness`, `apps/web/src/host` | **Stage 1 & Stage 2 零重叠**；Stage 4 涉及 `apps/host/src/main.rs` 时待 `#254` 合入后再同步 |
| **SaaS Admin Portal** (`feature/saas-admin-portal`, 本地 `7770bb7`) | 未推送云端分支 | `crates/storage-pg/migrations/0014_saas_admin_governance.sql`, `0015_external_resources.sql`, `crates/storage-pg/src/lib.rs` | **Stage 1 & Stage 2 零重叠**；Stage 3 严禁抢占 `0014`/`0015`/`0016`，须待协调确认后分配 `0017+` |
| **RFC 0001 Phase 1B–5** | 独立串行队列 | `crates/storage-pg`（候选 `0016`）、`crates/plugins`、`crates/api`、`apps/operator` | **完全解耦**；RFC 0001 Phase 1A（`#259`）已合并，后续独立推进 |

---

## 8. 隔离验收方案与实测/Mock/未验证边界声明

所有验收严格限定于**隔离测试环境与合成测试文件**，严禁使用真实用户项目、真实集群部署、真实凭据或付费资源。每次提交与验收报告必须明确区分三类证据：

1. **实测（Real-Measured / Executed）**：在本机真实编译与运行的单元测试、架构约束检查（`make check-arch`）、PG 临时隔离库租约与状态机测试。
2. **Mock / 线协议实测（Loopback Wire-Tested）**：在本机通过回环 TCP 搭建脚本化 CubeAPI + `envd` 服务端，发送真实 HTTP/JSON/ConnectRPC 请求并校验：
   - **WS-V1（Volume CRUD + `volumeMounts` + 沙箱销毁重建）**：合成文件写入 `/workspace/app.py` -> 销毁沙箱 `sbx-A`（验证 Volume 未被删除、`DELETE /volumes/{id}` 在挂载期返回 `409`）-> 创建新沙箱 `sbx-B` 挂载同一 `cube_volume_id` -> 读回相同合成文件；
   - **WS-V2（跨 Pod 接力、创建中断对账、延迟建箱防双写与崩溃单写围栏）**：模拟 Pod A 与 Pod B 共享隔离 PG 租约与加密 token：(a) 正常交接复用或重建；(b) 模拟 Pod A 崩溃且既有 `sbx-A` 残留，验证 Pod B 在 `DELETE /sandboxes/sbx-A` 未确认前绝不发起 `sbx-B` 读写挂载（`5xx` Fail-Closed），确认终止后再挂载接力；(c) **201 后崩溃窗口**：模拟 Pod A 落盘 `pending_create_intent_id` 后，`POST /sandboxes` 已返回 `201`（带 `agistack_create_intent_id` 元数据与可写 `volumeMounts`）但在提交 `active_sandbox_id` 前崩溃 -> 验证 Pod B 接管及 `DELETE /volumes/{id}` 遇到 `409 VolumeInUse` 时均通过 Cube 原生 `GET /sandboxes`（含 `unknown` 创建中状态）发现并 `DELETE` 未落库孤儿沙箱（`DELETE` 遇 `5xx` 保持 Fail-Closed），确认终态后再新建 `sbx-B` 或完成删卷；(d) **空列表后延迟建箱窗口（`delayed-create-after-empty-list`）**：模拟 `POST /sandboxes` 在客户端超时但服务端尚未注册沙箱 -> Pod B 接管观测到**空 `GET /sandboxes` 列表** -> 验证在无 Provider 侧围栏时 Pod B **绝不清空 `pending_create_intent_id` 且拒绝发起新读写 `POST /sandboxes`（返回 `409 WORKSPACE_RECONCILING`）** -> 随后原延迟建箱在脚本化服务端落地并出现在 `GET /sandboxes` -> 验证对账逻辑发现并确认 `DELETE` 该迟到沙箱后，方清空意图并创建 `sbx-B`；同时验证开启 Provider 侧围栏模式时，迟到的旧 epoch `POST /sandboxes` 被服务端直接 `409` 拒绝；
   - **WS-V3（VM 快照与外置 Volume 语义分离 + 远端状态门禁）**：验证 `POST /sandboxes/{id}/snapshots` 在 `remoteStatus=inprogress` 时不上报跨节点就绪，仅 `remoteStatus=ready` 才上报；验证 `xfs` 空 `remoteStatus` 显式报 `node_local_only`；验证 `rollback` 后外置 Volume 文件保持最新且 `mode="fs-only"` 带可写卷返回 `409` 被明确分类；验证 `volume_version_refs`（如合成 Git commit）与 `vm_snapshot_refs` 严格分表与分字段展示；
   - **WS-V4（防 DinD 自动降级与老版本 CubeAPI Fail-Closed）**：验证 Cloud 持久模式下 CubeAPI 返回 `503`/超时时绝不降级到 `docker`/`DinD`，而是返回明确不可用错误；验证针对 `< 0.6.0`（`/volumes` 返回 `404`/`405`）、`< 0.8.0`（`/v2/volumes` 返回 `404`）、`< 0.9.0`（`/sandboxes/{id}/volumes` 与 `content-url` 返回 `404`/`501`）及 `juicefs` 无 `presign`（`500`/`501`）均按缺口 Fail-Closed，绝不假报成功；
   - **WS-V5（多租户与外部目录隔离）**：验证租户 B 无法读/写/删除/挂载租户 A 的工作区或猜测 `cube_volume_id`；验证 `envdAccessToken` 仅以密文入 `plugin_encrypted_secrets` 不落日志或工作区表；验证 Desktop/PC Connector 模拟目录从未触发 CubeSandbox Volume API。
3. **未验证（Unverified on macOS — 须在 Linux KVM CubeSandbox 集群补验）**：
   - 真实 Linux KVM MicroVM 启动、`/dev/fuse` 节点挂载、`juicefs mount --subdir`、`juicefs umount --flush`、真实 `cubestorcli sync` 与跨物理节点 `virtiofs` 热迁移/恢复延迟；
   - **强制标注**：在 macOS 本机开发与 CI 阶段，上述真实 Linux KVM / JuiceFS / Cubestor 物理链路一律诚实标注为「**未在 macOS 实测（需在隔离 Linux KVM CubeSandbox + JuiceFS 测试集群执行真实端到端验收）**」，绝不以 Mock 通过替代真实集群实测结论。
