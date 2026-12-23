# RFC 0002: AGI Stack Cloud / Kubernetes 多副本 Agent 工作区持续使用与故障恢复

- **状态**: Draft（方案已推荐，**提交评审中；在评审批准前不开展工作区产品代码实施**）
- **仓库路径**: `docs/rfcs/0002-cloud-multi-replica-agent-workspace-sync.md`
- **关联配套 RFC**: [`0001-cloud-multi-replica-plugin-persistence-and-sync.md`](./0001-cloud-multi-replica-plugin-persistence-and-sync.md)（多副本插件持久化与同步，**严格独立协议，不混为一谈**）
- **代码审计基线**: `origin/main` @ `7a118201b8b6f554894d3fa0f458b261c9a4a46a`（`#257` 已合入，基于 `fcc923de0` `#255` 与 `#249`/`#251`）
- **适用范围**: `agistack-host --profile cloud`（PostgreSQL + S3/MinIO 多副本模式 + `agistack.cloud-sandbox` CubeSandbox / DinD）中的 **Cloud-managed Agent 工作区**；严格保护 Desktop 本地工作区（`agistack.dev-workspace`）与 PC Connector（`agistack.cloud-edge`）外部目录不被隐式同步或越权触达。
- **明确非目标**: 不扩大 Kubernetes Operator RBAC 或容器 Linux 特权（保持 `runAsNonRoot: true`、`cap_drop: ["ALL"]`、`allowPrivilegeEscalation: false`）；不将宿主机私有目录、桌面外部目录、PC Connector 本地目录或明文凭据同步到云端；不把 Agent 工作区同步与插件期望态同步合并为同一个协议；不在本 RFC 评审通过前落地产品代码或修改真实集群。

---

## 修订记录（Revision History）

| 版本 | 日期 | 基线 / 来源 | 修订摘要 |
| :--- | :--- | :--- | :--- |
| `v0.1` | 2026-12-23 | `origin/main` @ `7a118201b8b6f554894d3fa0f458b261c9a4a46a` | 首次提出 Cloud/K8s 多副本 Agent 工作区持续使用与故障恢复方案（策略 W2，Draft 待评审）。 |
| `v0.2`（评审加固） | 2026-12-23 | PR `#258` Codex Review (`6473081035`, comments `5027581593` & `5027581598`) | 修复两项 P2 数据持久化一致性不变量，并保持 `Draft (Pending Review)` 状态：(1) **对象键作用域与引用计数作用域 1:1 对齐**——将 S3 对象键与 PG `workspace_blobs`/`workspace_manifests`/`workspace_blob_refs` 统一按 `(tenant_id, project_id)` + `storage_generation` 隔离，彻底消除跨项目/跨租户 GC 误删与跨租户去重侧信道；(2) **GC 与并发写入重用的墓碑/代次围栏**——引入四态 `gc_state IN ('staging','active','deleting','deleted')`、单调 `storage_generation`、活跃态复合外键（`ON DELETE RESTRICT ON UPDATE RESTRICT`）与 `workspace_s3_gc_queue` 出箱，禁止发布者复用 `deleting`/`deleted` 分块或清单的 S3 `412`，重传必须分配新代次 `.g<gen+1>` 并物理上传后才允许提交引用，彻底消除删行后并发复用及延迟 `DeleteObject` 导致的数据丢失。 |

---

## 1. 背景与现状代码审计证据

在 Cloud / Kubernetes 多副本模式下，AGI Stack 已经通过 PostgreSQL + S3 实现了**会话对话历史、投影检查点、持久收件箱、会话写租约围栏、加密密钥、附件与 Spill**的跨副本连续性（`apps/host/src/storage_wiring.rs:249-360`）。但对当前代码逐层审计发现：**Agent 工作区文件与执行环境仍是完全短暂且单 Pod 隔离的**，一旦跨副本轮询、Pod 重启、HPA 扩缩容或沙箱空闲回收发生，Agent 在工作区产生的文件会立即不可见或永久丢失。

### 1.1 当前工作区与执行路径逐层盘点

| 层级 / 组件 | 现状行为与关键实现 | 多副本 / 故障下的实际后果 | 代码证据 |
| :--- | :--- | :--- | :--- |
| **K8s Pod `--workspace` 与 `--data-dir`** | `agistack-operator` 为每个 Host Pod 挂载独立 `emptyDir: {}` 到 `/var/lib/agistack/workspace`（`--workspace`）与 `/var/lib/agistack/data`（`--data-dir`）；DinD 模式下额外挂载第三块 `emptyDir` 到 `/var/lib/docker`。CRD `StorageSpec` 无任何工作区持久化配置 | Pod 重启/驱逐即彻底清空；2+ 副本间 `--workspace` 内容完全割裂 | `apps/operator/src/builders/mod.rs:51-57`, `apps/operator/src/builders/deployment.rs:170-217, 540-575`, `apps/operator/src/crd/cluster.rs:220-237` |
| **Cloud Sandbox 租约（CubeSandbox / DinD）** | `SessionSandboxManager::leases`（`RwLock<HashMap<(tenant_id, session_id), SessionSandboxLease>>`）、`CubeSandboxProvider::instances`（含 `envdAccessToken`）与 `DockerCloudSandboxProvider::instances`/`volumes`（命名卷 `agistack-sbx-ws-<uuid12>`）**全部纯内存驻留于单 Pod RAM**；插件卸载/Pod 关闭时 `on_dispose_async` 调用 `destroy_all_sandboxes()` 主动销毁全部活跃沙箱 | Turn 1 命中 Pod A 创建 `sbx-A` 写入 `/workspace/app.py`；Turn 2 命中 Pod B 时 `leases` 为空，新建空白 `sbx-B`，Turn 1 文件完全消失且 `sbx-A` 变孤儿；滚动发布或 Pod 优雅退出直接销毁工作区 | `crates/sandbox-provider/src/session_manager.rs:41-49`, `crates/sandbox-provider/src/cubesandbox.rs:39-40, 178-183, 463-471`, `crates/sandbox-provider/src/docker_provider.rs:106-112, 181-193`, `plugins/agistack.cloud-sandbox/backend/src/plugin.rs:265-270` |
| **文件工具分叉（甚至单 Pod 内已存在割裂）** | `agistack.tools-workspace` 在 `remote_fs_enabled` 时仅将 `read`/`write`/`edit`/`list`/`glob`/`grep` 路由至 `sandbox_fs`（无 `FsVersion` CAS、无 `FileCommitObserver`、Docker `ListDir` 忽略 `recursive`），而 `patch`、`worktree`、`agistack.skills-rules`、`agistack.lsp`、`agistack.deliverables` (`/changes`, `/revert`) 仍直读 Host Pod 本地 `--workspace` (`emptyDir`) | 即便在单 Pod 上，Agent 用 `write` 写进沙箱 `/workspace` 的文件对 `patch`/`worktree`/`skills-rules`/`lsp`/`deliverables` 不可见；跨 Pod 后更彻底丢失 | `plugins/agistack.tools-workspace/backend/src/plugin.rs:321-334`, `plugins/agistack.tools-workspace/backend/src/plugin/scoped_sandbox_fs.rs:13-291`, `crates/sandbox-provider/src/docker_provider.rs:668-696`, `plugins/agistack.skills-rules/backend/src/plugin.rs:334-340`, `plugins/agistack.deliverables/backend/src/review.rs:68-211` |
| **POSIX 与工具语义依赖** | `LocalFileSystemAdapter` 依赖 `O_NOFOLLOW`、`FsVersion (dev, ino, size, mtime + SHA-256)`、`create_new` + `sync_all` + 原子 `rename`；`FileCommitObserver` 强校验 `ino != 0` 与 `ctime/mtime`（在 `remote_fs_enabled` 时被关闭）；`LspHost` 持有打开目录 fd 并校验 `(dev, ino)` 一致；`worktree` 要求真实 `.git` 与 `HARDENED_GIT_ARGS` | 任何破坏 POSIX 原子重命名、inode 稳定性或 `git`/编译链随机读写的虚拟文件系统方案都会破坏现有工具与恢复核实协议 | `crates/tools-builtin/src/path_guard.rs:24-169`, `crates/tools-builtin/src/local_fs.rs:117-215`, `crates/tools-builtin/src/file_commit.rs:34-108`, `crates/lsp/src/client.rs:175-228`, `crates/tools-builtin/src/exec_tools.rs:265-347` |
| **工作区身份模型现状** | `session_headers` 仅存 `workspace_root TEXT` 与 Desktop 专属 `workspace_binding JSONB`（`0006`）；`crates/workspace-policy/src/dispatch.rs:89-96` 与 `agent-runtime/workspace.rs:23` 在 Cloud 下显式拒绝 `SessionWorkspaceBinding`；`projects` 表已定义（`0001:57-65`）但运行时仅用进程级静态字符串 `AGISTACK_PG_PROJECT_ID`（默认 `"default"`） | Cloud 模式目前缺乏一等公民 `workspace_id` / 版本实体与跨会话工作区归属边界 | `crates/storage-pg/migrations/0001_initial_schema.sql:57-65, 93-111`, `crates/storage-pg/migrations/0006_session_workspace_binding.sql`, `crates/workspace-policy/src/dispatch.rs:89-96`, `crates/workspace-policy/src/dev_workspace_auth.rs:74-88` |
| **桌面工作区与 PC Connector 边界** | `agistack.dev-workspace` 仅在 `desktop`/`test` 激活（Cloud 下显式拒绝启动）；`agistack.cloud-edge`（PC Connector）通过反向 WS 隧道将任务/工具派发至用户 PC 本机，采用降权 `device_tunnel` 主体（`member`/`viewer` + 窄权限白名单），文件严格留在用户 PC 本地 | 明确了「外部桌面/PC 目录」与「云端托管工作区」天然分离的架构基线，同步方案不得越界触碰 PC 本地目录 | `plugins/agistack.dev-workspace/backend/src/desktop.rs:63-70`, `plugins/agistack.cloud-edge/backend/src/binding_store.rs:176-223`, `plugins/agistack.cloud-edge/backend/src/tunnel_client.rs:130-149, 384-439` |
| **已有可复用 PG / S3 基础设施** | (1) `session_headers` 分布式写租约围栏（`lease_owner`/`lease_epoch`/`lease_expires_at_ms` + 独立 `lease_pool` + PG `clock_timestamp()` + `TurnLeaseGuard`）；(2) `durable_inbox_wal`（`0011`）与 `session_documents`/`bindings`（`0007`/`0008`）；(3) S3 `attachments/<sha256>`（16 MiB）、`PreparedSpillObjects`（`If-None-Match: *`）、`S3ObjectStore::{put_file_bounded, get_to_file_bounded}`（16 MiB 分片流式传输）；(4) `AgiStackBackup` 备份整个 PG + `spec.storage.s3.keyPrefix` 下全量 S3 对象（单对象上限 512 MiB） | 现有 PG 租约围栏、S3 不可变分片传输与 Operator PG+S3 备份管线均可直接作为工作区持久化的稳固底座 | `crates/storage-pg/src/session_store_leases.rs:116-240`, `crates/harness/src/runtime/lease_fence.rs:23-183`, `crates/storage-s3/src/file_transfer.rs:1-300`, `crates/storage-s3/src/prepared_spill_objects.rs:102-141`, `apps/operator/src/backup_exec/mod.rs:351-442` |

