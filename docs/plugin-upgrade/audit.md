# AGI Stack 全插件架构审计

[目标架构](architecture.md) · [分阶段迁移计划](migration.md) · [双版本试点](phase-1.md) · [此前审计](../plugin-architecture-audit.md) · [既有设计](../plugin-architecture-design.md) · [既有改造说明](../plugin-architecture-implementation.md) · [计划审批迁移](phase-2.md) · [模型与执行迁移](phase-3a.md) · [工作区与进程迁移](phase-3b.md) · [业务记录与调度迁移](phase-4a.md) · [Bot 与桥接迁移](phase-4b.md) · [交付验收](phase-5.md) · [持续运行](soak.md)

> 这份审计记录阶段 0 实施前的行为。复现数据保留原始结果，源码链接指向对应模块，部分实现已更新。修复范围、回退限制和复测入口见[分阶段迁移计划](migration.md)。

**22 个第一方包均能在满足依赖后安装并激活。当前架构仍无法保证所有包独立交付业务逻辑，也无法保证升级期间旧任务持续可用。** 本轮用[离线签名市场用例](../../tests/e2e/plugin_market.mjs#L79)验证了安装顺序和全部激活。18 个 Wasm 包中，14 个通过 `delegate_service!` 选择编译进 Host 的业务服务。前端启动图和资源授权也只保留一个当前版本。

优先修复四个已复现的问题。Cloud 使用 PostgreSQL 时计划模式写入失败。插件更新后，较早的工作流审批仍在数据库里，用户却无法完成审批。LSP 在线更新报告成功但失去连接，更新已停用的 LSP 又会将它重新启用。之后再用计划审批验证前后端两版共存。

## 范围和读法

本次对照本地 `agi-demos` 和 `~/github/deepseek-harness`。保留旧文档的历史结论，按当前清单和实际构建入口重查。分析覆盖插件清单、后端和界面入口、公共契约、权限、工具与事件、状态和清理路径、Host 接线、Web 装配、Electron 与已有测试。对每个插件追踪关键业务路径，未对每一条业务分支逐行或逐路由验收。

- **实测**指本轮使用临时目录、临时签名或独立数据库实际运行所得。自定义实验的步骤见下文。没有改动业务代码、真实 Profile 或线上服务。
- **源码**说明能从实现确认的约束。涉及未来双版本并发的后果属于设计风险。各插件小节中的“验证”“扩展”描述拟补的测试，不能计入已通过结果。
- **优先级**按当前用户影响和目标依赖划分。P0 阻断现有核心路径或破坏明确的停用选择，P1 是已复现的可用性故障或双版本的必要前置，P2 用于长尾恢复、资源与体验优化。

| 优先级 | 发现及证据 | 影响 | 对应处理 |
| --- | --- | --- | --- |
| P0 | Cloud 的计划模式请求在 PostgreSQL 环境连续返回 409，实测 | 用户无法进入计划模式，重试无效 | 阶段 0 统一会话与业务状态归属 |
| P0 | 工作流更新后第 51 条待审批记录无法批准，实测 | 已经接收的工作无法继续，重启不能恢复 | 阶段 0 按 ID 恢复，4A 固定定义与运行版本 |
| P0 | 显式更新已停用插件并写入新制品时会重新启用，LSP 实测 | 用户此前的停用选择被改变，辅助进程可重新启动 | 阶段 0 分离安装内容与启用意图 |
| P1 | 在线升级 LSP 后连接失败，任务仍为 done，实测 | 工具可能不可用，单看安装结果无法发现 | 阶段 0 检查就绪与回滚，3B 改连接标识 |
| P1 | 14 个委托服务依赖 Host 构建，审批续跑文案改动未改变 Wasm，实测与源码 | 只发插件包不能更新这些业务逻辑 | 阶段 1 建公共端口，2 至 4 分批迁出 |
| P1 | 替换后旧资源请求返回 404，注册和 SDK 只跟随当前实例，实测与源码 | 旧任务刷新、延迟加载、审批、续写和取消需重新设计 | 阶段 1 固定任务与版本，2 跨端验证 |
| P1 | 调度、桥接、审批与存储的所有权粒度不一致，源码 | 两个版本若直接并行，可能重复派发、误取消或覆盖新状态 | 阶段 2 和 4 实施条件提交、单一领取和回执核对 |
| P2 | 模型持久化、记忆索引和工作区布局局部成功时缺少独立反馈，源码 | 重启前后状态或用户看到的结果可能不同 | 各批次分别验证持久化、检索与界面恢复 |

## 可复现的关键发现

### 1. Cloud 写入计划模式失败

**实测。** 用同一套签名包 `llm-router 0.2.4`、`agent-runtime 0.2.5`、`plan-todo 0.2.4` 和本地模型，分别启动回环 SQLite Cloud 和 PostgreSQL 16 加 MinIO 的 Cloud。每个环境各建两个独立会话，串行执行下列操作。下表只计一次独立复测，不叠加重复运行。

| 操作 | SQLite | PostgreSQL + MinIO |
| --- | --- | --- |
| 创建会话，再读当前模式 | 两个会话均为 200、execute | 两个会话均为 200、execute |
| 每会话连续两次设置 plan | 4 次均为 200、plan | 4 次均为 409、concurrently modified |
| 再读当前模式 | 两个会话均为 plan | 两个会话均为 execute |
| 对上述会话查存储 | 本地各有一条会话头和计划记录 | PG 有两条会话头，本地对应会话头和计划记录均为零 |

**复验。** 用[临时 Cloud 助手](../../tests/e2e/lib/scenario_helpers.mjs)和[签名包助手](../../tests/e2e/lib/signed_packages.mjs)创建隔离 Profile，分别配置两种存储。按管理员登录，在 `POST /api/v1/p/agistack.agent-runtime/sessions` 取得会话 ID。对 `/api/v1/p/agistack.plan-todo/sessions/{id}/mode` 顺序执行 GET、两次 PUT 和 GET，PUT 正文为 `{"mode":"plan"}`。用同一租户和项目核对新会话。另以独立租户 owner 复查，结果一致。

**定位。** [Cloud 会话](../../apps/host/src/storage_wiring.rs#L239)使用 PG，[Host 注入的业务状态和调度](../../apps/host/src/main.rs#L367)仍使用 SQLite。[计划端口](../../apps/guest-adapters/src/lib.rs)经[适配器](../../apps/host/src/wiring.rs#L231)调用[本地归属查询](../../crates/storage-sqlite/src/state_store.rs#L22)。它找不到会话头，[写入返回 false](../../crates/storage-sqlite/src/state_store.rs#L164)，[路由映射为 409](../../plugins/agistack.plan-todo/backend/src/routes.rs#L85)。此次没有并发写入。待办和目标的类似校验需要单独复测，不能据此判断所有 Cloud 状态都失败。

修复要保留租户、项目和会话归属校验，将条件更新放到权威数据源。避免为消除 409 而取消检查或复制不受约束的本地会话头。

### 2. LSP 更新完成后断开，停用状态也会改变

**实测两次。** 每次使用新的 Desktop Profile，关闭默认补装，安装已签名的 `dev-workspace` 和 `mcp`。复制 `agistack.lsp`，仅把清单版本分别设为 0.2.1、0.2.2 和 0.2.3，以同一临时发布者打包签名。辅助程序来自同一构建。初次安装固定路径的 0.2.1，再按[升级用例](../../tests/e2e/plugin_ui_upgrade.mjs#L94)更换该路径的包并执行 `POST /api/v1/plugins/agistack.lsp/update`，等待任务完成。

| 步骤 | 任务或操作 | GET /api/v1/p/agistack.lsp/status |
| --- | --- | --- |
| 安装 0.2.1 | done | 200，connected 为 true |
| 活动状态更新至 0.2.2 | done | 200，connected 为 false，错误为 connection_failed |
| 等待 1.5 秒再查询 | 无额外操作 | 仍然断开 |
| 通过 toggle 明确停用 | 停用成功 | 503 |
| 停用期间更新至 0.2.3 | done | 200，connected 再次为 true |

两次均复现。该实验只检查连接和启停，没有调用语言服务器操作，不能把 connected 等同于定义跳转成功。

**定位。** [MCP 管理器](../../crates/mcp/src/manager/sidecar.rs#L26)按服务名拒绝重复连接。新实例[先尝试连接](../../crates/plugins/src/execution/mcp_sidecar/live.rs#L69)，[失败可仅记录到状态](../../crates/plugins/src/execution/mcp_sidecar/live.rs#L139)，旧版在[提交后才清理](../../crates/runtime/src/host_api/lifecycle.rs#L181)。这是与复现相符的冲突路径，外部状态只报告通用错误，未单独采集底层 RPC 错误。Browser 和 CUA 共用机制，尚未分别复现同名升级。

另一个问题有直接代码依据。[显式更新](../../crates/plugins/src/lifecycle/install.rs#L143)进入与安装共享的流程，原先会[强制启用](../../crates/plugins/src/lifecycle/install.rs#L577)并[挂载候选](../../crates/plugins/src/lifecycle/install.rs#L667)。[默认补装](../../crates/plugins/src/lifecycle/install.rs#L508)对停用项的保护只覆盖 `only_missing`。[相同来源、版本和摘要的非强制更新](../../crates/plugins/src/lifecycle/install.rs#L536)可提前返回。建议更新保留原有启停和授权，激活失败要保留已有可用版本。

### 3. 修改业务行为不一定改变 Wasm

**编译对照。** 在独立源码副本中先构建 `agistack-plan-todo`，只修改 [routes.rs 的审批续跑文案](../../plugins/agistack.plan-todo/backend/src/routes.rs#L189)，使 `lib.rs` 触发重新编译，保持路径和编译选项相同。两次产物均为 359,065 字节，`cmp` 逐字节相同。

```sh
cargo build --locked --release --no-default-features \
  --target wasm32-unknown-unknown -p agistack-plan-todo --lib
```

[打包器](../../apps/host/src/plugin_cli/project/toolchain.rs#L36)使用同类目标和特性。[Guest](../../plugins/agistack.plan-todo/backend/src/guest.rs#L1)用[SDK 宏](../../crates/plugin-sdk/src/lib.rs#L90)选择服务，[业务路由](../../plugins/agistack.plan-todo/backend/src/lib.rs#L7)受 `in-host` 控制。此实验只比较编译产物，不能推出任意包的每个行为都受宿主限制。

### 4. 旧界面制品在切换后不可重新获取

**实测。** 使用[现有签名 UI 夹具](../../tests/e2e/plugin_ui_upgrade.mjs#L19)生成同 ID 的 V1、V2 声明式包。仅复用 `agistack.memory-graph` 标识，未用它替代真实记忆业务验收。独立 Desktop Host 经 IPC 鉴权，读取 `/api/v1/ui/boot-graph` 首个模块地址、`/api/v1/ui/assembly` 激活标识，并直接向 Host 请求资源，绕过浏览器本地缓存。

| 时点 | V1 模块 | V2 模块 | 其他观察 |
| --- | --- | --- | --- |
| V1 已安装 | 200 | 尚未安装 | 保存 V1 资源地址 |
| 切换到 V2 | 404 | 200 | 同 ID 在启动图中只有一条记录 |
| 显式允许降级并恢复原包 | 200 | 404 | V1 内容摘要与原来一致，激活标识已经变化 |

这与[只为当前模块供给资源](../../crates/api/src/client_assets.rs#L116)及[启动图拒绝重复 ID](../../apps/web/src/host/clientBootGraph.ts#L50)相符。浏览器已缓存的脚本不一定立即失效，旧包的未缓存分块和刷新恢复仍缺少保障。


### 5. 工作流升级后，较早的待审批任务无法继续

**实测。** 在隔离的 Desktop 和 SQLite 环境中安装签名的 `agent-runtime` 和 `workflows 0.2.2`。注册只含一个 `approval_gate` 的工作流，创建 51 次处于 `awaiting_approval` 的运行。把清单版本改为 0.2.3，在源码副本里重编 Wasm，再重新打包签名。更新任务返回 `done`，查询当前版本为 0.2.3。

按 `workflow_runs.created_at_ms` 从新到旧编号。先批准第 51 条，再批准第 50 条。前者返回 409 和 `approval unavailable or stale`，后者返回 200 和 `completed`。只读查询确认最早一条仍为 `awaiting_approval`，本次没有丢失数据库行。

| 独立对照 | 能完成审批 | 无法完成审批 |
| --- | --- | --- |
| 同一实例连续创建 101 条 | 第 100 条 | 第 101 条 |
| 重启、停用后启用、同版本重装，各自复测 | 第 50 条 | 第 51 条 |
| 0.2.2 升级至 0.2.3 | 第 50 条 | 第 51 条 |

**复验。** 在已授权会话中向 `/api/v1/p/agistack.workflows/workflows` 提交下列定义，随后向其子路径 `/boundary/run` 逐次 POST 仅包含 `session_id` 的对象。记录每次响应的 `run_id` 和首步 `output` 中的 `approval_call_id`。升级后对同一运行入口提交原会话及 `decision`，包含这两个原值和 `approve: true`。要保留不同的创建时间，并在第一次决议前确定排序。

```json
{"id":"boundary","name":"approval records","steps":[{"kind":"approval_gate","id":"confirm","prompt":"Continue?"}]}
```

**定位。** [激活恢复](../../plugins/agistack.workflows/backend/src/service.rs#L95)只读取最近 50 条。[SQLite 查询](../../crates/storage-sqlite/src/state_store/workflows.rs#L45)对整个本地库排序，不按会话、工作流或状态过滤，保存时会更新排序时间。其他会话已完成的运行也可能挤掉待审批记录。[决议](../../plugins/agistack.workflows/backend/src/service/checkpoint.rs#L143)只查询内存，[保存](../../plugins/agistack.workflows/backend/src/service/checkpoint.rs#L122)又截断到 100 条。把展示列表当作可操作任务的全集导致了两个不同的失效边界。修复应按 ID 查询原始记录、复核归属并原子消费决议，单纯调大上限仍会复现。

另做负对照时，只改外层清单版本且保留旧 Wasm，激活因清单不匹配失败并报告回滚。上表的跨版本实验已重新编译，排除了这种失败。

## 从包到运行实例

### 交付边界

以 `plugins/*/agistack-plugin.toml` 的实际 `runtime.kind` 和编译入口统计。下表省略 `agistack.`，分组互斥。数目描述当前交付形态，不代表完整业务独立度。

| 数量 | 交付方式 | 插件与关键约束 |
| --- | --- | --- |
| 14 | Wasm 委托宿主服务 | `agent-runtime`、`llm-router`、`plan-todo`、`workflows`、`orchestration`、`bot`、`bot-acp`、`bot-agent-bridge`、`memory-graph`、`dev-workspace`、`tools-workspace`、`skills-rules`、`ptc-wasm`、`mcp`。具体服务仍由 Host 构建提供 |
| 4 | 包内 Wasm 实现 | `plugin-tools`、`deliverables`、`observability`、`subagent-team`。可更新包内逻辑，仍依赖管理事件、持久化、Agent 或 Harness |
| 3 | MCP | `browser`、`cua`、`lsp`。清单决定启动方式，机器上实际启动的程序还需独立核验 |
| 1 | 声明式 | `rightbar`。通过布局、插槽和界面入口交付，需与宿主侧的标签、浮窗和状态恢复共同验证 |

三种核对方式得到相同的 14 个委托服务。清单要求 `event:request:host.service.*`，Guest 使用 `delegate_service!`，且 [Host 构建](../../apps/host/Cargo.toml#L14)启用对应后端的 `in-host` 特性。它们的代码位于插件目录中，业务实现随 Host 交付。此结论只涉及委托部分，包内其他内容仍可变化。

前端另按入口核对。14 个插件有 `ui/` 目录，其中 12 个清单声明 `ui/client.mjs`。[技能与规则](../../plugins/agistack.skills-rules/agistack-plugin.toml#L159)和[工作流](../../plugins/agistack.workflows/agistack-plugin.toml#L135)的视图与插槽为空，两者的业务组件依赖 Web 侧导入。有模块入口的 12 包也要分别核对实际加载的 Provider 和依赖。另 8 包没有独立 UI 目录，需通过工具、协议或调用它们的界面验证。

[Desktop](../../profiles/desktop.yaml#L5)默认列出模型、Agent、工作区工具、右栏和开发工作区五项。[Cloud](../../profiles/cloud.yaml#L5)少开发工作区，[Headless](../../profiles/headless.yaml#L5)再少右栏。[ACP](../../apps/host/src/wiring.rs#L36)共用 Headless 清单。默认补装集合和全部可安装包是两个口径。Desktop 的终端或设备用例不能直接外推到 Cloud。

另核对[内置目录的四个样例](../../crates/plugins/src/builtin_catalog.rs#L37)、QuickJS、旧格式导入与会话动态插件，不把它们重复算入 22 包。QuickJS [预检并绑定受限调用](../../crates/plugins/src/execution/package.rs#L55)，[磁盘包的 WS 检查](../../crates/plugins/src/manifest.rs#L30)限定在带有受限双向服务的 Wasm 模块。移走 Agent 或终端服务前必须先让 SDK 有等价的受限流接口。仅改清单或开放任意本机模块加载无法满足约束。

### 生命周期和状态

- **来源与安装。** [市场预览](../../crates/plugins/src/market_packs/plan.rs#L48)会读取已知清单和宿主服务契约。遇到能力有多个候选时不自行挑选。[批量安装](../../crates/plugins/src/market_packs.rs#L224)复核预览摘要后分别执行任务。[签名策略](../../crates/plugins/src/agipkg/policy.rs#L128)和权限检查必须保留。按包串行能约束变更顺序，但相关包切换还需要统一的提交点。
- **多实例。** [实例存储键](../../crates/plugins/src/lifecycle/instances.rs#L43)区分 Profile、包、别名行和实例键。[更新逻辑](../../crates/plugins/src/lifecycle/install/intent.rs#L24)会拒绝冲突行。别名用于隔离多个逻辑安装，不能给同一安装的旧任务指明其原制品。
- **替换与回收。** [安装流程](../../crates/plugins/src/lifecycle/install.rs#L602)围绕单个安装目录暂存备份，按依赖关系拆卸并[重新挂载依赖方](../../crates/plugins/src/lifecycle/install.rs#L674)。[安装记录](../../crates/plugins/src/lifecycle/install.rs#L693)保存上一版本号。[运行时](../../crates/runtime/src/host_api/lifecycle.rs#L162)先发布注册表再清理旧实例。此设计保护准备失败时的原视图，未给仍在执行的旧任务保留完整环境。更新一个提供方也可能触发未改动的依赖方重新激活。
- **调用和授权。** [ScopedHostApi](../../crates/runtime/src/scoped_api.rs#L72)会复核设置归属和有效授权。[动态路由](../../crates/api/src/dynamic_router.rs#L25)可检查客户端所见代次是否仍为当前代次。[工具发现](../../crates/harness/src/runtime/step_hooks.rs#L138)按模型步骤刷新。应保留每次授权复核，同时将提供者选择固定在已接收的工作上。否则同一回合前后步骤可能得到不同实现。
- **临时插件。** [会话管理器](../../crates/plugins/src/session_plugins.rs#L163)按租户和会话在内存保存修订，[批准时](../../crates/plugins/src/session_plugins.rs#L361)替换同 ID 的挂载，前端有[会话范围的加载和清理](../../apps/web/src/host/useSessionDynamicPlugins.tsx#L144)。继续隔离会话与全局安装。跨进程恢复前需明确临时代码的留存和重新授权语义。

### Web 与 Electron

[包注册](../../apps/web/src/plugins/packages/index.tsx#L1)仍引用多个业务组件、Provider 和视图。[组合适配层](../../apps/web/src/plugins/packages/composition.ts#L53)能从包内加载部分模块，又要求特定导出。[Agent 适配器](../../apps/web/src/plugins/packages/AgentProvider.tsx#L19)直接协调多种业务上下文。看到插件模块请求成功，不能据此判断业务状态、卡片和恢复逻辑均来自同一签名包。

[浏览器票据](../../crates/api/src/client_tickets.rs#L13)使用同名 Cookie，寿命上限 120 秒，一个插件 ID 对应一个资源修订。[装配](../../apps/web/src/host/HostAppShell.tsx#L714)和 SDK 随活动代次更新。[Electron](../../apps/desktop/electron/main.ts#L405)经主进程注入本地凭据。两端共享同一 SPA，资源授权路径不同。现有[升级测试](../../tests/e2e/plugin_ui_upgrade.mjs#L94)验证旧视图退出，对同一窗口两版并排、跨标签页续期及旧任务按需加载仍需补测。


[加载器](../../apps/web/src/host/clientBootGraph.ts#L99)会在同一 URL 作用域的导入映射变化时要求刷新。即使聊天插件完全不变，仅更换它依赖的计划组件，也要给两套依赖组合分配不同的模块路径。计划模块当前还需满足[六个特定导出](../../apps/web/src/plugins/packages/composition.ts#L60)。只给顶层卡片增加版本号会遗漏 Provider、共享状态和延迟加载分块。

### ABI、配置和持久性

[传输对象](../../crates/plugin-abi/src/transport.rs#L49)和 [Guest SDK](../../crates/plugin-sdk/src/guest.rs#L20)已有调用上下文、事件与存储。调用者身份由宿主提供。保留这条边界，扩展操作绑定、条件提交与取消传播，不能让包自行传入“可信”的身份。声明式目录[挂载失败仅告警](../../crates/plugins/src/execution/package.rs#L111)，下游技能、规则和工作流需有可查询的就绪结果。

**两个实现约束会影响迁移顺序。** [Guest 的完成逻辑](../../crates/plugin-sdk/src/guest.rs#L158)使用同步 ABI，不能立即完成的 Future 返回 `pending`。迁移模型流、PTY 和桥接前需要能挂起与恢复的调用协议。另一方面，[原生日志接口](../../crates/runtime/src/journal.rs#L77)和 [SQLite](../../crates/storage-sqlite/src/journal.rs#L141)、[PostgreSQL](../../crates/storage-pg/src/journal.rs#L95) 已支持按修订条件追加，[Bot](../../plugins/agistack.bot/backend/src/plugin.rs#L259)已在使用。可复用其条件提交与授权复核方式。现有日志作用域由插件、租户和用户组成，计划审批还要校验项目、会话归属与内容修订。

[配置密钥](../../crates/plugins/src/config/secret.rs#L1)按 Profile 和声明的目标区分，[生命周期处理](../../crates/plugins/src/lifecycle/batch.rs#L106)考虑别名重建。两版共享逻辑安装时还要区分每版可见的配置修订，旧版不得因新版新增端点而获得访问。MCP、模型和本地市场的来源及凭据分别验证。

[Harness 租约](../../crates/harness/src/runtime/lease_fence.rs#L1)可限制分布式会话写入，但 [SQLite 接线](../../apps/host/src/storage_wiring.rs#L162)未注入该租约，[PG 接线](../../apps/host/src/storage_wiring.rs#L254)才会注入。会话租约也不能代替业务审批、定时期次和外部消息的独立去重。下面的逐包建议区分当前可复现实例和开放两版共存后才会出现的风险。

## 与 DeepSeek Harness 的架构对照

DeepSeek Harness（DSH）最值得借鉴的是让插件声明依赖、让已接收的工作保留处理者、让资源跟随使用者释放。它的热重载仍可能取消回合或要求重启。AGI Stack 要让旧审批与新任务同时可用，需要把版本绑定从一次调用延长到整个任务，并覆盖前端资源。

以下 DSH 路径相对本地 `deepseek-harness/`。对照依据是两边的源码和测试定义，本节未运行 DSH。

### 包、市场与配置

**直接借鉴分层配置的顺序。** DSH 在 `packages/boot/app-boot/src/profile-context.ts:61–70,95–104` 按顺序组合 Bundle、Profile、用户和命令行补丁。AGI Stack 的 [Profile 配置](../../crates/plugins/src/config/patch.rs#L13)已把组合包的启用默认值和用户设置分开。升级预览应展示每个改动的来源，验证升级与回滚均保留用户主动停用的插件。组合包不能借此新增授权或写入凭据。

**借鉴按版本解释兼容性的做法。** DSH 市场逐版本展示安装目标与兼容结果，安装时优先检查 `engines.dsh`，缺省时检查 DSH 的 peer 依赖。见 `packages/boot/plugin-market/src/index.ts:515–552` 和 `packages/boot/app-boot/src/plugin-compatibility.ts:77–105`。本仓[兼容检查](../../crates/plugins/src/compat.rs#L225)已有 Host API、平台与精确版本豁免。双版本升级还应逐项说明业务依赖、UI SDK 与共享数据格式能否共存，下载前提示，切换前用实际签名包复核。

**保留 DSH 市场只读边界。** [索引解析](../../crates/plugins/src/market_parsers.rs#L24)已区分 DSH 的 `format: 1` 与本仓旧索引 `version: 1`。[预览器](../../crates/plugins/src/dsh_preview.rs#L120)清空安装目标，[旧清单转换](../../crates/plugins/src/manifest.rs#L421)拒绝多个补丁。DSH 的 `packages/bundle/web-app/package.json:52–63` 有七个补丁，连单补丁的 `packages/bundle/base/cordis.patch.yml:15–25` 也包含 Cordis 模块和表达式。

[本仓快照](../../tests/snapshots/tests/plugin_ecosystem_scenarios.rs#L465)使用临时规则包、空插件配置和[测试接收端](../../tests/snapshots/tests/plugin_ecosystem_scenarios.rs#L194)，断言规则进入目录。它没有覆盖正式 Host 的[发布者校验](../../apps/host/src/main.rs#L347)或 Cordis 代码执行。保留现有声明式资源路径，本轮不扩展 DSH 导入或引入 Node 插件运行时。

### 服务、作用域与权限

**改造服务注入。** DSH 的推荐插件声明 `pluginManager`、`agents`、`skills` 和 `actionCards`，由自己注册动作并在卸载时等待进行中的操作结束。见 `packages/extensions/plugin-recommendations/src/index.ts:24–28,97–117`。本仓 [Host](../../apps/guest-adapters/src/lib.rs)仍链接 Agent 和模型路由的具体工厂，[服务契约](../../crates/runtime/src/scoped_api/service.rs#L76)会核对插件身份、工具、权限、依赖及设置。应把业务实现移入可替换制品，保留契约校验，平台只注入获准的通用能力。

**直接借鉴注册与撤销成对管理。** `packages/core/scope/src/store.ts:172–217,226–265` 区分本层查询和沿父链合并，注册时记录撤销操作。本仓[事件请求](../../crates/runtime/src/event_bus/request.rs#L106)已有作用域快照，[分派](../../crates/runtime/src/event_bus/request.rs#L306)会校验处理者和注册编号。升级时应保留旧任务绑定的依赖实例，避免同名服务接走旧请求。释放 V1 时只能撤销 V1 的注册。

**不沿用宿主代码的信任方式。** DSH 的 `plugin_manager` 工具申请高权限或单次批准，并说明安装的 Host 代码在工作区沙箱外运行。见 `packages/boot/plugin-manager/src/tools.ts:105–112`。AGI Stack 需分别执行[管理权限检查](../../crates/api/src/routes_plugins.rs#L137)、[包完整性与签名验证](../../crates/plugins/src/agipkg/mod.rs#L213)和[调用时权限复核](../../crates/runtime/src/scoped_api/service.rs#L135)。V1 可继续完成已授权工作，撤权后两版均须拒绝相关操作。

### 在途任务与升级失败

**把工具批次的绑定扩展到任务。** DSH 在 `packages/core/tools/src/index.ts:539–575` 为整个批次选定工具注册表。其 `packages/core/tools/tests/tools.spec.ts:82–115` 阻塞第一条调用再卸载注册表，断言原批次两条调用仍成功，新批次被拒绝。卸载 Agent 循环时会取消活动回合、等待空闲并关闭会话写入，见 `packages/core/agent-loop/src/index.ts:260–314`。本仓[工具发现](../../crates/harness/src/event_bridge.rs#L73)已保存处理者快照。还需确保跨审批、嵌套工具调用和重连后能找到原处理者，同时让新任务使用新版。

**不采用先卸旧版再安装新版的顺序。** DSH 的 `updateBundle` 在启用热重载时先移除旧包，新版安装失败或取消后尝试重装旧包。未启用热重载时变更等待重启。见 `packages/boot/plugin-manager/src/index.ts:843–878,1459–1466`。直接改动已加载模块走另一条路径，宿主静态依赖可能等待重启，可替换模块启动失败时旧代码已停止，见 `packages/boot/hmr/src/index.ts:850–856,925–935`。

本仓[安装流程](../../crates/plugins/src/lifecycle/install.rs#L610)已有独立视图和目录备份，[生命周期事务](../../crates/runtime/src/host_api/lifecycle.rs#L179)在提交后清理旧注册。建议保留准备失败时的回滚机制，把旧实例的清理推迟至最后一个任务结束。切换后回退只改变新任务入口，已经发出的写操作不能因切换而重放。

### 前端资源与恢复

**直接借鉴预取和依赖回收。** DSH 在 `packages/client/modules/src/client/entries.ts:266–279` 先预取新版，再释放旧实例并启动新版。其 `packages/client/modules/src/client/system.ts:699–724,731–764` 保留旧实例引用的传递依赖。预取失败时旧界面仍在，见 `packages/client/modules/tests/entries.client.spec.ts:502–546`。这条路径未提供新版启动失败后恢复旧实例的保证。

**改造资源和样式的版本隔离。** DSH 按包和路径识别样式，同一路径的不同 CSS 会冲突，见 `packages/client/ui-renderer/src/client/styles/document-styles.ts:125–148`。本仓[启动图](../../apps/web/src/host/clientBootGraph.ts#L50)拒绝同一插件 ID 的重复记录，[资源票据](../../crates/api/src/client_tickets.rs#L69)每个 ID 只绑定一个摘要，[SDK 缓存](../../apps/web/src/host/useHostPluginSdk.ts#L20)在激活实例变化时释放旧 SDK。

验收时让 V1 审批卡和 V2 新任务使用同名样式及不同的延迟加载模块。浏览器两个标签页交替刷新、票据续期或 Electron 窗口重开后，均应从服务端恢复对应任务的版本和授权。V1 完成后只释放其专属资源，V2 的订阅、共享依赖和输入草稿仍应可用。

## 模型、执行、审批与协作

### `agistack.llm-router`

[模型绑定](../../plugins/agistack.llm-router/backend/src/plugin/llm_and_tools.rs#L160)把 Rust 模型句柄交给宿主。[宿主只保留一个活动绑定](../../crates/runtime/src/host_api.rs#L220)，清理时核对插件 ID。两版同 ID 共存时，这个标识无法区分各自的绑定。[配置接口](../../plugins/agistack.llm-router/backend/src/plugin/llm_catalog_config_routes.rs#L177)在持久化失败后只记警告，仍可返回切换成功。

建议按实例代次保存模型句柄，按回合绑定，持久化失败时明确告知生效范围。扩展[重启测试](../../apps/host/src/plugins/llm_catalog_routes_tests.rs#L223)，让旧请求延迟返回，新请求使用新版，旧版卸载后再核对模型和凭据归属。

### `agistack.agent-runtime`

[每次激活](../../plugins/agistack.agent-runtime/backend/src/plugin.rs#L156)都会更新共享 Harness 的权限预设、订阅其广播并转发公开会话的三类帧，卸载时中止转发。[聊天页](../../plugins/agistack.agent-runtime/agistack-plugin.toml#L477)可从包内加载，但 [Web 壳还要求七个具名导出](../../apps/web/src/plugins/packages/composition.ts#L63)。直接并行挂载有重复转发和上下文错配风险。

建议由平台统一分发会话帧，按回合绑定插件及其前端上下文。延伸[真实 WebSocket 用例](../../apps/host/src/plugins/agent_runtime_ws_tests.rs#L133)，切换时旧回合继续输出、新回合独立取消，重连后核对事件无重漏、租户仍隔离。

### `agistack.plan-todo`

[审批版本检查](../../plugins/agistack.plan-todo/backend/src/service.rs#L300)在实例内完成，[SQLite 写入](../../crates/storage-sqlite/src/state_store.rs#L154)校验租户后按会话覆盖。[路由](../../plugins/agistack.plan-todo/backend/src/routes.rs#L141)先落库再通知 Agent，部分派发错误随 HTTP 200 返回。`turn.error` 未被[前端](../../plugins/agistack.plan-todo/ui/src/provider.tsx#L107)读取，用户可能看到已批准却未续跑。

建议用持久层条件更新同时记录审批和唯一续跑请求，界面分开展示两种结果。扩展[过期审批用例](../../tests/e2e/plugin_tasks.mjs#L89)，两版同时批准同一计划并中断回执，恢复后仅一项决议生效，续跑可查且不重复。

### `agistack.bot`

[清单](../../plugins/agistack.bot/agistack-plugin.toml#L25)只强制依赖模型能力，[运行时](../../plugins/agistack.bot/backend/src/plugin.rs#L170)按固定插件 ID 选择提供方。[调度器](../../plugins/agistack.bot/backend/src/plugin.rs#L301)随实例启动和中止。[领取凭据](../../crates/bot-runtime/src/worker.rs#L6)可拒绝过期结果，但没有指定哪一版可以领新工作。

建议在领取时校验当前调度代次，旧版仅完成已领步骤，结果不明时查证原回执。扩展[委派测试](../../tests/e2e/plugin_tasks.mjs#L119)，分别在 SQLite 和 PostgreSQL 上交错切换与回滚，同一消息只建一个任务、只产生一次外部效果，缺少可选桥接时仍能独立运行。

### `agistack.bot-agent-bridge`

[桥接实现](../../plugins/agistack.bot-agent-bridge/backend/src/plugin/internal.rs#L160)按固定 Agent ID 打开私有会话，后续审批和恢复也使用该 ID。[停用订阅](../../crates/bot-bridge/src/lib.rs#L94)收到 Bot 或所依赖的 Agent 停用事件后，会通知当前桥中所有任务停止。若把旧版退出当成整个插件停用，新委派也可能被取消。

建议按[委派键](../../crates/bot-bridge/src/lib.rs#L170)记录原桥接和 Agent 代次，仅终止对应任务。扩展[等待审批用例](../../apps/host/src/plugins/bot_bridges/tests.rs#L205)，旧任务获批期间新版发起委派，分别验证取消、恢复和私有会话隔离。

### `agistack.bot-acp`

[ACP 客户端](../../plugins/agistack.bot-acp/backend/src/plugin/acp.rs#L105)持有沙箱双向通道，收到停止信号会尝试取消。[桥卸载](../../crates/bot-bridge/src/lib.rs#L114)最多等待两秒后中止未退出的任务。[持久回执](../../crates/bot-bridge/src/receipts.rs#L45)能阻止重复启动，缺少终态时只能返回结果未知，无法据此接管原进程。

建议旧版保留已授权通道至任务结束，新版接收新任务。撤权时两版立即阻断相应操作。扩展[撤权用例](../../apps/host/src/plugins/bot_bridges/tests.rs#L696)，在等待授权时升级，原进程只接收一次决定，断线后不重复启动，结束后回收通道。

### `agistack.orchestration`

[调度器](../../plugins/agistack.orchestration/backend/src/schedules/worker.rs)按实例轮询，卸载会中止循环。[派发逻辑](../../plugins/agistack.orchestration/backend/src/schedules/worker.rs#L229)先写未确认通知，再领取期次、发送 Agent 消息。期次只嵌入提示文本，无法用作幂等回执键。[宿主](../../apps/host/src/main.rs#L368)使用本地 SQLite 调度存储，跨主机领取需另证。

建议按租户、调度 ID 和到期时刻唯一领取并关联 Agent 回执。扩展[重启用例](../../tests/e2e/plugin_tasks.mjs#L190)，在领取后、响应前切换版本，验证同一期只执行一次，未确认结果可查。

### `agistack.workflows`

[重新激活](../../plugins/agistack.workflows/backend/src/service.rs#L95)只读取最近 50 条运行记录，[审批](../../plugins/agistack.workflows/backend/src/service/checkpoint.rs#L143)仅查内存，写入时最多保留 100 条。上文第 5 项实验复现了两种边界下的 409。[工作流清单](../../plugins/agistack.workflows/agistack-plugin.toml#L135)没有视图，面板由 [Web 壳](../../apps/web/src/plugins/packages/ClientView.tsx#L5)编入调度页。

建议按运行 ID 从持久层取回待审批记录，校验主体和定义后原子消费，面板由工作流包贡献。扩展[嵌套审批用例](../../tests/e2e/plugin_tasks.mjs#L202)，产生 101 条后续记录再升级，最早审批仍能恢复，已完成分支不重跑。

### `agistack.subagent-team`

[Wasm 插件](../../plugins/agistack.subagent-team/backend/src/team_tasks.rs#L8)校验调用会话和参数，[Harness](../../crates/harness/src/subagent_tools.rs#L497)执行任务板更新，界面读取[会话投影](../../plugins/agistack.subagent-team/ui/src/TeamBoardPanel.tsx#L172)。[每个步骤重新绑定处理者](../../crates/harness/src/subagent_tools/team_tasks.rs#L19)，注册替换会让旧绑定失效。仅更新包也无法改变编入 Harness 的任务操作。

建议保留平台的版本冲突检查和事件写入，将业务命令放入包，按回合绑定处理者。扩展[子任务用例](../../tests/e2e/plugin_subagents.mjs#L87)，升级时旧父会话仍能等待或取消自己的子任务，新会话不可越权操作。

### `agistack.memory-graph`

[记忆接口](../../plugins/agistack.memory-graph/backend/src/plugin.rs#L263)先保存正文，再尝试生成向量和写入索引。嵌入或索引失败仍返回创建成功，[删除](../../plugins/agistack.memory-graph/backend/src/plugin.rs#L316)也忽略索引移除错误。并行升级时，旧版迟到的索引写入可能落在新版删除之后。

建议按租户、项目、记忆 ID 和修订号记录索引进度，写入前复核正文是否仍有效，单独展示索引状态。扩展[记忆与蒸馏测试](../../tests/e2e/plugin_workspace.mjs#L336)，阻塞旧版嵌入、新版删除后再释放，确认无残留向量，Agent 停用时已有记忆仍可查。

### `agistack.deliverables`

[Wasm 实现](../../plugins/agistack.deliverables/backend/src/guest.rs#L217)使用工具调用 ID 标识交付物。[追加逻辑](../../plugins/agistack.deliverables/backend/src/guest/records.rs#L29)先扫描会话键去重，再用键数量决定顺序，依赖单个挂载实例串行执行。两版同时写入时，参数冲突可能绕过检查，[前端偏移分页](../../plugins/agistack.deliverables/ui/src/provider.tsx#L26)也可能遇到顺序变化。

建议原子分配序号并按会话和调用 ID 去重。扩展[分页测试](../../tests/e2e/plugin_deliverables.mjs#L34)，跨版本并发追加时同参重试只返回原卡片、异参冲突显式拒绝，连续翻页无重漏。

## 管理、界面、工作区与工具

### `agistack.plugin-tools`

[Wasm 工具入口](../../plugins/agistack.plugin-tools/backend/src/plugin.rs#L250)将五种操作转给宿主管理事件。[宿主](../../crates/plugins/src/host_plugin_events.rs#L164)限定本地会话可执行的动作，按来源插件 ID 核对委托。只保留旧工具处理器不足以说明旧操作仍有权执行。

将工具定义与处理器绑定到同一实例，管理动作执行前重新核验会话与当前授权。扩展[会话委托测试](../../crates/plugins/src/host_plugin_events.rs#L746)，验证两版查询各自生效，撤权后旧请求失败，普通会话始终不能更换全局代码。

### `agistack.rightbar`

声明式布局以[根插槽](../../plugins/agistack.rightbar/agistack-plugin.toml#L20)装配右栏和底栏。[壳体](../../apps/web/src/host/rightbar/useRightbar.tsx#L59)按当前插件代次选择标签实现。[保存的布局](../../plugins/agistack.rightbar/ui/src/storage.ts#L107)只带标签标识、位置和受限导航信息，无法决定旧任务需要哪版组件。

由宿主解析任务归属，保留原组件和 SDK。布局仅持有不敏感的引用。扩展[布局替换测试](../../tests/e2e/plugin_rightbar.mjs#L313)，并排打开同名标签，浮窗切换、刷新和旧版卸载后核对新版状态。

### `agistack.observability`

[Wasm 路由](../../plugins/agistack.observability/backend/src/lib.rs#L26)分别向 Agent 请求汇总与审计。[面板](../../plugins/agistack.observability/ui/src/ObservabilityPanel.tsx#L43)并行读取两项数据及可选能力状态。请求跨越切换时，独立解析提供方可能拼出来自不同版本的读数。

为一次刷新固定同一组提供方，保留缺少可选命令时的降级行为。在两项读取间切换 Agent，检查结果归属一致，并沿用[租户、撤权和卸载断言](../../plugins/agistack.observability/backend/tests/authorization.rs#L76)验证拒绝旧访问。

### `agistack.dev-workspace`

[仅 Desktop 注册的服务](../../apps/guest-adapters/src/lib.rs)承载工作区和终端。[终端池销毁](../../plugins/agistack.dev-workspace/backend/src/terminals.rs#L78)会移除所有分组，[分组析构](../../plugins/agistack.dev-workspace/backend/src/terminals.rs#L33)会关闭 PTY。即便标签位置恢复，提前清理旧实例也会终止原进程。

把存活终端计入旧版引用。重连时按主体、会话和工作区重新验证访问权。扩展[真实终端场景](../../tests/e2e/plugin_workspace.mjs#L217)，在升级后重开旧标签，验证原 Shell 变量仍在，新终端独立，删除会话仅关闭所属终端。

### `agistack.tools-workspace`

[宿主服务](../../apps/guest-adapters/src/lib.rs)注入沙箱默认策略。[工具处理器](../../plugins/agistack.tools-workspace/backend/src/plugin.rs#L291)在调用时解析根目录、写入意图和子进程参数，[进程适配器](../../plugins/agistack.tools-workspace/backend/src/plugin/scoped_subprocess.rs#L35)经宿主执行。替换业务包时还要保留已审批的操作边界。

让包提供工具定义和行为，宿主复核挂载、文件修订及沙箱权限。扩展[多仓库测试](../../tests/e2e/plugin_workspace.mjs#L402)，在审批与写入间升级并切换目录，确认不得改写新根目录，授权失效时拒绝执行。

### `agistack.skills-rules`

[技能根目录](../../plugins/agistack.skills-rules/backend/src/skills.rs#L128)和[规则目录](../../plugins/agistack.skills-rules/backend/src/project_rules.rs#L85)以贡献插件 ID 注册与删除。同名包两次挂载到同一提供方时，新目录覆盖旧目录，旧实例清理还可能删除新目录。[Web](../../apps/web/src/plugins/packages/index.tsx)仍静态注册 SkillsProvider。

按实例返回独立挂载句柄，卸载仅释放自己的句柄，Provider 随包加载。让两版提供不同内容的同名技能，验证旧任务仍读旧文，退出后新版技能、规则及工作区优先级不变。

### `agistack.ptc-wasm`

[插件服务](../../plugins/agistack.ptc-wasm/backend/src/plugin.rs#L173)取工具许可交集并限制嵌套次数。[Harness](../../crates/harness/src/composite_tools.rs#L382)为每次执行生成临时回调，按固定插件 ID 校验来源，[外层派发](../../crates/harness/src/composite_tools.rs#L485)直接请求工具主题。回调名唯一，但来源 ID 无法区分两个同名实例。

将外层调用、回调和嵌套工具绑定到原任务和实例。用[嵌套读取](../../tests/e2e/plugin_workspace.mjs#L360)跨升级验证原授权仍受限，另一版本不能接管回调，[取消后清理注册](../../crates/harness/src/composite_tools_tests.rs#L115)。

### `agistack.mcp`

[激活时](../../plugins/agistack.mcp/backend/src/plugin.rs#L204)加载持久配置并连接服务，[卸载时](../../plugins/agistack.mcp/backend/src/plugin.rs#L285)关闭本管理器的连接。[辅助程序注册](../../crates/mcp/src/manager/sidecar.rs#L26)虽然校验实例归属，但同一管理器拒绝重复服务名。[连接失败](../../crates/plugins/src/execution/mcp_sidecar/live.rs#L139)可只写入状态，挂载成功仍可能没有可用工具。

分离逻辑服务名和实例连接标识，持久配置由单一写入者管理。保持 MCP 运行，仅升级一个同名下游包，检查两版实际调用、[设置面板](../../plugins/agistack.mcp/ui/src/McpProvider.tsx#L32)绑定和卸载隔离。

### `agistack.browser`

[清单](../../plugins/agistack.browser/agistack-plugin.toml#L21)指定 stdio 服务与桥接地址，[程序解析](../../crates/plugins/src/execution/mcp_sidecar.rs#L21)优先配置路径、宿主同目录和系统路径。[凭据注入](../../plugins/agistack.mcp/backend/src/plugin/sidecars.rs#L43)还要求预期程序与桥接地址匹配。单换包可能继续启动原程序，移动程序也可能失去授权。

将程序内容摘要、来源和授权端点与签名包关联。用[模拟浏览器桥](../../tests/e2e/plugin_workspace.mjs#L262)分别核对两版程序和标签调用，地址不匹配时禁止传递凭据。

### `agistack.cua`

[清单](../../plugins/agistack.cua/agistack-plugin.toml#L21)接入桌面辅助程序。[进程启动时](../../apps/cua-mcp/src/main.rs#L41)创建一次调用上下文，[工具宿主](../../crates/adapters-cua/src/host.rs#L70)复用该上下文。不能仅凭进程已连接就断定每次输入都绑定到正确的任务、设备和版本。

按已授权执行实例隔离上下文，同一设备的输入要串行交接。[现有工作区用例](../../tests/e2e/plugin_workspace.mjs#L259)验证辅助程序不可用。另用可记录调用的替身验证两版输入不重复、撤权后停止，实机覆盖单列。

### `agistack.lsp`

清单把 [MCP 列为必需、工作区列为可选](../../plugins/agistack.lsp/agistack-plugin.toml#L39)，但[连接刷新](../../crates/plugins/src/execution/mcp_sidecar/live.rs#L88)先断开旧连接，再读取当前工作区快照。缺少快照会进入不可用状态。[调用校验](../../crates/mcp/src/manager/catalog.rs#L95)会拒绝目录不匹配的旧请求。

按工作区修订和执行实例保留已授权连接，失权立即停用。扩展[定义跳转用例](../../tests/e2e/plugin_workspace.mjs#L352)，用两个同名文件跨版本查定义，确认返回各自路径，缺少语言服务器时明确报告未测。

## 本轮验证与边界

在 macOS 工作树上先检查 `df -h .` 和 `make disk-usage`，按锁文件安装依赖。自定义场景使用临时签名、数据目录和独立服务，表中测试存在重叠，不累加为全项目总数。测试通过只覆盖相应断言。

| 已执行 | 观察结果 |
| --- | --- |
| `make check-plugins`、`make check-arch` | 插件工作区 5 项和前端检查 20 项通过，架构检查 8 项通过 |
| `cargo test --locked -p agistack-runtime -p agistack-plugins -p agistack-snapshots --no-fail-fast` | 284 项通过。两项需编译制品的用例另经 `make test-quickjs` 和 `make wasm` 执行通过 |
| `cargo test --locked -p agistack-api --lib client_assets` | 6 项资源测试通过 |
| `make test-web` | 107 个测试文件，581 项通过 |
| `make test-plugin-cli` | Rust 3 项、Node 9 项通过 |
| `make test-plugin-packages` | 25 项及独立的交付物恢复用例通过。覆盖离线签名市场 22 包激活、本地开发市场、首次引导、安全模式、四种 Profile、真实 PTY 和 MCP 辅助进程等 |
| `make test-plugin-clients` | 13 项通过，包括 Chrome 登录、Electron IPC、真实 PTY 和单版本 UI 替换及回滚 |
| 临时 PostgreSQL 16，`cargo test --locked -p agistack-storage-pg -- --ignored --test-threads=1` | 通过 `TEST_DATABASE_URL` 指向独立数据库，5 项通过。会话存储测试通过与第 1 节跨组件失败可以同时成立 |
| `make bench`、`make ci` | 均通过。CI 覆盖 lint、wasm、test、bench 和 Web 构建。JS 压缩总量 426,085 字节，小于 512,000 字节。Vite 仍有大分块提示。[Makefile](../../Makefile#L131) 的 CI 目标未包含上述三个 `test-plugin-*` 目标 |

独立编译基准单次测得进程内、Wasm、预热 QuickJS 的工具 P95 分别为 4.79、54.38、188.54 微秒，Bot 收件确认 P95 约 9.41 毫秒。同期存在其他测试负载，同一批 CI 重跑前三项为 5.83、15.21、38.21 微秒。差异较大，不能据此推断双版本开销。没有测 Linux 内存预算或实际切换延迟。

**尚未验证。** DSH 仅做源码与测试定义对照。Cloud 实验使用本地服务和模型替身，未验证生产集群、网络分区、真实付费模型或对象存储全流程。浏览器桥、真实桌面输入和每种语言服务器的全链路未逐项验收。现有客户端测试为真实应用上的单版本场景。跨版本承诺需要按[迁移计划](migration.md)补齐测试后再评估。
