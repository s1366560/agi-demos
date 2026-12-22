# AGI Stack 插件分阶段迁移计划

独立进程试点后的工作见[后续迁移计划](process-migration.md)，涵盖剩余 Wasm 包、原生适配器、跨端执行和交付验证。

[审计报告](audit.md) · [按需激活与独立运行](activation.md) · [目标架构](architecture.md) · [计划审批迁移](phase-2.md) · [模型与执行迁移](phase-3a.md) · [工作区与进程迁移](phase-3b.md) · [业务记录与调度迁移](phase-4a.md) · [Bot 与桥接迁移](phase-4b.md) · [交付验收](phase-5.md) · [持续运行](soak.md)

**阶段 0 处理四个可复现故障。后续第一条完整业务迁移路径选择计划审批。** 它同时涉及真实业务代码、同一会话的写入权、旧卡片恢复、当前权限和跨插件续跑。若固定平台后这条路径仍需更新 Host 或刷新整个 Web，先修复平台接口再扩展到其他插件。

阶段 0 已完成代码和回归用例。阶段 1 已落地 `plugin-tools` 和 `rightbar` [双版本试点与验证](phase-1.md)。阶段 2 至 4B 已按批次实施，阶段 5 的交付范围、保留的原生边界与公网差异见[交付验收](phase-5.md)。每次变更先写失败用例，再分别验证修复与回退。文中的插件名省略共同前缀 `agistack.`。编号表示依赖顺序，允许独立交付和并行开发。

## 路径与分工

| 阶段 | 主责模块与首要交付 | 业务插件批次 | 启动条件 |
| --- | --- | --- | --- |
| 0 | 存储、安装与运行时分别修复当前故障 | 先修受影响路径，暂不改变交付形态 | 已在工作树实现 |
| 1 | PluginManager、Runtime、ABI、SDK、API、Web 具备并行运行能力 | `plugin-tools`、`rightbar` | 已在工作树实现试点，范围见[阶段 1](phase-1.md) |
| 2 | 计划状态、审批、卡片、续跑按同一任务交付 | `plan-todo` | 工作树已实现，验证和边界见[阶段 2](phase-2.md) |
| 3A | 模型协议、会话命令及恢复策略已由签名包执行 | `llm-router`、`agent-runtime` | 原生适配边界与换版验证见[阶段 3A](phase-3a.md) |
| 3B | 工作区、工具与进程按任务隔离 | `dev-workspace`、`tools-workspace`、`skills-rules`、`ptc-wasm`、`mcp`，随后 `browser`、`cua`、`lsp` | 签名包换版和任务隔离见[阶段 3B](phase-3b.md)，物理输入另需隔离桌面 |
| 4A | [按原记录恢复执行与调度去重](phase-4a.md) | `memory-graph`、`workflows`、`orchestration`、`observability`、`subagent-team`、`deliverables` | 按所用能力接入 3A 和 3B，记忆的独立读写可提前 |
| 4B | 后台任务和桥接可独立升级 | `bot`、`bot-acp`、`bot-agent-bridge` | 领取权、在途任务、审批和回退验证见[阶段 4B](phase-4b.md) |
| 5 | 清除迁移期业务工厂和 Web 专用兜底，复测整个发布链路 | 22 个包逐一独立换版 | [交付范围与复验](phase-5.md)，另见[长时间运行](soak.md) |

**如何分批。** 先把新增公共能力随兼容平台交付，旧包继续服务。随后对每个业务包固定一套兼容的 Host、Web、Electron 和未变的依赖，只换这一包。批次内的包无需同时发布。平台契约必须变化时先扩展兼容范围，再重新执行固定平台实验。不能用同时替换平台的结果证明独立升级。

**每次回退的共通规则。** 候选尚未接收工作时，撤销其私有注册和资源。切换后，确认旧包仍受信、权限仍有效、数据双向兼容，再用新的入口修订恢复旧包接收新任务。新版已接收的工作保留其归属。未确认的写入先查回执。撤权、禁用和安全模式优先，回退不能恢复已撤销权限、覆盖配置或重复派发。

## 阶段 0　先修已影响用户的路径

[审计报告的五项实验](audit.md)保留修复前的返回值。以下四项均需要更新 Host。分别从改动前后的源码重打 22 个第一方包，按同名归档逐字节比对，全部相同。因此本阶段保留原清单版本。计划模式与工作流审批使用不同的存储路径，前两项分别处理。