---

## 2. 数据边界四分类清单（严防越界与隐私泄露）

必须先在架构层画清 4 类数据的硬边界，再设计任何同步协议：

| 类别 | 典型内容与现存代码锚点 | 同步与持久化规则 |
| :--- | :--- | :--- |
| **A. Cloud-managed Workspace（云端托管工作区 — 必须持久与跨副本同步）** | Agent 在云端工作区中创建/修改的源码、文档、配置、测试脚本、报告、数据样本、工作区级受控 `.git` 仓库元数据（受大小与白名单约束）、云端工作区级技能与规则（`.agistack/skills`, `.agistack/rules`, `AGENTS.md`）以及版本提交元数据与交付产物引用 | **纳入本 RFC 多副本持久化与同步**：按 `(tenant_id, project_id, workspace_id)` 隔离，经版本提交进入共享持久层，支持跨 Pod 交替执行、故障续跑、显式冲突解决与 `AgiStackBackup`/`AgiStackRestore` |
| **B. Desktop / PC 外部目录（严禁隐式同步上云）** | Desktop `agistack.dev-workspace` 挂载的用户本机多目录、`../.agistack-worktrees` 隔离工作树、PC Connector（`agistack.cloud-edge`）在 `DeviceHello.workspaces` 中通告的本机目录 | **用户设备主权数据，严禁隐式上传或镜像至 Cloud S3/PG/PVC**：仅允许在本机 Desktop 执行，或经用户显式授权通过 `agistack.cloud-edge` 反向隧道以 `device_tunnel` 降权身份在 PC 本地就地执行；若未来需要「手动上传文件/导入压缩包至某云端工作区」，必须作为显式用户上传动作并经过单独审核与配额校验 |
| **C. 临时执行缓存与构建中间物（显式排除出同步集合）** | 依赖与构建目录（延续 `crates/tools-builtin/src/fs_tools.rs:20` `SKIP_DIRS`：`.venv/`, `node_modules/`, `target/`, `__pycache__/`, `.next/`, `dist/`, `build/`, `.gradle/`, `.cargo/registry`）、LSP 索引缓存、`/tmp` tmpfs、原子写入临时文件 `.agistack-tmp-*`、QuickJS `.qjsc` 字节码缓存、Wasmtime `code_cache`、`models_dev_catalog.json`、DinD `/var/lib/docker` 镜像层 | **不跨副本同步、不入库、不进备份**：高频抖动且体积巨大，跨架构不可移植；允许在沙箱本地或按需重建（未来若需加速大型编译，可单独设计非权威、可丢弃的只读编译缓存层，不混入工作区版本树） |
| **D. 严格禁止同步的数据（Fail-Closed 拦截）** | Host 私有与系统目录（`BLOCKED_SYSTEM_ROOTS`：`/etc`, `/proc`, `/sys`, `/dev`, `/root`, `/run` 等；`BLOCKED_HOME_SUBDIRS`：`~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.kube`, `~/.docker`, `~/.config/gcloud`）、`data_dir/credential-vault/`、`.agistack-data.lock`、`agistack.db`/`identity.db`、`profiles/<profile>/` 插件解压目录、逃逸工作区根的符号链接（`SYMLINK_ESCAPE_DENIED`）、非普通文件（FIFO/Socket/设备节点）、明文凭据与敏感密钥文件（`envdAccessToken`、JWT、API Key、`PGPASSFILE`、默认阻断 `.env` / `.env.*` / `*.pem` / `*.key` / `id_rsa*` 等，除非显式声明的脱敏模板如 `.env.example`） | **提交扫描期硬拒绝或强制忽略**：扫描器在构造快照前强制使用 `O_NOFOLLOW` + 规范路径 containment 校验 + 敏感文件守卫，任何越界链接、特殊文件或明文宿主机凭据严禁写入 S3 或 PG |

---

## 3. 多策略方案对比与决策矩阵

### 3.1 候选方案概述

- **策略 W1：每工作区持久卷（Per-Workspace PV/PVC）**
  - 子模式 W1a（RWO PVC + 节点亲和/StatefulSet）：每个工作区分配独立 `ReadWriteOnce` PVC，Pod 必须调度到同节点/同 AZ 才能挂载；无法被远端 CubeSandbox MicroVM 直接挂载，且 Operator 必须新增 PVC/PV 管理 RBAC 并面临每集群数千 PVC 的附着数上限瓶颈。
  - 子模式 W1b（RWX 共享文件卷：NFS / EFS / CephFS / Azure Files）：多 Pod 同时挂载同一 RWX 卷并通过子目录隔离各工作区；仍无法原生直挂给外部 CubeSandbox MicroVM，在 Kind/裸金属集群缺乏开箱即用高性能 RWX StorageClass，高并发 `git`/锁/inode 语义脆弱，且无法与 PG 做时间点一致备份。
- **策略 W2（推荐，提交评审）：对象存储不可变内容寻址快照（S3/MinIO 分块 Blob + 树清单 Manifest）+ PostgreSQL 权威元数据、版本账本与单写者租约围栏 + 沙箱/本地真实 POSIX 工作树按需水化（Hydrate -> Execute on Real POSIX -> Atomic Commit）**
  - **权威状态**：PostgreSQL 保存工作区身份、访问控制、单写者围栏租约（`lease_owner`/`lease_epoch`/`clock_timestamp()`）、提交历史（`workspace_revisions`）、显式冲突分支与强引用账本；S3/MinIO 在 `[<key_prefix>/]workspaces/v1/` 下保存不可变、内容寻址、16 MiB 分块的文件字节（`If-None-Match: *`）与规范树清单（`manifest_sha256`）。
  - **执行期 POSIX 水化**：当某 Pod 为会话/任务获取工作区写租约时，将目标已提交版本 `R` 水化到**隔离的真实 POSIX 执行目录**（优先是该会话专属的 CubeSandbox MicroVM `/workspace` 或 DinD 沙箱 `/workspace`，并统一将 `agistack.tools-workspace` 全工具集含 `patch`/`worktree`/`skills-rules`/`deliverables` 收敛至同一工作区视图），执行期间 100% 享受本地零网络延迟的原生 POSIX 语义；在回合完成、安全工具批边界、用户显式保存或优雅排空（`SIGTERM`）时，仅增量扫描并提交变更分块至 S3，随后在 PG 中以 `lease_epoch` + `expected_base_revision` CAS 提交 `R + 1`。
  - **热沙箱可选复用（仅作可丢弃加速缓存）**：对于支持持久句柄的 CubeSandbox，可在加密金库（`plugin_encrypted_secrets`）+ PG 缓存 `(sandbox_id, hydrated_revision)`；若下一轮命中 Pod B 时该沙箱仍健康且版本匹配，可直接复连省去水化开销；若沙箱死亡、Pod 崩溃或处于 DinD 模式，Pod B 透明重建沙箱并从 PG+S3 精准水化到最后已提交版本 `R`，零权威状态损失。
- **策略 W3：托管 Git / 外部仓库后端（Per-Workspace Git Remote）**
  - 每个云端工作区映射到一个内部或外部托管 Git 仓库（Gitea/GitLab/GitHub/bare repo），通过 `git fetch`/`commit`/`push` 实现跨副本同步。
  - 虽天然具备代码 diff/branch/merge 语义，但强依赖额外 Git 服务或外部用户凭据，对大文件/二进制交付物/非代码 Agent 工作区不友好，未 push 的中断中间态难以和 `session_events` 原子协同，且完全游离于 `AgiStackBackup`/`AgiStackRestore` 体系之外。更适合作为 W2 之上的**可选用户显式 Git 远端导入/导出集成**，而非核心持久化底座。
- **策略 W4（评估后否决）：基于 FUSE 的实时对象存储挂载（s3fs / mountpoint-s3）**
  - 需容器特权（`/dev/fuse` + `SYS_ADMIN`），直接违背当前 `allowPrivilegeEscalation: false` + `cap_drop: ["ALL"]` 安全基线；且无法满足 `O_NOFOLLOW` 原子重命名、稳定 `(dev, ino)`、`FileCommitObserver`、`LspHost` fd 钉住与 `git` 索引锁语义。

### 3.2 八维决策矩阵

| 评估维度 | W1a: 每工作区 RWO PVC | W1b: 共享 RWX PVC (NFS/EFS) | W2（推荐）: S3 CAS 快照 + PG 权威元数据/租约 + 本地/沙箱 POSIX 水化 | W3: 外部/自建 Git 仓库后端 | W4: FUSE 实时挂载 S3 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **1. 持久性（Durability）** | 中-高（受单 AZ/卷生命周期绑定） | 高（依赖外部 NFS/EFS SLA） | **极高**：S3 不可变分块（`If-None-Match: *`）+ PG 事务版本账本，无覆盖写损坏 | 中-高（依赖额外 Git 服务器高可用与备份） | 低-中（缓存写回易丢失半写状态） |
| **2. POSIX / 工具语义** | 强（真实块设备，但跨节点/CubeSandbox 不可用） | 弱-中（NFS 锁、inode 缓存与 `git`/LSP 并发脆弱） | **强**：水化后在沙箱/本地真实 POSIX 目录内执行，100% 满足 `O_NOFOLLOW`、原子 `rename`、真实 `(dev,ino)`、`git`、`bash` 与 LSP | 中（文本源码好，大文件/二进制/非 Git 工作区体验差） | **极差**（破坏 `rename`/inode/`mmap`/`git`/LSP） |
| **3. 成本（存储与基础设施）** | 差（每工作区最低卷配额浪费 + 云盘附着上限） | 差（需采购运维昂贵 RWX StorageClass，高 IOPS 费） | **最优**：零新增基础设施（复用已有 PG + S3/MinIO），内容寻址跨版本/跨分支自动去重，空闲工作区零计算占用 | 中-差（需额外部署运维 Git 服务与存储） | 低存储但高 API 请求费与延迟放大 |
| **4. 延迟（热读写与切换）** | 热读写低；跨节点切换调度挂载需 10–60s 且易卡 `Multi-Attach` | 每次元数据/小文件读写均走网络，热编译与搜索延迟高 | **热读写极低（纯本地/沙箱盘）**；首次/跨 Pod 水化仅按增量差量拉取变更分块（毫秒~秒级），配合热 CubeSandbox 复连可接近零水化延迟 | 热读写低；每次同步受 Git pack/gc/大二进制拖累 | 每次 stat/read/write 均高延迟 |
| **5. 并发与隔离** | RWO 无法跨 Pod 并行读同一工作区；多会话共享困难 | 多写极易破坏文件与 `.git/index`；目录级隔离弱于租约围栏 | **强**：PG 写租约围栏（单写者）+ 多副本无锁一致读已提交快照 + 乐观并发显式冲突分支（零静默覆盖） | 需处理远端锁与合并冲突；多租户鉴权复杂 | 弱（最终一致列表与并发写竞态严重） |
| **6. 故障恢复与备份一致性** | 卷快照与 PG 难以原子对齐；跨集群 DR 复杂 | 无法与 PG 原子快照，崩溃后易残留半写文件 | **极佳**：PG 账本 + S3 不可变分块天然纳入 `AgiStackBackup`/`AgiStackRestore`（16 MiB 分块远低于 512 MiB 备份上限），Pod/沙箱宕机秒级重建水化 | 游离于 `AgiStackBackup` 之外，需独立备份恢复流程 | 崩溃易产生未刷盘脏缓存 |
| **7. Operator 与权限面** | 差（必须扩张 Operator PVC/PV/StatefulSet RBAC） | 中-差（需集群预配 RWX StorageClass + 卷挂载） | **最优**：**零新增 Operator RBAC、零容器特权扩张**，延续无状态 Deployment + `emptyDir` 模型 | 差（需新增 Git 凭据密钥与网络 egress 放行） | **不可接受**（需 `SYS_ADMIN`/`/dev/fuse` 破环安全基线） |
| **8. 现有运行时兼容性** | 与无状态 Deployment 和外部 CubeSandbox MicroVM 冲突 | 与外部 CubeSandbox MicroVM 冲突，无法覆盖 Kind/裸金属 | **高度契合**：直接复用 `SessionLeasePort` 租约围栏模式、`S3ObjectStore` 16 MiB 分片传输、`PreparedSpillObjects` 条件 PUT、CubeSandbox + DinD 与 `AgiStackBackup` | 需新建 Git 传输与凭据管理子系统 | 与 `FileCommitObserver`、`LspHost`、`sandbox-docker` 冲突 |

### 3.3 推荐结论（先交审，批准后方可实施）

**推荐采用策略 W2（S3/MinIO 不可变分块快照 + PostgreSQL 权威元数据/单写者围栏租约 + 沙箱/本地真实 POSIX 按需水化）**，并在未来按需将 **W3（用户主动触发的 Git 远端导入/推送）** 作为可选应用层集成叠加在 W2 之上。

> **评审门禁**：本方案涉及新的工作区领域实体、PG 迁移表、沙箱水化/提交管线及工具收敛，**严格遵循「先交审、后实施」原则**，在用户与协调者正式批准本 RFC 前，不编写任何工作区同步产品代码。

---

## 4. 目标架构与核心时序

### 4.1 整体架构图

```mermaid
flowchart TB
    subgraph Clients["客户端层"]
        Web["Web SPA (文件浏览 / 会话执行 / 冲突处理)"]
        PC["Desktop / PC Connector (本机目录主权，严禁隐式上云)"]
    end

    subgraph K8s["Kubernetes 无状态多副本 Host 集群"]
        SVC["ClusterIP Service / Ingress (无 Sticky Session)"]

        subgraph PodA["Host Pod A (POD_NAME=host-a)"]
            WsMgrA["WorkspaceCoordinator + Authz"]
            CacheA["安全只读 Blob LRU 缓存 (emptyDir, 0700, 校验 SHA-256)"]
            SbxA["隔离沙箱 / 工作目录 (CubeSandbox MicroVM 或 DinD /workspace, 真实 POSIX)"]
        end

        subgraph PodB["Host Pod B (POD_NAME=host-b)"]
            WsMgrB["WorkspaceCoordinator + Authz"]
            CacheB["安全只读 Blob LRU 缓存 (emptyDir, 0700, 校验 SHA-256)"]
            SbxB["隔离沙箱 / 工作目录 (CubeSandbox MicroVM 或 DinD /workspace, 真实 POSIX)"]
        end
    end

    subgraph Backing["共享持久层 (独立于插件命名空间)"]
        PG["PostgreSQL (workspaces / revisions / blob_refs / leases / conflicts + lease_pool)"]
        S3["S3 / MinIO (<keyPrefix>/workspaces/v1/tenants/<tid>/projects/<pid>/blobs & manifests .g<gen>, If-None-Match, 16MiB 分块)"]
        Vault["PG plugin_encrypted_secrets (仅可选加密存热沙箱 envdAccessToken)"]
        Bak["AgiStackBackup / Restore (PG + S3 强引用闭环备份恢复)"]
    end

    Web --> SVC
    PC -.->|"反向 WS 隧道就地执行，不镜像本地目录"| SVC
    SVC --> WsMgrA
    SVC --> WsMgrB

    WsMgrA <-->|"ACL / 写租约围栏 / CAS 提交 / 冲突分支"| PG
    WsMgrB <-->|"ACL / 读快照 / 接管租约 / 续跑"| PG
    WsMgrA <-->|"增量上传分块 & 清单 / 拉取水化"| S3
    WsMgrB <-->|"按需拉取分块 & 清单 (只读或水化)"| S3
    WsMgrA --> CacheA --> SbxA
    WsMgrB --> CacheB --> SbxB
    WsMgrA -.->|"可选热复用句柄"| Vault
    WsMgrB -.->|"可选热复用句柄"| Vault
    Bak --> PG
    Bak --> S3
```