### 实施结果与升级注意事项

| 范围 | 本次落地 | 仍需处理 |
| --- | --- | --- |
| Cloud 会话状态 | [PG 适配器](../../crates/storage-pg/src/session_document.rs)按租户、项目、会话实例和用途隔离计划、待办、目标。读写复核归属，写入还校验修订。删除重建不能重用旧写入令牌。冲突、拒绝、缺失、不可用分别返回 409、403、404、503 | 计划批准与 Agent 续跑之间的可靠派发留在阶段 2。调度和工作流记录仍在本地库 |
| 当前权限 | [HTTP 请求与一次性连接票据](../../crates/api/src/state.rs)复核成员资格。角色发生变化后旧 JWT 失效，需重新登录。API 密钥的角色不得超过当前成员角色。[插件事件流](../../crates/api/src/plugin_events.rs)在后续校验中继续复核 | 已建立的任意长连接与在途外部操作未实现统一即时撤销 |
| 工作流审批 | [检查点](../../plugins/agistack.workflows/backend/src/service/checkpoint.rs)按运行和审批号查找，校验主体、会话、根目录、定义、步骤和提示。[SQLite 事务](../../crates/storage-sqlite/src/state_store/workflows.rs)原子领取并保留每次决议的回执。相同决议返回原结果，冲突返回 409 | PG 工作流审批需匹配会话实例，无法核实的旧审批返回 409。旧版已完成且没有回执的步骤不能凭推测返回成功。[阶段 4A](phase-4a.md) 的本机 SQLite 运行记录在确认失主后标记为 `interrupted`，保留已完成步骤并拒绝盲目重放。跨机器共享工作流记录尚未覆盖 |
| 安装与授权 | [持锁重读配置](../../crates/plugins/src/lifecycle/install/intent.rs)，校验新版设置约束，保留停用选择，仅继承旧授权和新声明的交集。无法读取旧清单时不推断默认授权。[安装事务](../../crates/plugins/src/config/transaction.rs)按配置和安装记录的提交情况恢复，状态不明时停止激活 | 目录已经替换、事务标记尚未写入时崩溃，签名制品校验会拒绝不匹配的目录。完整自动恢复留在阶段 1 |
| MCP 与 LSP | [连接管理](../../crates/mcp/src/manager/sidecar.rs)允许同插件、同配置的候选复用连接，重新探测工具能力。只释放本次获得的租约。初装必需连接需就绪，在线替换时所有已启用连接都需就绪 | 命令、参数、凭据、目录或能力不匹配时拒绝切换并保留原服务。不同程序的两个进程并行留在阶段 3B |

**部署与回退。** 升级前对 SQLite 和 PostgreSQL 做可恢复备份。先在隔离环境验证迁移。SQLite 从 v10 升至 [v11](../../crates/storage-sqlite/src/schema.rs)，旧 Host 会拒绝打开新库。回退插件时保留兼容的 Host。必须回退 Host 时先保全升级后的新记录，不能直接用升级前的库覆盖。PG [迁移 0007](../../crates/storage-pg/migrations/0007_session_documents.sql)会给既有会话头分配实例编号，请按实际表规模评估锁等待和迁移时长。多个副本共享 PG 时，切换前应核查各自本地库并避免旧 Host 继续接收计划写入。

**旧数据。** [启动检查](../../apps/host/src/storage_wiring.rs)只用本地旧计划的会话 ID 识别风险。对应 PG 会话若还没有计划且本地存在非执行模式或待审批记录，则写入不含正文的限制标记，计划请求返回 503。保留原数据并核对租户、项目和会话来源，确认后才能恢复可信记录。新旧来源有歧义时不自动回填，不用本地写入替代失败的 PG 写入。旧待办、目标不会凭相同 ID 自动跨库导入。

**工作流恢复。** SQLite 保留原来可验证的审批绑定。PG 会话在新建审批时还会绑定实际租户、项目和会话实例。正常重启保留绑定，删除重建同名会话后拒绝原审批和回执。Agent 和 PTC 步骤执行前复核实例。PG 校验与本地检查点、外部操作之间仍无跨存储原子提交。