### 4.2 时序 1：双副本交替执行与跨 Pod 一致读

```mermaid
sequenceDiagram
    participant U as 用户 / 浏览器
    participant A as Host Pod A + 沙箱 A
    participant PG as PostgreSQL (工作区权威 + 租约)
    participant S3 as S3 / MinIO (不可变分块池)
    participant B as Host Pod B + 沙箱 B

    Note over U,B: Turn 1 命中 Pod A (基于 workspace W, head_revision = R)
    U->>A: 发送任务 Turn 1 (session S, workspace W)
    A->>PG: 校验 (tenant,user,project,W) 权限 + 抢占 workspace_leases (owner=pod-a:S, epoch=E1)
    A->>PG: 读取 head_revision = R 的 manifest_sha256
    A->>S3: 拉取缺失分块 -> 校验 SHA-256 -> 水化至沙箱 A /workspace
    A->>A: 在真实 POSIX 沙箱执行 read/write/edit/patch/bash/test (零网络延迟)
    A->>A: 扫描脏差异 (过滤缓存/阻断越界链接与敏感文件/校验配额)
    A->>S3: PUT 新增/变更分块 + 新树清单 manifest(R+1) (If-None-Match: *)
    A->>PG: BEGIN; 校验 lease_epoch=E1 且 head_revision=R; 写 revisions(R+1)+blob_refs; head=R+1; 释放租约; COMMIT
    A-->>U: Turn 1 完成 (返回 workspace_revision = R+1, sync_state = synced)

    Note over U,B: 用户在浏览器浏览文件或发起 Turn 2，经 Service 路由命中 Pod B
    U->>B: GET /workspaces/W/files?path=src/app.rs (或发送 Turn 2)
    B->>PG: 校验权限 -> 读取 head_revision = R+1
    alt 只读浏览
        B->>S3: 按 manifest(R+1) 读取分块 (命中本地校验 LRU 缓存则零 S3 请求)
        B-->>U: 返回与 Pod A 完全一致的 R+1 文件内容
    else 执行 Turn 2
        B->>PG: 抢占 workspace_leases (owner=pod-b:S, epoch=E2 > E1)
        B->>S3: 增量水化 R+1 至沙箱 B /workspace (若热 CubeSandbox 存活且版本一致则直接复连)
        B->>B: 在真实 POSIX 沙箱执行 Turn 2 修改
        B->>S3: PUT 增量分块 + manifest(R+2)
        B->>PG: CAS 提交 head_revision = R+2 (fenced by epoch=E2)
        B-->>U: Turn 2 完成 (workspace_revision = R+2)
    end
```

### 4.3 时序 2：故障中断、租约过期接管与任务续跑 / 显式冲突处理

```mermaid
sequenceDiagram
    participant U as 用户 / 浏览器
    participant A as Host Pod A (中途崩溃)
    participant PG as PostgreSQL (会话 + 工作区围栏)
    participant S3 as S3 / MinIO
    participant B as Host Pod B (接管续跑)

    U->>A: 启动多步任务 (base_revision = R)
    A->>PG: 持有 session_lease(E1) + workspace_lease(WE1)
    A->>A: Step 1 写入文件 A -> 安全检查点提交 R+1 (S3 + PG)
    A->>PG: 记录 Step 2 tool.prepared.v1 (准备写入文件 B)
    Note over A: Pod A 突发 OOM / SIGKILL / 节点宕机 (Step 2 未提交!)
    A--xPG: 心跳中断

    U->>B: 刷新重连 / 点击续跑 (命中 Pod B)
    B->>PG: 检查 session_headers + workspace_leases
    Note over B,PG: 等待旧租约到期 (<= 30s, PG clock_timestamp()) -> 抢占新 epoch WE2
    B->>PG: 读取 workspace head_revision = R+1 + 核对 Step 2 是否有未闭环 tool.prepared.v1
    alt 上一检查点干净 (无未核实脏写入)
        B->>S3: 干净水化 R+1 至新沙箱 B
        B-->>U: 从 R+1 安全续跑后续步骤 (Step 1 成果 100% 保留)
    else 存在 Step 2 未提交脏中断
        B->>S3: 仅水化已验证的 R+1 (绝不假定 Step 2 已落盘)
        B-->>U: 暴露明确恢复态 WORKSPACE_DIRTY_INTERRUPTED + tool_review (由用户确认后继续)
    end
```

---

## 5. 工作区身份、权限边界与概念数据模型

### 5.1 工作区身份与层级契约

解耦 Cloud 工作区身份与宿主机本地路径（`workspace_root` 字符串）及 Desktop `SessionWorkspaceBinding`：

- **四元组全局唯一身份**：`(tenant_id, project_id, workspace_id)` + `owner_user_id`；
- **作用域与可见性**：
  - `private`（默认）：仅 `owner_user_id`（及同租户获显式委派的子任务）可读写；
  - `project_shared`：同 `(tenant_id, project_id)` 下具有 `member`/`admin`/`owner` 角色的成员可读，写入遵循工作区租约与并发契约；
- **会话与任务绑定**：
  - 每个 Cloud 会话在创建或首次绑定工作区时写入不可篡改的 `workspace_id` 关联（并记录 `bound_base_revision`）；
  - 会话分叉（`POST /sessions/{id}/fork`）与子 Agent（Subagent）可选择「共享同一 `workspace_id`（受单写者租约或显式分支保护）」或「零拷贝逻辑派生子工作区（`fork_from_workspace_id`, `fork_from_revision`，共享不可变 S3 分块，零额外字节复制）」。
- **与现有 `workspace_root` 兼容**：在 Cloud 托管工作区模式下，沙箱内规范挂载路径统一为 `/workspace`，不再暴露或依赖各 Pod 不同的宿主机临时目录路径。

### 5.2 权限边界与安全红线

1. **零权限扩张**：
   - 不增加任何 Kubernetes Operator RBAC（无需 PVC/PV/ConfigMap/Secret 写权限）；
   - Host 与沙箱容器保持既有硬化上下文（`runAsNonRoot: true`, `allowPrivilegeEscalation: false`, `cap_drop: ["ALL"]`, `seccompProfile: RuntimeDefault`）。
2. **严格租户与成员隔离**：
   - 所有工作区 API（列表、创建、读树、读文件、提交、冲突解决、删除）每次请求均通过 PG `memberships` 实时核验 `(tenant_id, user_id, role)` 与工作区 ACL；跨租户查询统一返回 `404`/`403` 且不泄露工作区存在性；
   - 平台 `superadmin` 仅保留集群运维/配额治理/故障恢复能力，不得在无审计记录的情况下静默读取或窜改租户私有工作区正文。
3. **宿主机与凭据硬隔离**：
   - 严禁同步宿主机私有目录（`BLOCKED_SYSTEM_ROOTS`、`BLOCKED_HOME_SUBDIRS`、`data_dir/credential-vault`）；
   - 严禁同步 Desktop/PC 外部目录（`agistack.dev-workspace` / `agistack.cloud-edge`）；
   - 扫描提交前严格执行 `O_NOFOLLOW` 路径 containment 校验，拒绝逃逸工作区根的符号链接、硬链接跨界、FIFO/Socket/设备文件；
   - 默认密文/敏感文件守卫：拒绝同步 `.env`、`.env.local`、`.env.*`（`.env.example`/`.env.template` 除外）、`*.pem`、`*.key`、`id_rsa*`、`id_ed25519*`、`credentials.json` 等常见明文凭据文件，命中时向用户返回结构化提示（不静默上传）。
   - 若启用可选的热 CubeSandbox 复连优化，其 `envdAccessToken` 必须加密存储在既有的 PG `plugin_encrypted_secrets`（AES-256-GCM + `record_key` AAD），绝不写入工作区表、S3 对象或日志。