**MCP 清单兼容性。** [Schema v2](../../schemas/agistack-plugin.schema.json) 和 [Rust 清单校验](../../crates/plugin-abi/src/manifest.rs)都要求 `runtime.mcp_servers` 的每一项为对象。`enabled`、`workspace_snapshot`、`required` 如有填写，必须使用布尔值。省略时分别默认为 `true`、`false`、`false`。第三方旧包如使用字符串或数字，需要修正并重新签名。在线替换时即便未声明 `required`，已启用连接也必须就绪。

**复测入口。** 使用临时 Profile 和专用测试库。不要把测试环境变量指向用户数据库。

- `make test-plugin-packages` 覆盖签名包、四种运行模式、本地市场、[审批边界](../../tests/e2e/plugin_tasks.mjs)、[LSP 换版](../../tests/e2e/plugin_workspace.mjs)和 [Cloud 业务状态](../../tests/e2e/plugin_cloud_state.mjs)。有可用的 clangd 时执行真实定义跳转。Cloud 默认跑 SQLite，设置专用 `TEST_DATABASE_URL` 和回环 MinIO 的 `AGISTACK_MINIO_FIXTURE_ENDPOINT`、`AGISTACK_MINIO_FIXTURE_ACCESS`、`AGISTACK_MINIO_FIXTURE_SECRET` 可加跑 PG。
- `cargo test --locked -p agistack-storage-pg -- --ignored --test-threads=1` 和 `cargo test --locked -p agistack-host pg_plan_tools_and_approvals_share_one_authority -- --ignored` 使用独立的空白测试库。程序通过环境读取连接信息。
- `make test-plugin-cli`、`make test-plugin-clients` 验证打包与真实 Chrome、Electron 客户端。`node --test tests/e2e/plugin_online.mjs` 单独从公开签名市场获取制品并强制更新已停用的面板。
- `make check-plugins` 和 `make ci` 检查架构、编译、回归、快照、基准和 Web 体积。以上阶段仅验证单版本替换安全性，双版本验收条件见阶段 1。

### 0.1　修正 Cloud 计划状态来源