### 5.3 概念存储模型（迁移槽位待评审通过后再分配）

**S3 对象布局（复用 `spec.storage.s3.keyPrefix`，严格按 `(tenant_id, project_id)` 归属作用域 + `storage_generation` 代次隔离）**：

```text
[<key_prefix>/]workspaces/v1/tenants/<tenant_id>/projects/<project_id>/blobs/<blob_sha256>.g<storage_generation>
[<key_prefix>/]workspaces/v1/tenants/<tenant_id>/projects/<project_id>/manifests/<manifest_sha256>.g<storage_generation>.json
```

- **对象键作用域与引用计数作用域 1:1 对齐**：`tenant_id` 与 `project_id` 均经既有 `validate_id` 校验（`1..=128` 位 `[A-Za-z0-9_-]`），与 PG `workspace_blobs` / `workspace_manifests` / `workspace_blob_refs` 主键 `(tenant_id, project_id, ...)` 严格一一对应。任何项目或租户的 GC 均限定在自身前缀内，物理上不可能删除其他项目或租户的相同内容分块，同时从根源消除跨租户 `If-None-Match` 412 去重侧信道并支持按租户/项目前缀干净退场。
- **代次隔离**：每个对象携带单调递增 `storage_generation >= 1`（单块 `<= 16 MiB`，`If-None-Match: "*"` 写一次不可变），用于围栏 GC 物理删除与并发重用（详见第 6.2 节与第 7.2 节）。

**PostgreSQL 概念表结构（独立于插件表，遵循 expand-only）**：

1. **`workspaces`**：PK `(tenant_id, project_id, workspace_id)`；列 `owner_user_id`、`name`、`visibility`（`private|project_shared`）、`head_revision BIGINT NOT NULL DEFAULT 0`、`head_manifest_sha256 TEXT`、`forked_from_workspace_id`、`forked_from_revision`、`quota_max_bytes BIGINT`、`quota_max_files INT`、`used_bytes BIGINT`、`used_files INT`、`status`（`active|archived|deleting`）、`created_at_ms`、`updated_at_ms`。
2. **`workspace_revisions`**：PK `(tenant_id, project_id, workspace_id, revision)`；列 `parent_revision`、`required_gc_state TEXT NOT NULL DEFAULT 'active' CHECK (required_gc_state = 'active')`、`manifest_sha256 TEXT NOT NULL`（**复合 FK `(tenant_id, project_id, manifest_sha256, required_gc_state)` `ON DELETE RESTRICT ON UPDATE RESTRICT` -> `workspace_manifests(tenant_id, project_id, manifest_sha256, gc_state)`**）、`kind`（`checkpoint|turn_commit|user_save|merge|rollback|conflict_branch`）、`session_id`、`operation_id`、`author_user_id`、`replica_id`、`summary_json JSONB`（变更文件数、增删改路径摘要）、`total_bytes BIGINT`、`total_files INT`、`created_at_ms`。
3. **`workspace_manifests` & `workspace_blobs` & `workspace_blob_refs`**（与 S3 对象键共享完全一致的 `(tenant_id, project_id)` 作用域）：
   - `workspace_blobs`: PK `(tenant_id, project_id, blob_sha256)`，列 `storage_generation BIGINT NOT NULL DEFAULT 1 CHECK (storage_generation >= 1)`、`gc_state TEXT NOT NULL DEFAULT 'staging' CHECK (gc_state IN ('staging', 'active', 'deleting', 'deleted'))`、`gc_deleting_since_ms BIGINT`、`byte_len BIGINT NOT NULL`、`s3_object_key TEXT NOT NULL`（精确匹配 `.g<storage_generation>`）、`created_at_ms BIGINT NOT NULL`、`gc_after_ms BIGINT`；唯一约束 `UNIQUE (tenant_id, project_id, blob_sha256, gc_state)`。
   - `workspace_manifests`: PK `(tenant_id, project_id, manifest_sha256)`，列 `storage_generation BIGINT NOT NULL DEFAULT 1 CHECK (storage_generation >= 1)`、`gc_state TEXT NOT NULL DEFAULT 'staging' CHECK (gc_state IN ('staging', 'active', 'deleting', 'deleted'))`、`gc_deleting_since_ms BIGINT`、`byte_len BIGINT NOT NULL`、`s3_object_key TEXT NOT NULL`（精确匹配 `.g<storage_generation>.json`）、`created_at_ms BIGINT NOT NULL`、`gc_after_ms BIGINT`；唯一约束 `UNIQUE (tenant_id, project_id, manifest_sha256, gc_state)`。
   - `workspace_blob_refs`: PK `(tenant_id, project_id, manifest_sha256, blob_sha256)`，列 `required_gc_state TEXT NOT NULL DEFAULT 'active' CHECK (required_gc_state = 'active')`；双复合外键均带 **`ON DELETE RESTRICT ON UPDATE RESTRICT`**：分别指向 `workspace_manifests(tenant_id, project_id, manifest_sha256, gc_state)` 与 `workspace_blobs(tenant_id, project_id, blob_sha256, gc_state)`。数据库层保证只要任一活跃清单仍持有该分块引用，对应分块既不可被删除也不可被切换至 `'deleting'`（仅当清单本身无引用并由 GC 在单事务内先移除其 `workspace_blob_refs` 后，清单与分块方可按序进入 `'deleting'`）。
4. **`workspace_leases`**（单写者围栏表，复用 `session_store_leases.rs` 范式与独立 `lease_pool`）：
   - PK `(tenant_id, project_id, workspace_id)`；列 `lease_owner TEXT`（`replica_id:session_id:turn_id`）、`lease_epoch BIGINT NOT NULL DEFAULT 0`、`base_revision BIGINT NOT NULL DEFAULT 0`、`lease_expires_at_ms BIGINT`（严格用 PG `clock_timestamp()` 计算）、`heartbeat_at_ms BIGINT`、`dirty_hint BOOLEAN NOT NULL DEFAULT FALSE`。
5. **`workspace_conflicts`**（显式冲突记录，绝不静默覆盖）：
   - PK `(tenant_id, project_id, workspace_id, conflict_id)`；列 `base_revision`、`head_revision`、`required_gc_state TEXT NOT NULL DEFAULT 'active' CHECK (required_gc_state = 'active')`、`conflict_manifest_sha256 TEXT NOT NULL`（**复合 FK `(tenant_id, project_id, conflict_manifest_sha256, required_gc_state)` `ON DELETE RESTRICT ON UPDATE RESTRICT` -> `workspace_manifests(tenant_id, project_id, manifest_sha256, gc_state)`**）、`source_session_id`、`conflicting_paths_json JSONB`、`status`（`open|resolved|discarded`）、`created_at_ms`、`resolved_at_ms`。
6. **`workspace_pins`**（显式强引用屏障：进行中的 `AgiStackBackup`、未结束会话、交付物引用），同 RFC 0001 禁止仅靠时间窗口假定；非空 `manifest_sha256` 同样通过活跃态复合外键钉死 `workspace_manifests`，项目/集群级 `backup_snapshot` 屏障同时冻结状态转换与物理删除出箱。
7. **`workspace_s3_gc_queue`**（待物理删除的已淘汰 S3 代次对象出箱表，围栏并发重用与延迟 `DeleteObject`）：
   - PK `(tenant_id, project_id, object_kind, object_sha256, storage_generation)`（`object_kind IN ('blob', 'manifest')`）；列 `s3_object_key TEXT NOT NULL`、`enqueued_at_ms BIGINT NOT NULL`、`last_attempt_ms BIGINT`、`attempt_count INT NOT NULL DEFAULT 0`。
8. **`workspace_session_bindings`**（轻量关联表）：PK `(tenant_id, project_id, session_id)` -> `workspace_id`、`pinned_revision`、`mode`（`read_write|read_only`）。

---

## 6. 单写者契约、版本提交、冲突处理与跨副本读

### 6.1 单写者与并发协作契约

- **默认模式（单写者租约围栏 + 多读者快照隔离）**：
  - 同一时刻同一 `workspace_id` 至多允许 1 个活跃写者持有 `workspace_leases`（通过 `pg_advisory_xact_lock` + `SELECT ... FOR UPDATE` + PG `clock_timestamp()` 获取，复用独立 `lease_pool` 防心跳饥饿，与 `TurnLeaseGuard` 协同心跳并在续租失败时取消本轮写工具）；
  - 任意数量的并发读请求（Web 文件树、内容预览、diff 查看、只读分析会话）直接读 PG 已提交 `head_revision` 或指定 `rev` 对应的不可变 S3 清单与分块，**零写锁竞争、零半写脏读**；
  - 若第二会话在写租约活跃期内请求写入同一工作区：默认返回明确的结构化冲突 **`409 WORKSPACE_LEASE_HELD`**（携带当前持有者的 `session_id`、租约开始时间与 `head_revision`），UI 向用户提供清晰选择：「等待当前任务完成」、「以只读模式查看当前已提交版本」或「基于版本 `R` 一键派生独立分支工作区（零拷贝 Fork）」。
- **并发协作模式（显式启用多分支/乐观提交）**：
  - 允许用户或子 Agent 在显式选择「并行协作」时，各自基于 `base_revision = R` 在独立沙箱水化工作副本；提交时必须携带 `expected_base_revision = R` 走 PG CAS，若期间 `head_revision` 已推进至 `R' > R`，转入第 6.2 节显式冲突协议，绝不静默覆盖他人修改。

### 6.2 版本提交与显式冲突处理

1. **原子提交协议**：
   - **触发时机**：(a) Agent 回合完成（`turn_commit`）；(b) 长任务中的安全工具批检查点（`checkpoint`，可配置如每 N 步或每 60s）；(c) 用户在 UI 手动点击保存（`user_save`）；(d) Pod 收到 `SIGTERM` 进入 `pre-drain` 时对已完成的工具结果执行收尾刷新。
   - **提交步骤（含 GC 墓碑/代次前置围栏，严禁复用正在删除的分块或清单）**：
     1. 在沙箱/本地 POSIX 树内计算相对 `base_manifest` 的增量差异（应用排除缓存规则、路径/符号链接/特殊文件校验、敏感文件守卫、配额校验）；无变更则跳过提交；
     2. 对新增或修改的文件按 `16 MiB` 切块计算 `blob_sha256`，并构造规范化 JCS `WorkspaceManifest` 计算 `manifest_sha256`；
     3. **PG 预占与代次分配（TX0）**：按字典序锁定本次所需的 `(tenant_id, project_id, blob_sha256)` 与 `manifest_sha256` 行（避免死锁）：
        - 不存在 -> 插入 `(gc_state = 'staging', storage_generation = 1)`；
        - 已为 `'active'` -> 清空 `gc_after_ms = NULL`，记录复用代次 `G`（无需重复上传）；
        - 已为 `'staging'` -> 加入同一代次 `G`；
        - 已为 **`'deleting'` 或 `'deleted'`** -> **严禁复用旧 S3 对象（禁止接受旧代次 `412 Identical`）**；确保旧代次键已入 `workspace_s3_gc_queue`，并原子推进至 `(gc_state = 'staging', storage_generation = G + 1, s3_object_key = '...g<G+1>...', gc_deleting_since_ms = NULL, gc_after_ms = NULL)`；
     4. **强制物理上传新代次**：对处于 `'staging'` 的全部分块与清单，按其已分配的精确 `storage_generation` 路径 `.../blobs/<blob_sha256>.g<G>` 与 `.../manifests/<manifest_sha256>.g<G>.json` 执行 `PutObject(..., If-None-Match: "*")`（同代次并发 `staging` 触发 `412` 时须经逐字节与 SHA-256 校验通过）；
     5. **原子提交（Commit TX）**：在单 PG 事务内校验 `lease_owner` + `lease_epoch` 仍有效且 `workspaces.head_revision == expected_base_revision` -> 对本次全部关联的 `workspace_blobs` 与 `workspace_manifests` 执行 `UPDATE ... SET gc_state = 'active', gc_after_ms = NULL WHERE ... AND storage_generation = $G AND gc_state IN ('staging', 'active')`（若任一行因并发 GC 导致影响行数为 0，则**整事务回滚**并回到步骤 3 分配 `G+1` 重新物理上传）-> 插入 `workspace_blob_refs`（活跃态复合外键）、`workspace_revisions(R+1)` -> 更新 `workspaces.head_revision = R+1`、`used_bytes`、`used_files` -> 发送轻量化 `NOTIFY agistack_workspace_sync` 提示（仅含 `{tenant_id, project_id, workspace_id, head_revision}`）。
2. **显式冲突处理（绝不静默覆盖或丢弃工作）**：
   - 当提交发现 `head_revision > expected_base_revision`（或用户在 UI 保存编辑时检测到版本前进）：
     1. 服务端仍先将本次差异对应的不可变分块与清单以 `kind = 'conflict_branch'` 持久保存并登记到 `workspace_conflicts`，确保**任何一方的修改都不会丢失**；
     2. 基于 `(base_manifest, ours_manifest, theirs_manifest)` 做逐路径三路分类：
        - 仅单侧变更路径（无重叠）；
        - 双方同时修改或删改冲突路径（重叠冲突集合 `conflicting_paths`）；
     3. 返回 `409 WORKSPACE_REVISION_CONFLICT` + `WorkspaceConflictDto`（含 `conflict_id`、`base_revision`、`head_revision`、逐路径冲突明细与 diff 入口）；
     4. 仅在用户或受审 Agent 显式发起解决动作（`POST /workspaces/{id}/conflicts/{cid}/resolve`）后，按用户选择（`accept_ours` / `accept_theirs` / `apply_merged_files` / `fork_as_new_workspace`）生成新的线性版本 `head_revision + 1`。

### 6.3 统一工具视图（同步修复当前单 Pod 割裂）

在 W2 下，所有 Cloud 工作区消费者统一围绕同一已水化的真实 POSIX 工作目录（沙箱内 `/workspace` 或受控本地隔离目录）工作：
- 将 `patch`、`worktree`、`agistack.skills-rules`、`agistack.deliverables`（`/changes`, `/revert`）纳入统一的沙箱/工作区抽象，消除当前「`write` 写进沙箱、而 `patch`/`skills-rules`/`deliverables` 读空 `emptyDir`」的单 Pod 割裂；
- 对在容器/沙箱内运行的工具（`agistack-execd`），重新启用完整的 POSIX `FsVersion` 与受控提交核对，并让 `LspHost` 在沙箱或隔离水化目录内保持稳定 `(dev, ino)` 直到租约释放。

---

## 7. 任务续跑、善后 GC、备份恢复、配额大文件与安全缓存

### 7.1 任务续跑与崩溃中断恢复

- **已提交检查点保证连续性**：每次安全工具批边界与回合结束均产出不可变 `workspace_revisions` 检查点；Pod A 崩溃、节点驱逐或沙箱被销毁后，Pod B 在租约过期（默认 `<= 30s`）后接管并水化最新已提交 `head_revision`，已完成的步骤成果 100% 留存，任务从断点无缝续跑。
- **未提交中间写入的诚实暴露（对齐 `docs/recovery.md`）**：若 Pod A 在执行有副作用工具期间遭遇硬 `SIGKILL`，`session_events` 中会出现 `tool.prepared.v1` 但无对应的 `workspace.commit.v1` / `tool.effect.verified.v1`。Pod B 恢复时**严禁假定该未提交写入已生效或自动重放**，而是水化至最后一个已验证的提交版本 `R`，并将该工作区与操作标记为明确可观测态 `WORKSPACE_DIRTY_INTERRUPTED` + 既有 `tool_review` 流程，由用户确认后继续。
- **热 CubeSandbox 复用降级安全**：热沙箱句柄仅存为可丢弃缓存；即使 `CubeSandbox` 控制面短暂不可用或旧 MicroVM 被回收，Pod B 可直接重建沙箱或降级到授权的沙箱提供方并从 S3 重水化相同版本 `R`。

### 7.2 善后 / 垃圾回收（GC）与备份恢复