- 从 [Host 存储选择](../../apps/host/src/storage_wiring.rs#L152)、[业务端口接线](../../apps/guest-adapters/src/lib.rs)和 [SQLite 归属判断](../../crates/storage-sqlite/src/state_store.rs#L22)开始。在 `crates/storage-pg` 增加对应持久化实现，按租户、项目、会话和预期修订校验写入。区分无权限、目标不存在、存储不可用与真实修订冲突。
- 用相同签名包在两个独立 Cloud 环境各建两个会话，重复设置模式，四次写入均成功且重启后可读。补测同名会话跨项目、成员撤权、并发审批及待办和目标的同类写入。并发冲突只允许一个有效转换。
- 兼容读取旧数据，只有归属明确的记录才允许回填。切换失败时保留已提交记录，停止受影响的写入并返回明确错误，禁止转写另一份本地状态。

### 0.2　让工作流审批摆脱最近列表

- 在 [工作流服务](../../plugins/agistack.workflows/backend/src/service.rs#L186)、[检查点](../../plugins/agistack.workflows/backend/src/service/checkpoint.rs#L143)及其持久化端口增加按运行 ID 查询和原子决议。列表只用于分页显示。复核执行主体、会话、定义、审批号与等待状态，缺少可信归属时拒绝。
- 在 [插件任务测试](../../tests/e2e/plugin_tasks.mjs)复现 50、51、100、101 条边界。混入其他会话已完成的工作，分别重启、停启、同版重装和正常换版。最早审批均能继续，同一决议重试只返回原结果，错误会话无法批准。
- 回退保留新字段和全部审批记录。若旧实现无法理解新检查点，暂时只读并由兼容版本接续，禁止从第一步重新执行。

### 0.3　保持启停与授权意图

- 在 [安装与更新](../../crates/plugins/src/lifecycle/install.rs#L577)区分首次安装、同版重装、显式升级、降级和恢复。保留安装行的启用选择，停用时只更新已校验的制品。切换时复核设置及授权修订，防止下载中途用户刚停用又被覆盖。
- 覆盖本地市场和在线来源。明确停用 LSP 后更新，状态仍停用，路由不可用，辅助进程数量为零。重启和回退后仍停用。新增权限未经授权不得使用，新增硬依赖不可满足时保留旧配置。
- 回退只撤销候选制品，不恢复更早的启停选择或任何旧密钥。

### 0.4　把 MCP 连接就绪纳入安装结果

- 从 [辅助程序连接](../../crates/plugins/src/execution/mcp_sidecar/live.rs#L73)和 [MCP 服务名检查](../../crates/mcp/src/manager/sidecar.rs#L67)开始。区分已下载、已安装、运行就绪和可选能力不可用。必需连接需完成握手和能力探测，无法安全预连接时让旧连接保持工作并报告暂缓升级。
- 重放 LSP 升级，验证原连接仍可调用或新版已接手。注入同名冲突、超时、辅助程序缺失和权限撤销。必需能力不可用时不得报告已成功切换。无工作区快照与语言服务器不可用分别说明。
- 清理候选只能使用候选连接句柄。阶段 3B 再完成同名双连接与实际程序换版，当前阶段允许明确暂缓并保留可用服务。

## 阶段 1　让平台同时承载两个版本

### 1.1　制品、签名和发布记录

**入口。** [安装事务](../../crates/plugins/src/lifecycle/install.rs#L610)、[组合包解析](../../crates/plugins/src/market_packs/plan.rs#L38)、[Schema](../../schemas/agistack-plugin.schema.json)、[CLI 打包器](../../apps/host/src/plugin_cli/project/toolchain.rs#L36)、`crates/plugin-abi`、`packages/plugin-bundler`。

- 把当前安装目录变成只读制品来源，按摘要并存后端、前端分块、语言包和平台辅助程序。保留每个逻辑安装的默认入口修订、原始来源和授权。相同 SemVer、不同内容也能区分。
- 从已安装的包验证并导入首个制品。只为能证明原归属的未完成工作建立绑定，其余保持兼容执行或明确暂停。旧包未声明并行能力时先提供过渡包，禁止强行并行。
- 按已签名内容重新解析依赖。缺少必需能力、提供方冲突、循环依赖、预览过期或权限扩大时拒绝发布。可选能力缺失有明确功能状态。
- 分别在写制品后、入口提交前和提交后中断进程。重启只能恢复完整的原组或新组，不能拼接两组。回退时保持旧格式可读，未引用候选可回收。

### 1.2　任务与运行时

**入口。** [生命周期](../../crates/runtime/src/host_api/lifecycle.rs#L162)、[事件调用](../../crates/runtime/src/event_bus/request.rs#L106)、[动态路由](../../crates/api/src/dynamic_router.rs#L25)、[步骤提供者](../../crates/harness/src/runtime/step_hooks.rs#L138)、`crates/plugin-sdk`、`crates/ptc-wasm` 和两种数据库适配器。

- 引入逻辑安装、不可变制品、激活代次和执行绑定。候选先构建私有视图。创建新任务和切换入口均按相同入口修订提交。对每次管理操作保留当前主体、策略与授权复核，禁止候选提前调度、写数据或广播。
- 工具发现、事件、拦截器、回调、路由和流统一按任务解析。处理者、定时器和存储引用均按实例登记。激活代次失效时拒绝旧请求，允许获权用户恢复原制品的新实例。
- 先用 `plugin-tools` 改变包内工具返回的一项实际业务行为。阻塞一条 V1 调用，让 V2 独立完成，再释放 V1。补测跨租户请求、撤权、取消和注册编号复用。已有工具批次仍归原实例，新版清理不能撤销其他版本。
- 回退前确认已有两代工作的绑定仍可读取。保留过渡适配直到引用清空，禁止直接卸载整棵依赖树。

### 1.3　两版 UI 与 SDK

**入口。** [资源服务](../../crates/api/src/client_assets.rs#L116)、[浏览器票据](../../crates/api/src/client_tickets.rs#L13)、[模块图](../../apps/web/src/host/clientBootGraph.ts#L50)、[SDK 缓存](../../apps/web/src/host/useHostPluginSdk.ts#L20)、[组件装配](../../apps/web/src/plugins/packages/composition.ts#L53)、`packages/plugin-ui-sdk`。可与 1.2 并行开发，联测使用真实绑定。

- 将装配、模块、合并下载和延迟分块按制品及依赖集合解析，UI 状态按执行范围分开。适配器从包的声明加载 Provider、插槽、翻译与样式，旧任务仅恢复自己的贡献。为票据续期和注销增加跨页验证。
- 用 `rightbar` 同时打开两版标签和浮窗。V1 与 V2 使用相同样式名和不同交互。两个已登录的 Chrome 标签页交替续期，超过现有 120 秒票据上限后再首次加载分块。Electron 另测重开窗口。原草稿、焦点、快捷键、样式和 SDK 均归自己的任务。
- 分别破坏候选入口与延迟分块，旧版仍可操作。撤销 V1 引用和样式后 V2 不变。回退默认布局不能覆盖用户刚改的布局。

**平台通过条件。** V1 的任务未结束时，V2 已能完成独立工作。注入准备失败不影响原服务。恢复与最后一次释放并发时仅一种合法结果生效。切换后回退不重放任务。旧版仍有引用时收到第三个版本，只允许准备，界面准确说明等待原因。

## 阶段 2　把一次计划审批完整迁进包

**依赖。** `plan-todo` 要求 [Agent 能力](../../plugins/agistack.plan-todo/agistack-plugin.toml#L19)。[接收端](../../plugins/agistack.agent-runtime/backend/src/plugin/operations/session.rs)支持按原操作号查询。部署一次平台支持后，保持平台和 Agent 固定进行签名包换版。

1. **数据与行为。** 将 [审批状态转换](../../plugins/agistack.plan-todo/backend/src/service.rs#L286)、[命令与续跑](../../plugins/agistack.plan-todo/backend/src/routes.rs#L201)、计划策略和工具迁入可单独编译的包。用受限条件写入同时提交决议和唯一待派发记录。Host 保留归属、权限和条件更新能力。旧包的适配层在其工作清空前保留。
2. **交互。** 把卡片、待办、模式选择和 [Provider](../../plugins/agistack.plan-todo/ui/src/provider.tsx#L107)的状态恢复一起交付。区分批准失败、已批准等待派发、已派发和结果未知。刷新与重试不创建新的操作号。
3. **固定平台实验。** 用 V1 建立会话 A，在计划修订 7 等待审批。V2 修改卡片布局，并改变已有契约允许的一项续跑行为，例如把获批步骤标识加入续跑请求。分别用只改 UI、只改业务、两者同改的包做对照。检查实际发给 Agent 的内容和任务回执，不能只比页面上的版本文案。

| 测试动作 | 必须观察到的结果 |
| --- | --- |
| A 等待时切到 V2，在会话 B 创建计划，两个版本同时打开 | A 仍展示旧卡片，B 展示新卡片。A 走原业务，B 走新业务。聊天包未修改时两种依赖组合也能并存 |
| 在两个标签页对 A 提交相同决议，另提交相反决议和过期修订 | 只有一次状态转换和一次续跑。同一操作的重试得到原回执，冲突决议被拒绝 |
| 在提交决议后、发送后和收到回执前分别重启 | 从持久化状态恢复，先核对是否已收件。不得因回执延迟重复执行。界面能显示批准和续跑的各自状态 |
| 恢复前撤权、切换项目、删除原会话或伪造绑定 | 所有相关版本均拒绝未授权访问。旧令牌不能恢复原能力 |
| V2 已有待批计划时回退，再创建 C | C 走 V1，B 仍按 V2 完成，A 不重复提交，V2 引用归零后清理 |

**落点与退路。** [双库审批和中断恢复](../../tests/e2e/plugin_plan_upgrade.mjs)及[双端卡片测试](../../tests/e2e/plugin_plan_upgrade_ui.mjs)补充 [Host 的动态计划测试](../../apps/host/src/plugins/plan_todo_dynamic_tests.rs)、[任务场景](../../tests/e2e/plugin_tasks.mjs#L89)、[双端测试入口](../../tests/e2e/plugin_ui_upgrade.mjs)。分别在 SQLite 与 PostgreSQL 上核对审批和回执。派发有异常时保留已提交决定，停止未知结果的自动重发。平台或包仍需同步重编时留在本阶段。

## 阶段 3A　模型与执行

**从模型端口接入会话执行。** [模型提供者](../../plugins/agistack.llm-router/backend/src/plugin/llm_and_tools.rs)和 [Agent 激活](../../plugins/agistack.agent-runtime/backend/src/plugin.rs)已接入[按执行绑定的签名策略](phase-3a.md)。保留公共会话日志、工具管线、压缩、恢复和协议实现。决策类能力继续经 Agent 结构化工具调用并留审计记录。

- `llm-router` 用按执行绑定的模型流替代全局 Rust 模型句柄。宿主按获批目标代办网络与凭据使用。V1 正在流式返回时，用 V2 对新回合改变请求格式并切换兼容配置。在模型替身上分别核对两次实际请求、取消和持久化失败的反馈。
- `agent-runtime` 先走有背压与取消的受限双向流，再迁移会话命令、权限预设、业务 Provider 及恢复逻辑。单一平台分发器只送达原订阅。分别在模型流、工具执行、等待审批时切换，检查回合序号、投影、续写、取消、超时和重连。模型、工作区工具和开发工作区在其清单中均为可选，缺失时明确能力不可用。
- 修改位置包括 `crates/llm`、`crates/harness`、[会话租约](../../crates/harness/src/runtime/lease_fence.rs)、[动态路由](../../crates/api/src/dynamic_router.rs)、[Web 适配器](../../apps/web/src/plugins/packages/AgentProvider.tsx)。沿用 [WebSocket 集成测试](../../apps/host/src/plugins/agent_runtime_ws_tests.rs)，增加双连接和慢消费者。

**完成与回退。** 同一会话单写，审批回调、工具发现与流仍归原回合。取消一个回合不影响另一个，拒绝和异常仍经过工具呈现与后置策略，崩溃恢复补齐孤立结果。过期租约提交必须失败。回退只改新回合的入口，保留旧模型流和挂起审批，禁止把模型密钥或更大的授权复制到另一代。

## 阶段 3B　工作区、工具和辅助程序

0.3.0 的八个包已接入并行发布。下面保留验收设计。[实施结果](phase-3b.md)区分了任务执行、页面租约、工作区修订与设备授权，并列出当前验证范围。

已有 Agent 兼容端口可支持初期开发，完整联测与 3A 汇合。将工作区和 MCP 分两条线推进。平台继续负责沙箱、文件和设备授权，业务协议与处理逻辑由包提供。

| 插件 | 修改重点和独立换包实验 |
| --- | --- |
| `dev-workspace` | 终端与目录业务随包交付，平台按受限句柄维护 PTY。V1 设置 Shell 变量，换版重开旧标签仍可读，新终端使用 V2，删除会话只清理所属进程 |
| `tools-workspace` | 迁移工具定义、参数与结果处理。旧任务等待写入时切换工作区，按已批准的根和文件修订验证，禁止写入新目录 |
| `skills-rules` | 技能、规则与 Provider 一并换版。目录按挂载句柄清理，V1 和 V2 各自读取同名技能的不同内容，关闭 V1 后 V2 仍可用 |
| `ptc-wasm` | 按执行绑定外层工具和嵌套回调，延迟或取消 V1 的内层读取。V2 不能接管回调或扩大权限，取消后无注册残留 |
| `mcp` | 连接键包含逻辑名称和实例，分离配置写入权。两代各自完成握手与工具调用，刷新工具列表或释放连接只影响所属实例 |
| `browser` | 绑定实际程序、桥接目标和授权。让两个程序返回可区分的真实协议结果，核对标签归属，目标改变时拒绝沿用旧凭据 |
| `cua` | 每次调用重验设备和主体，单台设备串行处理物理输入。先用记录调用的替身验证顺序与撤权，再在隔离测试桌面实测受控输入 |
| `lsp` | 按工作区修订和程序版本连接。两个目录放同名文件并查询定义，旧任务仍定位原路径。无快照、缺少语言服务器和协议错误分别处理 |

**实现落点。** 在 [Host 工作区服务](../../apps/guest-adapters/src/lib.rs)、`crates/workspace-policy`、[组合工具](../../crates/harness/src/composite_tools.rs)、[MCP 管理器](../../crates/mcp/src/manager/sidecar.rs)及 `apps/{browser,cua,lsp}-mcp` 分离通用适配器和业务实现。三个下游都硬依赖 `agistack.mcp`。先补程序变体签名、摘要校验和进程回收，再接实际程序，验证正在运行的可执行文件和协议响应。保留 [工作区端到端用例](../../tests/e2e/plugin_workspace.mjs)，增加双版本和实机分组。

**完成与回退。** 先固定 MCP 只换下游，再固定下游只换 MCP。每次证明原任务可结束、设备不重复操作，跨版本取消和重复清理无效。独占资源无法接管时保留旧版。回退恢复目标入口，不能重置其他插件的连接、用户选择的目录或已生效的文件修改。

## 阶段 4A　按业务记录恢复执行

六个签名包的实现、回退规则和验证入口见[阶段 4A](phase-4a.md)。共享数据库验证覆盖调度和记忆修订，工作流与卡片仍依赖本机持久层。

**前置依赖。** 除 `memory-graph` 可独立提供基础能力外，本批其余五个包都要求 Agent 能力。工作流还要验证可选的工作区与 PTC，交付物要验证没有开发工作区时的行为。并行推进记录一致性、定时调度与只读界面。

| 插件 | 实施与验证 |
| --- | --- |
| `memory-graph` | 迁出正文、索引与蒸馏逻辑。索引按正文修订和删除标记更新。让 V1 嵌入延迟返回，V2 删除同一记录，正文与向量均不能复活。写索引失败单独反馈 |
| `workflows` | 在阶段 0 的基础上绑定定义摘要、输入和已完成步骤，按原版本恢复旧审批。新版改动同名定义后发起新任务，两条分支各按原定义运行。把工作流面板从调度页的固定导入迁为可选贡献 |
| `orchestration` | 以租户、项目、调度标识和期次唯一领取，向 Agent 发送可查回执的操作号。在领取、发送和确认之间切换并故障恢复，跨时区和夏令时边界保持原计划语义 |
| `observability` | 一次刷新内固定汇总和审计来源，显示绑定与失败阶段。在两次查询之间升级，结果不得来自不同实例。缺少可选提供者时保留基本面板 |
| `subagent-team` | 把具体任务操作从 Harness 迁入包，平台继续强制父子归属和事件顺序。旧父任务可等待或取消原有子任务，其他会话不能接管。任务板投影与事件一致 |
| `deliverables` | 用事务分配序号，按会话和工具调用号去重，分页使用稳定游标。两版并发追加，重试不产生额外卡片，异参重试明确冲突，回撤仍校验工作区和文件修订 |

**实施与测试位置。** 在相应包的 `backend`、`contracts` 和 `ui` 中交付业务改动。复用 `crates/schedule` 的时间计算和公共日志能力，检查 [Host 调度适配](../../apps/host/src/wiring.rs#L49)与 [任务板操作](../../crates/harness/src/subagent_tools/team_tasks.rs)。扩展 [任务](../../tests/e2e/plugin_tasks.mjs)、[子任务](../../tests/e2e/plugin_subagents.mjs)、[交付物](../../tests/e2e/plugin_deliverables.mjs)及工作区测试。

**完成与回退。** 恢复后已完成步骤不再执行，旧版不能领新期次或覆盖新修订。跨节点调度须在共享数据库中实证。回退保留定义、执行检查点、删除标记和派发回执。索引可以重建，外部通知按回执核对。

## 阶段 4B　Bot 与两种桥接

**实施结果。** 三个包自 0.3.0 起支持独立并行发布。新工作按发布修订领取，在途请求按原凭据续租。桥接委派保留原会话或原进程。停用和撤权会阻止继续执行。详见[升级边界与复验](phase-4b.md)。

**依赖。** [Bot 清单](../../plugins/agistack.bot/agistack-plugin.toml#L25)只要求模型。先用最小环境验证核心能力，再逐项启用工作区、MCP、Agent 桥和 ACP 桥。Agent 桥声明可选 Agent，缺失时应明确拒绝相关委派。

1. `bot` 将收件、任务执行和路由决策随包交付。复用 [工作领取](../../crates/bot-runtime/src/worker.rs#L227)，给新工作领取增加发布代次检查。已有任务续租和新任务领取分开，重领可更换凭据，稳定操作号不变。模型和工具调用按工作绑定，不硬编码提供者。
2. `bot-agent-bridge` 绑定委派、原桥和私有 Agent 会话。将[停用处理](../../crates/bot-bridge/src/lib.rs#L94)区分为单个版本退出和整项能力禁用。旧委派等待审批时发起新委派，验证两次操作互不取消、进度不混发。
3. `bot-acp` 按委派保存双向通道和[持久回执](../../crates/bot-bridge/src/receipts.rs#L45)。旧进程在升级期间接收一次决定，重连核对是否已经派发，原进程无法接管时不得盲目重启。

**完成与回退。** 扩展 [桥接测试](../../apps/host/src/plugins/bot_bridges/tests.rs) 与 [编译基准](../../tests/bench/tests/bot.rs)。用 SQLite 双执行者和两个共享 PostgreSQL 的独立进程，模拟切换、租约到期、过期提交、队列积压、撤权与回执丢失。同一消息只有一条有效领取路径，可核对的外部效果至多一次。结果未知时单独显示，停止自动重放。回退时仅恢复新任务领取权，已有委派继续使用其获准的通道和原回执。

## 阶段 5　移除过渡接线并验证交付

[实施结果](phase-5.md)按插件列出可复验的动作。当前工作树解除 Host 的直接业务后端依赖，默认发行版仍编入所需原生适配器。公开索引另有不同权限的发布线，不能把本地测试结果视为公网已发布。

1. **删除业务依赖。** 检查 [Host 构建依赖](../../apps/host/Cargo.toml#L14)、[工厂注册](../../apps/guest-adapters/src/lib.rs)、Harness 中固定的业务处理者与 [Web 注册](../../apps/web/src/plugins/packages/index.tsx#L1)。每迁完一个包，在最后一个依赖旧适配器的任务及其回退保留期结束后移除对应的具体实现、强制导出和静态兜底。旧包缺少公共接口时明确标记兼容范围。
2. **验证独立发包。** 用一套预先构建的兼容平台，依次只替换一个业务包。每包至少做一个可区分的业务动作和一次回退。对每个有 UI 的包核对模块、Provider、样式与 SDK 的真实来源。纯后端包核对对外行为，MCP 核对实际程序。无 UI 的 Profile 检查命令行或协议入口。
3. **验证市场与历史兼容。** 覆盖本地和在线来源、首次引导、降级、同版异内容、依赖组变更、不同实例配置、停用项、安全模式与签名失效。重跑离线样例、QuickJS、DSH 预览和会话临时插件。旧会话脚本不得跨会话出现或自动变成全局安装。
4. **验证长期运行。** 在相同机器、编译配置、并发量和业务输入下，分别采集单版、双版和释放后的指标。建议先在预热后连续执行 30 轮切换和回退，记录每轮起止点、加载耗时、提交至首个新请求的时间、P50/P95、峰值 RSS、JS 堆、连接、订阅、样式、Worker 和子进程数。先分开测下载与切换，再测完整升级。性能预算以同环境重复基线校准，继续执行现有硬预算。

**完成条件。** 对所有兼容升级，无主动撤权或外部故障时，升级引起的断流、丢失待批记录、跨任务写入和重复副作用均为零。新任务无需等待旧任务全部结束。回收后旧实例拥有的可释放资源为零，共享资源只保留有效使用者。对 ESM 和分配器保留的内存单列趋势，出现持续增长时定位引用来源。生产 JS 压缩体积仍低于 512,000 字节。

**未达标时。** 保留受影响包的兼容层及原工作归属，停止对该包声明双版本能力。对不可逆的格式变化先发兼容过渡包。未经验证的外部系统、平台变体和物理设备单列未测范围，不影响已验证包的独立发布。

## 复验入口

下列命令在现有工作树即可执行。新场景随相应阶段加入原测试目标，避免仅靠手工操作确认。编译前核对磁盘和依赖。

```sh
df -h .
make disk-usage
pnpm install --frozen-lockfile --prefer-offline
make check-plugins
make check-arch
cargo test --locked -p agistack-runtime -p agistack-plugins -p agistack-snapshots --no-fail-fast
cargo test --locked -p agistack-api --lib client_assets
make test-plugin-delivery
make test-plugin-history
make ci
```

`test-plugin-delivery` 和使用真实历史包的 `test-plugin-history` 需要在 `make ci` 之外运行。PG 存储集成测试另用临时数据库设置 `TEST_DATABASE_URL` 后执行 `cargo test --locked -p agistack-storage-pg -- --ignored --test-threads=1`。复验 Cloud 计划故障还需单独启动使用 PostgreSQL 和 S3 兼容存储的 Cloud，并经签名包走真实 HTTP 请求。只跑存储测试不能覆盖 Host 接线。

双版本和重启场景使用可控制的暂停点同步切换、回调和故障注入，按持久化结果和实际操作断言。跨机网络分区和物理设备输入仍需独立环境。审计初始结果保留在[审计报告](audit.md)。