1. **三阶段墓碑/代次围栏 GC（严格作用域隔离，彻底关闭并发重用窗口）**：
   - **作用域隔离**：每个 `(tenant_id, project_id)` 拥有独立的 S3 前缀与 PG 分块/清单元数据表主键，租户/项目 A 的 GC 物理上绝不触及租户/项目 B 的任何对象；
   - **硬保护集合**：(a) `workspaces.head_revision` 及按租户保留策略锁定的最近 N 个历史检查点（如最近 30 个版本）；(b) 所有 `status = 'open'` 的 `workspace_conflicts.conflict_manifest_sha256`；(c) 活跃 `workspace_leases` 的 `base_revision`；(d) `workspace_pins`（进行中的 `AgiStackBackup` 屏障、活跃会话、交付物锁定）。上述引用均通过活跃态复合外键（`required_gc_state = 'active'`, `ON DELETE RESTRICT ON UPDATE RESTRICT`）锁定对应 `workspace_manifests`（进而锁定 `workspace_blob_refs` -> `workspace_blobs`）；
   - **Stage 1（置墓碑并入出箱，TX1）**：确认无活跃 `backup_snapshot` 屏障、无外键/软引用且满宽限期（无引用 `'active'` 满 24h，或崩溃遗留 `'staging'` 超 `1h` 且无活跃写租约）后：
     - 淘汰旧清单时，在单 PG 事务内先删除该无引用清单的 `workspace_blob_refs`、将其 `workspace_manifests.gc_state` 置为 `'deleting'`（受 `workspace_revisions`/`workspace_conflicts`/`workspace_pins` 活跃态复合外键 `ON UPDATE RESTRICT` 保护），并向 `workspace_s3_gc_queue` 插入 `(tenant_id, project_id, 'manifest', manifest_sha256, old_gen, old_s3_object_key)`；
     - 淘汰无引用分块时，同样在单 PG 事务内将 `workspace_blobs.gc_state` 置为 `'deleting'`（受 `workspace_blob_refs` 活跃态复合外键 `ON UPDATE RESTRICT` 保护），并向 `workspace_s3_gc_queue` 插入 `(tenant_id, project_id, 'blob', blob_sha256, old_gen, old_s3_object_key)`；
   - **Stage 2（物理删除旧代次 S3 对象）**：GC 消费 `workspace_s3_gc_queue`（执行前再次确认无活跃 `backup_snapshot` 屏障），仅删除队列记录中精确指向的 `.g<old_gen>` S3 对象；即使并发提交在同一时刻重用了相同内容并创建 `.g<old_gen+1>`，或本删除请求因网络抖动延迟送达，也绝不会误删新代次对象；
   - **Stage 3（清理出箱并落定 `'deleted'`，TX2）**：仅当 S3 确认 `.g<old_gen>` 物理删除后，移除 `workspace_s3_gc_queue` 记录，并将仍处于 `(gc_state = 'deleting', storage_generation = old_gen)` 的主表行更新为 `gc_state = 'deleted'`（保留单调 `storage_generation` 水位线，确保未来重传必然递增代次并执行完整物理上传）。
2. **`AgiStackBackup` / `AgiStackRestore` 无缝协同**：
   - 工作区元数据在 PG，不可变分块与清单在 `<spec.storage.s3.keyPrefix>/workspaces/v1/tenants/<tenant_id>/projects/<project_id>/`；
   - 因每个分块严格 `<= 16 MiB`，远小于 `AgiStackBackup` 的 `DEFAULT_TRANSFER_MAX_OBJECT_BYTES = 512 MiB` 上限，大文件工作区也能 100% 通过流式校验与备份；
   - 备份前在 `workspace_pins` 写入 `backup_snapshot` 屏障行（同时冻结 `'active' -> 'deleting'` 转换及 `workspace_s3_gc_queue` 物理 S3 删除），发布 `manifest.json` 前核验所有被活跃工作区/检查点引用的精确 `.g<storage_generation>` S3 分块与清单均已落入备份清单；
   - `AgiStackRestore` 静默恢复后，自动清理陈旧的 `workspace_leases`、遗留 `backup_snapshot` 屏障与热沙箱缓存句柄（保留 `storage_generation` 与 `workspace_s3_gc_queue` 一致状态），集群拉起后任意副本均可直接从恢复后的 PG + S3 水化精确版本。

### 7.3 配额与大文件处理

| 配额维度 | 建议默认值（可按租户/套餐在 PG 配置） | 超限行为（Fail-Closed） |
| :--- | :--- | :--- |
| **单文件逻辑大小上限** | `64 MiB`（软警告 `16 MiB`；按 `16 MiB` 切块存入 S3 适配 `MULTIPART_PART_SIZE_BYTES` 与备份上限） | 提交/上传前拒绝并返回 `413 WORKSPACE_FILE_TOO_LARGE`（建议改用 S3 附件或外部对象引用） |
| **单工作区逻辑总大小** | `1 GiB`（不含被排除的本地临时构建缓存） | 拒绝提交并返回 `413 WORKSPACE_QUOTA_EXCEEDED`（返回已用字节、增量字节与配额上限） |
| **单工作区文件数上限** | `20,000` 文件（单目录深度 `<= 64`、路径长度 `<= 1024` 字节） | 拒绝提交并返回 `413 WORKSPACE_FILE_COUNT_EXCEEDED` |
| **保留历史快照数** | 默认保留最近 `30` 个检查点（用户显式里程碑可加星钉住，最多 `10` 个） | 超出自动按 FIFO 释放最旧非钉住版本引用进入 GC |
| **大文件高效增量** | 超过 `16 MiB` 的文件采用定长（`16 MiB`）或内容定义分块（CDC），Manifest 仅记录有序 `chunks: [{sha256, len}]` | 局部修改大文件仅上传变化分块，水化与跨 Pod 读取按需流式拼接，避免整文件 OOM |

### 7.4 安全缓存与用户可见状态

1. **Pod 本地安全缓存规范**：
   - 只读 Blob 缓存目录位于 Pod `emptyDir` 下私有子目录（权限 `0o700`，文件 `0o600`），严格以 `blob_sha256` 寻址，设置硬容量上限（如默认 `512 MiB` LRU 自动淘汰）；
   - **强权限前置**：任何读请求必须先通过 PG 核验当前用户对该 `(tenant_id, project_id, workspace_id)` 的读权限并从其 Manifest 取得 `blob_sha256`，才允许查询本地缓存；禁止客户端直接传 `blob_sha256` 绕过鉴权探针命中跨租户缓存；
   - **读回校验**：从本地缓存或 S3 读取分块进入水化目录前必须校验 `sha256` 匹配，防本地损坏；
   - **工作树生命周期清理**：每租约水化目录按 `(tenant_id, workspace_id, lease_epoch)` 独立隔离，租约释放、沙箱销毁或 Pod 优雅退出时立即清理，零跨租户磁盘残留。
2. **清晰的用户可见状态模型（`WorkspaceSyncStatusDto`）**：
   - 任何工作区视图和会话栏向用户明确展示：
     - `workspace_id`、`name`、`head_revision`、`last_committed_at_ms`；
     - `sync_state`: `synced`（已提交且跨副本一致）| `hydrating`（正在准备/水化工作区）| `editing`（本会话持有写租约进行中）| `committing`（正在保存新版本）| `locked_by_other`（其他任务写入中，显示持有会话）| `conflict`（存在待解决冲突分支，展示冲突路径数与解决入口）| `interrupted`（上次执行中断存在未核实写入，引导核对）| `quota_exceeded`（超出配额）；
     - `quota`: `{ used_bytes, max_bytes, used_files, max_files }`。

---

## 8. 与插件期望状态（RFC 0001）的区别与共享基础设施

**核心架构红线：绝不将「插件持久化与同步（RFC 0001）」与「Agent 工作区多副本同步（RFC 0002）」混为一个同步协议。**

| 对比维度 | 插件持久化与同步（RFC 0001） | Agent 工作区多副本同步（RFC 0002） |
| :--- | :--- | :--- |
| **作用域与归属** | 平台 / 集群 / Profile 级（`(project_id, profile_name)`） | 租户 / 用户 / 项目 / 工作区级（`(tenant_id, project_id, workspace_id)`） |
| **写权限主体** | 仅平台 `superadmin`（经同一 Host 受控写入链路） | 租户内获授权用户 / Agent 会话（严格租户 ACL 隔离） |
| **内容性质与变更频率** | 低频、不可变、Ed25519 签名验证的代码与前端包（`.agipkg`） | 高频、可变、用户/Agent 业务源码与文件树 |
| **副本同步模型** | **全量副本扇出收敛（Fan-out to ALL Pods）**：所有健康副本都必须同步至相同 `desired_revision` | **按需单写者水化 + 多副本快照读（On-demand Checkout）**：只有执行该任务的 1 个 Pod/沙箱水化工作树，其余 Pod 不预拉全部租户工作区 |
| **就绪探针关系** | 新 Pod 必须追平插件期望态才允许 `/ready = 200`（决策 U3） | **严禁阻塞 Pod `/ready`**（单租户工作区异常或大文件水化绝不能拖垮整集群 Pod 扩容与健康检查） |
| **冲突模型** | 集群级单调 `desired_revision` CAS（冲突直接 `409` 重试），无三路文件合并 | 写租约围栏 + 显式 `conflict_branch` 持久快照 + 逐路径三路冲突展示与用户解决 |
| **隔离与协议边界** | 独立 PG 表 `plugin_*`、S3 前缀 `plugins/v1/`、频道 `agistack_plugin_sync` | 独立 PG 表 `workspace*`、S3 前缀 `workspaces/v1/`、频道 `agistack_workspace_sync` |
| **共享基础设施（仅限底座复用）** | 共用同一 PostgreSQL 集群与独立 `lease_pool` 围栏模式；共用同一 S3/MinIO 桶、`keyPrefix`、`If-None-Match: *` 与 16 MiB 分片/重试配置；共用 `AgiStackBackup`/`AgiStackRestore` PG+S3 管线与 `POD_NAME` 副本标识 | 同左（底层存储与备份管线统一运维，上层领域模型、权限与状态机完全解耦） |

---

## 9. 合成文件验收方案与分阶段路线图（评审通过后启动）

### 9.1 合成数据验收矩阵（严禁使用真实用户项目或付费资源）

所有验收使用完全隔离的本机测试 PG Schema、临时 MinIO/Mock S3 桶、受控模拟模型与程序生成的合成测试文件集（例如 `synth-ws/`：含 UTF-8 源码 `src/main.rs`、文档 `README.md`、多块二进制样本 `data/sample-20m.bin`、应被排除的缓存 `node_modules/pkg/index.js` & `target/debug/out`、非法符号链接 `evil-link -> /etc/hosts`、非法凭据样本 `.env`）：

| 编号 | 验收场景 | 验证步骤与通过硬标准 |
| :--- | :--- | :--- |
| **WS-ACC-1** | **双副本交替运行与同一版本延续** | 启动隔离 Pod A (`18101`) 与 Pod B (`18102`) 共享测试 PG+MinIO、各自独立空 `--workspace`。Turn 1 命中 Pod A 创建 `src/main.rs` 与 `README.md` 并提交 `rev=1` -> Turn 2 命中 Pod B 编辑 `src/main.rs`、通过 `patch` 修改 `README.md` 并提交 `rev=2` -> Turn 3 命中 Pod A 读取两文件并追加测试提交 `rev=3`。验证每步 `head_revision` 严格单调一致，内容字节级吻合且 `node_modules/`/`target/` 未上传 S3 |
| **WS-ACC-2** | **跨 Pod 一致读同一已提交状态** | 在 Pod A 提交 `rev=2` 后，直接向 Pod B 发起文件树、文件内容（含 20 MiB 多块文件校验 SHA-256）与 `rev=1..2` diff 查询，全部返回 `200 OK` 且内容与 Pod A 完全一致 |
| **WS-ACC-3** | **保存后 Pod 重启与扩容** | 提交 `rev=3` 后停止 Pod A 并清空其 `--workspace` 与缓存目录再重启；同时启动全新空白目录 Pod C (`18103`) -> 直连 Pod A 与 Pod C 读取并继续 Turn 4，验证 `rev=3` 完整恢复且可继续提交 `rev=4` |
| **WS-ACC-4** | **故障中断与任务复续** | 在 Pod A 上执行两步任务：Step 1 达成检查点 `rev=4`；Step 2 写入 `tool.prepared.v1` 后强制 `SIGKILL` 杀死 Pod A -> 等待租约超时（验证 PG `clock_timestamp()` 过期）-> 在 Pod B 发起任务恢复：验证 `rev=4` 成果 100% 保留、Step 2 未提交写入明确呈现为 `WORKSPACE_DIRTY_INTERRUPTED` + `tool_review`（绝不伪装成功或静默重放），确认后可在 Pod B 续跑并提交 `rev=5` |
| **WS-ACC-5** | **并发写入与显式冲突处理** | 场景 A（单写者租约）：Pod A 持有写租约期间，Pod B 同工作区写请求返回 `409 WORKSPACE_LEASE_HELD` 并含持有会话信息；场景 B（乐观分支并发）：两会话同基于 `rev=5` 分别修改同一路径 `src/main.rs`，先提交者推进至 `rev=6`，后提交者不覆盖 `rev=6` 而是落盘 `conflict_branch` 并返回 `409 WORKSPACE_REVISION_CONFLICT` + 冲突路径清单；经显式解决后产生 `rev=7` 且两份内容全程无丢失 |
| **WS-ACC-6** | **安全隔离、配额与外部目录零越界** | 验证租户 B 读取/写入租户 A 工作区全返回 `403/404`（不泄露存在性且无法通过 `blob_sha256` 撞库本地缓存）；验证 `evil-link -> /etc/hosts` 与 `.env` 被提交拦截；验证超配额大文件返回 `413 WORKSPACE_QUOTA_EXCEEDED`；验证 Desktop/PC Connector 模拟目录从未出现在 S3 `workspaces/v1/` 前缀下 |
| **WS-ACC-7** | **清晰用户可见状态与备份恢复** | 验证 API/UI 准确渲染 `synced` / `editing` / `locked_by_other` / `conflict` / `interrupted` / `quota_exceeded` 状态与配额条；在独立临时环境演练 PG + S3 备份 -> 修改工作区至 `rev=8` -> 静默恢复至 `rev=5` 备份点 -> 验证陈旧租约已清空且新副本恢复精确 `rev=5` 内容 |

### 9.2 分阶段实施路线图（须待本 RFC 评审批准后再启动）

1. **W-Phase 1（持久层与快照原语）**：PG 工作区表迁移（独立新编号，不与插件或门户迁移冲突）+ `S3WorkspaceBlobStore`（16 MiB 分块、`If-None-Match: *`、清单校验）+ `PgWorkspaceStore` 与租约围栏单元测试。
2. **W-Phase 2（水化引擎、扫描守卫与单写者协调器）**：POSIX 树增量扫描器（缓存排除、`O_NOFOLLOW`、符号链接/特殊文件/明文凭据拦截、配额校验）、增量水化器、安全只读 Blob LRU 缓存与单写者提交/冲突分支状态机。
3. **W-Phase 3（沙箱与工具统一接入）**：打通 `SessionSandboxManager`（CubeSandbox + DinD）水化/提交钩子与可选加密热复连；统一 `agistack.tools-workspace`（含 `patch`/`worktree`）、`skills-rules`、`deliverables` 到统一工作区视图；接入 `TurnLeaseGuard` 与中断恢复 `WORKSPACE_DIRTY_INTERRUPTED`。
4. **W-Phase 4（API、ts-rs 契约与 Web UI）**：暴露工作区管理、文件浏览、冲突解决与状态 API，生成 `@agistack/*` DTO，Web UI 呈现工作区同步态、写租约占有、冲突解决向导与配额提示。
5. **W-Phase 5（Operator 备份恢复集成与双副本验收）**：接入 `backup-exec`/`restore-exec` 工作区屏障与恢复后租约清洗；落地独立合成文件双副本及临时 Kind 验收套件。

---

## 10. 提请评审确认的关键决策项（WD1–WD5）

在启动任何工作区实施代码前，请审阅并确认以下 5 项设计选择（括号内为本 RFC 推荐项）：

1. **WD1 — 核心持久化策略（推荐：策略 W2）**：是否确认采用「S3/MinIO 16 MiB 内容寻址分块快照 + PG 权威元数据/单写者围栏租约 + 沙箱/本地真实 POSIX 按需水化」，否决每工作区 PVC（W1）与 FUSE-over-S3（W4），并将 Git 远端集成（W3）留作未来应用层可选能力？
2. **WD2 — 默认并发写作语义（推荐：默认单写者租约 `409 WORKSPACE_LEASE_HELD` + 一键派生分支工作区，可选显式并发冲突分支）**：同一工作区被另一会话并发写入时，是否默认采用严格单写者围栏并引导用户「等待 / 只读 / 派生分支」，而非默认放开无锁多写？
3. **WD3 — 敏感文件与缓存默认策略（推荐：默认阻断 `.env*`/`*.pem`/`*.key` 明文凭据同步 + 默认排除 `node_modules`/`target`/`.venv` 等构建缓存）**：是否同意对常见明文凭据文件采用 Fail-Closed 拦截（允许 `.env.example` 等模板），且不将构建产物同步至 S3？
4. **WD4 — 默认配额基线（推荐：单文件 64 MiB、16 MiB 分块、单工作区 1 GiB / 20,000 文件、保留最近 30 个检查点）**：该默认配额与 `AgiStackBackup` 512 MiB 单对象上限是否符合预期，或需调整默认值？
5. **WD5 — 热 CubeSandbox 句柄复连优先级（推荐：W-Phase 3 作为可选加速项，不作为正确性前提）**：是否确认工作区正确性 100% 建立在 PG+S3 已提交快照上，CubeSandbox 热复连仅作为可选性能优化且 `envdAccessToken` 必须经 `plugin_encrypted_secrets` 加密保存？
