# AGI Stack 全插件架构审计与优化方案

2026-12-17 · 本地审计 · 参考项目 `deepseek-harness`（下文简称 DSH）

> 本文保留实施前的审计结果和旧代码位置。0.2.1 的实现、实包验证、兼容边界与恢复方法见[六批实施说明](plugin-architecture-implementation.md)。原有宿主适配器已移除，后文提到的旧文件名用于说明当时的行为。

**建议保留独立签名包和零特权宿主，优先修复安装后的业务行为。** 21 个第一方插件都能通过严格构建和本地签名验证。临时 Desktop Profile 里有 20 个成功激活，但新建会话返回 404，观测摘要只有处理标记，三个 MCP 辅助程序均未连接。直接推广自动安装会把这些问题带到每个新环境。

前两批工作应同时解决两个问题。用户从空目录启动时，应能得到一个可完成本地对话的最小配置。已启用插件返回成功时，应能从会话日志、工具结果或持久化状态验证实际效果。建议先完成本地对话、权限拒绝和回执这三条路径，再扩大默认安装范围。

[实测结果](#实测结果) · [逐插件审计](#3-逐插件审计与下一项验收) · [DSH 对照](#4-从-deepseek-harness-采用什么) · [目标架构](#5-目标架构与迁移方式) · [性能](#6-性能与容量) · [实施计划](#7-实施顺序回退与验收)

## 1. 审计范围与验证方法

本次逐个读取 `plugins/agistack.*/agistack-plugin.toml`，对照 Guest、宿主适配器、插件管理器、UI 装配和测试。覆盖 **21 个第一方包**，其中 18 个为 `wasm_module`，3 个为 `mcp`。合计 118 项路由声明（含 1 项 WS）、10 项必需依赖、13 项可选依赖。14 个插件有 Rust 契约包，11 个有 TypeScript 契约包，13 个有 UI 源包，10 个在清单中声明打包 UI。上述数字描述源码，不能用作业务通过率。

另外检查了 QuickJS、声明式包、会话插件、原生工厂和 DSH 导入路径。离线市场里的[四个示例](../crates/plugins/src/builtin_catalog.rs)与第一方插件分开计数。参考仓只读分析，未执行其插件。本文把实际进程返回值标为“实测”，源码中的明确分支标为“代码”，尚需运行环境确认的影响标为“待验证”。没有逐一调用全部业务路由。

### 依赖集中在哪里

23 项显式依赖的目标都能在源码中找到。10 项必需依赖集中在三处，这也决定了修复顺序。

- **6 项依赖 Agent 能力。** 交付物、观测、调度、计划、子任务和工作流依赖 `capability:agent-runtime`。插件被标记为活动后，这些消费者仍可能拿不到符合业务契约的结果。另有记忆蒸馏及 Bot 委派在部分操作中使用 Agent。
- **3 项直接依赖 MCP 插件 ID。** Browser、CUA、LSP 共同依赖 `agistack.mcp`。先修共享的连接请求和调用分派，再分别验收各辅助程序。若允许其他 ID 提供 MCP，应先明确连接协议版本和清理责任。
- **1 项依赖模型能力。** Bot 必需 `capability:llm`，Agent 桥和 ACP 桥可选。应保留未安装 Agent 时独立运行 Bot 的能力，不能通过强制安装 Agent 掩盖模型调用问题。

工作区能力另有 5 项可选依赖。工作区挂载失败时，其消费者依旧可能显示 active。管理页应显示缺失功能和可用替代路径，避免以单一启用开关表示所有能力。

### 生产路径与历史设计的差异

- [Host 生产装配](../apps/host/src/plugins/mod.rs)注册 PTC、记忆、文件目录、沙箱、MCP、工作区、模型、Agent 八组宿主服务。[Bot 工厂列表](../apps/host/src/plugins/bot_bridges.rs)为空。[Cargo 依赖](../apps/host/Cargo.toml)仍包含业务契约，旧后端主要以开发依赖参与测试。**生产注册的第一方原生工厂为零，宿主仍有业务逻辑。**
- [Profile 加载](../apps/host/src/wiring.rs)让 ACP 共用 Headless 的 YAML，磁盘状态按各自 Profile 保存。三个 YAML 的 `plugins` 都是空数组。[启动逻辑](../crates/plugins/src/lifecycle/bootstrap.rs)对已发现的磁盘包默认启用，再应用配置补丁。空数组不会下载包，也不代表禁止磁盘包。安全模式跳过磁盘激活，保留管理记录。
- [宿主入口](../apps/host/src/main.rs)启用包信任检查。[索引默认值](../crates/plugins/src/market.rs)同时包含 GitHub 与离线目录。[验签实现](../crates/plugins/src/agipkg/signature.rs)内置官方公钥，编译期可覆盖，Profile 可以添加信任项。索引可见、发布者可信、插件获权、实例就绪是四个独立判断。
- [配置批量事务](../crates/plugins/src/lifecycle/batch.rs)、[分阶段挂载与回滚](../crates/plugins/src/lifecycle/staged.rs)、[权限重载](../crates/plugins/src/lifecycle/permissions.rs)、[作用域清理](../crates/runtime/src/effect.rs)和[会话修订审批](../crates/plugins/src/session_plugins.rs)已有实现。后续方案沿用这些机制。

### 实测结果

在独立源码副本中用本地 SDK 构建。使用实际 `agistack-host`、临时数据目录和临时签名密钥，经 CLI 打包和验签，把公钥加入临时 Profile，再走正常安装队列。无风险豁免，无真实模型请求，无生产数据。启动用例使用本地模型设置。

| 检查 | 观察结果 | 说明 |
| --- | --- | --- |
| 新建 Profile | Desktop 插件列表为空。Headless 和 ACP 均退出，退出码 1，提示 Agent 未活动 | [启动前置检查](../crates/harness/src/acp_bus.rs)还要求固定 ID 和发送消息处理器。单独构建 Host 无法提供 README 的开箱对话 |
| 构建和安装 | 21/21 严格检查、打包、签名及验签成功。20/21 安装成功 | `dev-workspace` 挂载时报告 `guest requires an HTTP route` 并回滚，访问工作区返回 503 |
| 重启与安全模式 | 正常重启后 20 个 active，安全模式 20 个 disposed，恢复普通启动后 20 个 active | 证明活动集合可恢复。没有证明业务状态或外部连接已恢复 |
| Agent | 列会话和列预设为 200。新建会话、搜索会话均为 404 | 404 来自 `host.agent.op` 未实现的分支。清单和插件路由已经生效 |
| 模型与观测 | 用 UI 的 `provider_id=local`、`model=echo`、`activate=true` 配置模型，返回 400，要求 `provider`。观测摘要为 200，只有 `handled` 和 `topic` | 字段和成功语义均应按实际消费者校验 |
| MCP | Browser、CUA、LSP 状态接口均为 200，均有 `connected=false` | 实例挂载不代表服务连接。未执行网页操作、物理桌面操作或真实语言服务器查询 |
| Cloud 与 Chrome | 在临时 Cloud 环境安装三个签名包，登录生产 SPA 后可以看到 Bot 按钮，点击后未打开工作区 | 使用真实浏览器与本地服务，未验证 Electron |

## 2. 应优先修复的跨插件问题

P0 表示阻塞核心使用、权限判断或结果可信度。P1 表示相关功能默认开放前需要解决。P2 表示影响长期兼容、运维和性能。优先级是优化建议。

### P0　让会话命令产生可验证的业务结果

[Agent Guest](../plugins/agistack.agent-runtime/backend/src/guest.rs)把 HTTP 和事件转成 JSON 请求。agent_seam.rs 第 45–107 行只分派预设、权限读写、会话列表和删除五类请求，所有事件统一返回处理标记。清单有 24 项路由和 20 项请求处理声明。授权、消息、子任务、审计、记忆蒸馏共用这条路径，依赖方若只检查请求是否成功，会把空回执当成判断或执行结果。

**改法**　业务请求解析与错误映射归插件。复用现有 Harness 会话执行、权限校验、操作回执和恢复能力，通过有类型的受限接口调用。先接通创建、发送、订阅、取消、审批和恢复。发出请求只能获得操作编号或已确认的终态。授权必须返回明确的主体、会话和权限判断。未知操作返回明确的不可用错误，UI 隐藏未支持的贡献。长任务用操作编号异步推进，避免在 Guest 调用里一直等到模型结束。

**验收**　用新安装的签名包发出本地 echo 消息，在日志中读回同一轮和最终文本。断线重连后操作状态一致，取消与审批均有真实结果。观测返回符合契约的数据。用另一个 ID 的兼容提供者替换 Agent 时，上述消费者无需改代码。

### P0　统一拒绝、审批与授权语义

- [Plan Guest](../plugins/agistack.plan-todo/backend/src/guest.rs)产生 `short_circuit.result = { denied, reason }`。[Guest 拦截器](../crates/runtime/src/scoped_api/guest.rs)直接返回该结果，[Harness](../crates/harness/src/event_bridge.rs)只读 `denied_reason`，缺少时返回 Allow。该条拒绝没有被消费。其他独立守卫仍可能拦截，未实测实际写入。[批准处理](../plugins/agistack.plan-todo/backend/src/guest.rs)还会将缺失或无效的批准字段视为同意。
- [工作流并行分支](../plugins/agistack.workflows/backend/src/guest.rs)逐项等待，只汇总失败。子步骤的 `waiting_approval` 可能被父步骤报告为完成。顶层已有等待分支，可复用。
- [Wasm 回调](../crates/ptc-wasm/src/wasm_module.rs)和[插件管理事件](../crates/plugins/src/host_plugin_events.rs)对特定插件 ID、会话身份和非 Cloud 条件作特殊判断。该约定提高了更换实现的成本，不能推断任何同名插件自动拥有全部权限。

**改法**　将现有 `PreToolDecision` 对应的传输类型放入共享契约，明确继续、拒绝和等待审批。旧格式只在边界转换，未知决策和读取失败按拒绝处理。批准必须带明确决定和当前计划版本。并行分支逐项保存状态，存在待批准项就暂停依赖步骤。用由 Host 签发、绑定会话、调用者、操作和实例的限时授权替代按插件名推断身份。工具失败仍经过 Presenter 和 post policies。语义判断保持 Agent First，结构校验、权限和版本检查由运行时执行。

**验收**　真实 Wasm 计划模式下，写工具执行计数为零且用户能看到拒绝原因。缺字段、旧版本、重复批准和嵌套审批均有反例。停用插件或关闭会话后旧授权失效。Cloud 普通用户仍不能调用平台管理能力。

### P0　把身份、工作区和数据所有者传到资源层

[Wasm ABI](../crates/ptc-wasm/src/wasm_module/instance.rs)的 KV 使用租户和插件作用域。[Bot](../plugins/agistack.bot/backend/src/guest.rs)用一个固定键存放全部个人状态。当前键没有表达同租户的不同所有者。Agent 适配器（原 `agent_seam.rs`）修改共享权限预设，列表和删除分支没有使用事件主体。沙箱适配器（原 `sandbox_seam.rs`）用启动根和固定的 default 构造工具，目录服务（原 `fs_catalog_seam.rs`）检查相对路径在指定根以内，指定根还需与已授权挂载点关联。以上是代码层的隔离风险，未据此认定发生跨用户数据访问。

**改法**　沿用 [Workspace Policy](../crates/workspace-policy/) 和 Memory 适配器（原 `memory_seam.rs`）的主体解析模式。由宿主提供租户、用户、会话、已授权工作区引用和修订号。在真正读取、执行、审批恢复时重新解析并授权。插件传相对路径和工作区引用。个人、团队与租户共享数据明确分区。缺失所有者的旧数据保留待迁移，禁止直接归给下一个登录者。模型和 MCP 凭据只进入 ApplicationCredentialVault，Guest 通过有作用域的操作使用。

**验收**　同租户不同用户、不同租户同名会话、切换工作区、撤回授权和重启后重试各覆盖一组允许与拒绝用例。核对输出、实际访问的临时目录与持久化归属。缺主体不能自动提升到默认账户。

### P0　补齐打包检查与运行能力之间的缺口

[CLI 构建](../apps/host/src/plugin_cli/project.rs)和[安装预检](../crates/plugins/src/lifecycle/install.rs)可成功编译模块。[工作区插件](../plugins/agistack.dev-workspace/agistack-plugin.toml)声明了终端 WS，[Wasm 激活逻辑](../crates/ptc-wasm/src/wasm_module.rs)拒绝任意 WS，整个模块回滚。插件内其他 HTTP 功能随之不可用。

**改法**　让 CLI、预检、安装和重启复用运行能力检查。将终端双向流放在受限的通用传输适配器中，按插件实例和已授权终端绑定，支持撤销、背压与退出回收。先允许包显式拆出可选的终端贡献，未声明可选的必需能力应在安装前清晰拒绝。维持三种会话帧和终止错误，避免把终端字节混入会话协议。移除 WS 声明只能用于暂时关掉终端，不能算完成功能修复。

**验收**　无双向流能力时能在预检解释原因。具备能力时可用真实包切换目录、读取差异、打开和关闭终端，停用后无遗留进程。升级失败时保留旧工作区和有效路由。

### P1　MCP 从连接到实际调用必须可观测

三种辅助程序均已构建并放在 Host 同目录。运行中收到三条连接失败警告，三个插件仍是 active。代码显示[辅助程序装配](../crates/plugins/src/execution/mcp_sidecar.rs)发送 `{plugin_id, config}`，[MCP Guest](../plugins/agistack.mcp/backend/src/guest.rs)将整个对象放到 `body`，而宿主（原 `mcp_seam.rs`）直接从 `body` 顶层读取 `name`。这是可定位的契约错位。当前 [Wasm 错误映射](../crates/ptc-wasm/src/wasm_module.rs)会合并事件错误，实测日志不足以证明这是唯一原因。

**改法**　用一个共享的连接请求类型，统一显式连接、声明式挂载、重载和清理。由宿主解析允许的程序、参数、工作区和凭据引用，保留 Cloud 禁用 stdio 的策略。连接按实例持有，停用时断连。状态页读取当前连接状态，展示可重试的失败原因。目录里发布的动态工具必须有对应的调用处理器，验证从发现到执行再到回收。不要让单个可选服务的失败拖垮其他插件。

### P1　让 Web 与 Desktop 使用同一版本的贡献

实测在本地 Cloud 模式安装签名版模型、Agent 和 Bot，使用生产 SPA 登录无头 Chrome。顶栏 Bot 按钮可见，点击后等待 5 秒仍未出现工作区对话框，未收到浏览器页面异常。并行审计的组件对照测试中，无入口的旧注册分支可导航，真实清单的动态入口没有触发导航。

1. [Bot 清单](../plugins/agistack.bot/agistack-plugin.toml)指定了入口和命名导出。[动态插槽](../apps/web/src/host/syncPluginUiSlots.tsx)传入通用插槽属性，只有静态分支注入 [Bot 按钮依赖的 open](../plugins/agistack.bot/ui/src/BotHeaderAction.tsx)。用强类型的激活回调或 SDK 导航，校验目标视图所有权，给真实带入口的按钮加点击测试。
2. [SPA 注册表](../apps/web/src/plugins/packages/index.tsx)预装视图、设置和 Provider。[画布](../apps/web/src/host/HostCanvasRenderer.tsx)先查静态实现，[设置页](../apps/web/src/host/UnifiedSettingsAssembler.tsx)也依赖静态注册。包更新后可能仍展示旧组件。直接倒置优先级也会出错，例如[工作区入口](../plugins/agistack.dev-workspace/ui/src/index.ts)默认导出文件夹设置，终端是命名导出。先让每种贡献明确入口、导出名、SDK 版本和清理方法，再迁移加载优先级。加载失败应隔离该贡献并可重试。
3. [启动读取](../apps/web/src/host/HostBootstrap.tsx)与[后续订阅](../apps/web/src/host/HostAppShell.tsx)存在时间间隔，热更新依赖宿主事件检查权限。建议通过现有 SSE 按身份发布 UI 版本变化，先订阅，再给基线，重连或队列溢出时重新拉取。用户切换和卸载时清理旧 SDK、样式、监听和请求。保留服务端授权，不能为刷新 UI 扩大发布或检查权限。
4. [SDK 发布事件](../apps/web/src/host/PluginUiSdk.ts)经 [Host 客户端](../apps/web/src/services/hostApiClient.ts)进入[管理员发布通道](../crates/api/src/routes_host_admin.rs)。建议分离插件身份发布和管理员操作，按当前用户权限、实例授权和主题声明的交集判定。会话动态 UI 也沿用 Rust DTO 导出，消除[手写载荷](../apps/web/src/host/useSessionDynamicPlugins.tsx)与[后端定义](../crates/plugins/src/session_plugins.rs)的漂移。

## 3. 逐插件审计与下一项验收

插件名省略统一前缀 `agistack.`。链接指向当前执行代码或对应声明。除 `dev-workspace` 外，以下包都在临时 Desktop 环境中成功挂载。表中没有标为实测的结论来自源码检查，验收列均为待实施的用例。

| 插件 | 优先级 | 发现 | 优先验证的业务结果 |
| --- | --- | --- | --- |
| [agent-runtime](../plugins/agistack.agent-runtime/backend/src/guest.rs) | P0 | 会话创建和搜索实测 404，命令只得到处理标记 | 发送、取消、审批后，HTTP、ACP 和日志能读回同一结果 |
| llm-router（原 `llm_seam.rs`） | P0 | [UI 提交](../plugins/agistack.llm-router/ui/src/llm/ProviderEditor.tsx)与宿主字段不符。配置改内存，测试、删密钥与网络策略分支固定回成功，Bot 生成返回空文本 | 配置后下一轮实际使用选定模型，重启仍生效。删除凭据和策略拒绝可由独立读取确认 |
| [plan-todo](../plugins/agistack.plan-todo/backend/src/guest.rs) | P0 | 拒绝字段错位，批准缺省为真 | 真实 Guest 阻止写入，必须批准当前版本才切至执行 |
| [workflows](../plugins/agistack.workflows/backend/src/guest.rs) | P0 | 并行步骤顺序执行，嵌套审批状态丢失 | 分支暂停、失败与取消都向上汇总，恢复后已完成步骤不重跑 |
| [dev-workspace](../plugins/agistack.dev-workspace/agistack-plugin.toml) | P0 | 实测 WS 导致包回滚。切换根与沙箱使用不同状态 | 实包挂载、目录切换、终端关闭、旧目录授权撤销 |
| [tools-workspace](../plugins/agistack.tools-workspace/backend/src/guest.rs) | P0 | 调用只转发工具和参数，缺少已授权的会话工作区快照。状态请求失败还可返回 ready | 两个会话使用不同根目录，切换或停用后旧调用不能落入默认根 |
| [bot](../plugins/agistack.bot/backend/src/guest.rs) | P0 | 一个键承载个人状态，部分控制只回成功，查询操作固定为完成。实测顶栏无法打开 | 用户隔离、真实追加记录、取消、重启恢复、UI 点击与状态刷新 |
| [bot-acp](../plugins/agistack.bot-acp/backend/src/guest.rs) | P0 | 写 KV 后回 completed，未见该分支向 ACP 端点发送任务 | 复用现有协议桥，端点接收与完成分开。断连恢复不能产生重复委派 |
| [bot-agent-bridge](../plugins/agistack.bot-agent-bridge/backend/src/guest.rs) | P0 | 清单无依赖，运行时固定请求 Agent ID。缺失结果也报告完成，取消错误被忽略 | 按能力绑定提供者，缺少 Agent 时明确降级，完成与取消只接受确认回执 |
| [orchestration](../plugins/agistack.orchestration/backend/src/guest.rs) | P0 | HTTP 创建记录写入 default 所有者，工具路径取事件租户。计划写入 KV，[装配](../apps/host/src/plugins/mod.rs)未消费传入的调度持久化端口 | 统一所有者和调度存储，到期真的触发，重启和抢占只产生一次有效执行 |
| [plugin-tools](../crates/plugins/src/host_plugin_events.rs) | P0 | 管理调用依赖固定来源及特殊会话身份 | 管理、查询与提案分别获权，作用域过期后拒绝，替代实现无需增加 ID 例外 |
| [mcp](../plugins/agistack.mcp/backend/src/guest.rs) | P1 | 连接对象层级不符。能发现动态工具，Guest 未提供通用 MCP 工具调用分派 | 连接测试服务、调用一项工具、动态刷新、撤权断连和重启恢复 |
| [browser](../plugins/agistack.browser/agistack-plugin.toml) | P1 | 实测 mounted 但未连接 | 使用临时浏览器配置打开本地测试页，停用后连接被回收 |
| [cua](../plugins/agistack.cua/agistack-plugin.toml) | P1 | 实测 mounted 但未连接 | 帮助程序缺失或系统未授权时提示原因，在授权环境验证只读能力 |
| [lsp](../plugins/agistack.lsp/agistack-plugin.toml) | P1 | 实测 mounted 但未连接 | 测试项目能定位定义，切换工作区后旧实例释放 |
| [deliverables](../plugins/agistack.deliverables/backend/src/guest.rs) | P1 | 实测差异查询因无工作区处理器返回 503。工作区服务（原 `dev_workspace_seam.rs`）仍固定空差异或回滚冲突 | 缺可选依赖时仍能读交付物。临时 Git 仓库只有已审阅且未变化的内容能还原 |
| [observability](../plugins/agistack.observability/backend/src/lib.rs) | P1 | 实测摘要透传通用处理标记，无法据此显示真实指标 | 本地一轮调用产生可查询的摘要和审计事件，授权过滤有效 |
| [memory-graph](../plugins/agistack.memory-graph/backend/src/guest.rs) | P1 | 图查询实测返回节点、边与项目字段。蒸馏依赖 Agent 的会话事件回执 | 无 Agent 时保留图查询，蒸馏明确不可用。有 Agent 时结构化决策、写入与审计一致 |
| [subagent-team](../plugins/agistack.subagent-team/backend/src/plugin.rs) | P1 | 依赖 Agent 的创建、等待和取消事件，通用响应不能确认子会话存在 | 创建成功才发目录事件，等待、取消和父会话关闭可追踪 |
| ptc-wasm（原 `ptc_seam.rs`） | P1 | 嵌套回调来源为 host，[回调接收方](../crates/harness/src/composite_tools.rs)要求特定插件 ID | 分别测纯计算和受权嵌套调用，验证调用预算、超时及清理 |
| [skills-rules](../plugins/agistack.skills-rules/backend/src/guest.rs) | P1 | 从工作区快照退回默认根，逐文件调用。部分读取失败被当作空内容 | 绑定有效目录，批量提取元数据，分页可区分空结果、截断和读取异常 |

## 4. 从 DeepSeek Harness 采用什么

参考路径相对本地 `deepseek-harness/`。优先迁移行为约束和失败测试。继续使用 Rust 内核、Wasm 隔离、受限事件总线、Profile 事务及统一 SPA。

| DSH 源码与测试 | 可借鉴的机制 | AGI Stack 的落点 |
| --- | --- | --- |
| `packages/boot/app-boot/src/profile.ts:789–816`、`compatibility-preflight.ts:180–186` | 按顺序合并 Bundle 和用户覆盖，记录被跳过的 Bundle 与原因 | 在[补丁合并](../crates/plugins/src/config/patch.rs)和[启动](../crates/plugins/src/lifecycle/bootstrap.rs)之前给出安装与缺失能力预览。保持用户显式停用优先，组合包不携带密钥或隐式授权 |
| `vendor/cordis/src/fiber.ts:431–470,639–667`、`scripts/cordis-core-lifecycle.spec.ts` | 依赖实例变化触发重挂载，清理只执行一次并逆序释放 | 复用 EffectStack 和 staged lifecycle。以实例变更触发依赖重绑定，测试迟到激活不能覆盖已停用实例 |
| `packages/boot/plugin-manager/src/types.ts:172–188`、`tests/package-reload.spec.ts` | 区分持久化变更、应用结果与所处阶段 | 扩展[安装任务](../crates/plugins/src/task_queue.rs)和诊断 DTO。分别显示已保存、待重启、被覆盖、应用失败、已取消及可选能力降级 |
| `packages/core/tools/src/step.ts:7–45`、`tests/registry-composition.spec.ts:329–353` | 一次模型步骤只执行本步骤声明的工具实现，替换对下一步生效 | [发现时已有快照](../crates/harness/src/event_bridge.rs)，[调用时](../crates/harness/src/event_bridge.rs)只有只读分支使用它。写入、控制和嵌套调用也用 [RequestSnapshot](../crates/runtime/src/event_bus/request.rs) 校验作用域、所有者和注册序号 |
| `packages/client/ui-slots/src/client/index.ts:25–29,100–140`、`tests/type-chain.client.spec.tsx` | 插槽类型表达可用注入与上下文 | [PluginUiSdk](../packages/plugin-ui-sdk/src/types.ts)按插槽名约束属性，缺少必要导航和注入时编译失败。同一入口多个贡献分别指定导出名 |
| `packages/client/hmr/src/plugin-events.ts:65–98`、`packages/client/modules/src/client/entries.ts:282–337`、`apps/web/tests/client-plugin-live.e2e.ts` | 每次重连先订阅并下发按身份过滤的基线，忽略旧版本异步结果，局部失败可以重试 | 对现有 UI assembly 增加按权限过滤的版本通知，保持有界队列，测试双窗口、离线重连、授权变化、模块加载失败。过滤后的全局序号跳跃不能直接判作丢帧 |
| `packages/boot/plugin-market/src/index.ts:365–424`、`tests/market.spec.ts` | 合并同源并发请求，来源删除后丢弃迟到结果 | [现有缓存](../crates/plugins/src/market.rs)按索引 ID 命名。建议以规范 URL、格式、公钥标识和配置代次判断可复用性，换源或换钥后重新验签，断网时标明缓存时间 |

**保留项目自己的边界。** DSH 的 `packages/util/official-bundles/src/plugin-manager.ts` 包含受保护插件集合，`packages/extensions/cordis-host-runner/src/sandbox.ts` 明确说明动态 Node 上下文的隔离局限。本项目让宿主保留生命周期、UI 装配、事件、路由与安全五类平台职责。全部业务插件均可停用和替换，只受依赖与授权约束。模型路由、监督、蒸馏、语义推荐与歧义判断继续通过有审计记录的结构化 Agent 工具调用完成。

### 互操作实测

直接调用本仓公开 Rust 函数读取本地数据，不加载 DSH 代码。结果限定在当前两个仓库的格式上。

| 输入与调用 | 实测结果 | 优化建议 |
| --- | --- | --- |
| 用 `packages/boot/plugin-market/tests/parse.spec.ts:9` 的 `format: 1`、`plugins[]` 和 `source.type=npm` 样例调用 [parse_dsh_v1_index](../crates/plugins/src/market_parsers.rs) | 返回 `$.version: missing integer version field`。以 `version: 1` 和 `packages[]` 构造的本仓对照样例解析出 1 个包 | 保留本仓既有索引与短键格式，另加严格的 DSH Format 1 适配器。供应来源、版本、引擎范围、下载方式分别映射，不从 npm 名猜测可执行制品 |
| 对 `packages/bundle/web-app` 和 `packages/bundle/sdk-preset` 调用 [load_package_manifest](../crates/plugins/src/manifest.rs) | 分别在 package.json 第 54 和 42 行返回 `invalid type: sequence, expected a string`。DSH 支持有序数组，[本仓](../crates/plugins/src/manifest.rs)只接收单字符串 | 兼容读取单值及有序数组，仅转换明确支持的操作。保留未知字段诊断。当前[安装端](../crates/plugins/src/lifecycle/install.rs)记录待重启，不能据此承诺已应用 DSH 配置 |

市场展示按三个层次描述。**可浏览**表示元数据可解析。**可转换**表示可以预览并应用受支持的声明式配置。**可执行**还必须通过本仓的制品校验、来源策略、ABI、依赖、作用域与能力检查。Node 专用组件只能展示或提示需要移植。添加兼容解析器时保留旧索引 URL 和用户设置，避免直接改变现有 `dsh_v1` 的解释。

## 5. 目标架构与迁移方式

### 配置和生命周期

1. **确定所需能力。** 分发阶段使用已签名的本地包或显式选定的市场源，首次安装沿用现有检查与授权流程。Desktop 提供可选对话和开发组合，Cloud 由平台管理员部署，Headless 与 ACP 也提供非 HTTP 的本地安装途径。基础对话需要会话执行与可用的本地模型，工作区、Bot、浏览器和 CUA 不作为所有模式的前提。保留完全空白的管理模式。已有 Profile 不因升级被自动重新启用或扩权。
2. **先预检再挂载。** 按已有依赖图解析提供方并检查实际传输能力、配置和授权。唯一匹配时可以结构化绑定。多个候选优先使用用户显式选择，需语义判断时交给 Agent，启动时无可用决策者则返回待配置原因。必需依赖缺失只阻止依赖者，可选依赖缺失只撤下对应功能。
3. **分阶段切换。** 在现有事务内准备依赖、处理器、资源和回收动作。全部必需贡献就绪后更新活动实例。若挂载失败，回到旧版本，保持路由、权限、补丁和 UI 一致。耗时外部连接以有界任务执行，避免持有配置锁等待远端服务。用户可看到当前动作、结果、缺失能力和恢复建议。
4. **执行和回收。** 用宿主当前主体和作用域获得注册引用。工具替换后，旧步骤尚未发出的调用返回过期错误并重新发现。已经提交的写操作先查回执，结果未明时禁止自动重放。卸载先撤销入口，再取消待处理任务，逆序释放流、子进程、作用域和前端订阅。安全模式保留检查、修复和卸载能力。

### 插件、SDK 与资源适配器的职责

| 归属 | 应承担 | 迁移切入点 |
| --- | --- | --- |
| `plugins/<id>/backend` 和 `contracts` | 业务状态机、操作语义、输入输出、实际可用的贡献、业务错误 | 从 Agent 和 LLM 的 `method + path + body` 转发开始。将 HTTP 映射放回各插件，端口只接受有限操作和具名参数 |
| `crates/plugin-abi`、SDK 和 runtime | 可移植的调用上下文、类型化结果、取消、作用域、事件和回收 | 先做向后兼容的能力协商。公共 ABI 不引入异步运行时或系统时钟。私有业务类型不扩散到平台总契约 |
| `crates/plugins` 和 `crates/api` | 包信任、生命周期事务、实例解析、授权、隔离路由及装配 | 保留现有安装队列、版本检查和会话审批。对不支持的工具、传输和权限返回可识别的结构错误，隐藏内部路径与密钥 |
| `apps/host` 及已有 Rust 服务 | 对模型、持久化、文件、沙箱和进程执行已授权操作 | 复用 Harness、工作区策略、Vault、MCP 和调度服务。去掉按业务 HTTP 路径分派的宿主分支，避免新增第二套会话或调度实现 |
| `apps/web`、`packages/plugin-ui-sdk` 与插件 UI | 通用装配、命名导出、受限 SDK、可撤销的展示状态 | 先迁移 Bot 按钮，再迁移设置、视图、Provider 与侧栏。为 plan-todo、skills-rules、workflows 补齐独立贡献或明确保留为组合层依赖。使用生成 DTO 与同一套 Web/Desktop 测试 |

旧的 `in-host` 测试可保留作业务语义参考。每次把一个业务操作移入 Guest，就用同一个输入在真实安装包上验证状态变化和失败路径。无需恢复不可关闭的原生业务工厂。长期存在的原生资源通过窄接口提供，插件卸载后停止接收该实例的新调用。

### 会话插件和其他运行形态

- [会话插件](../crates/plugins/src/session_plugins.rs)已经按租户与会话维护内存修订，批准时重查原提案，关闭时回收注册。[客户端插槽检查](../crates/plugins/src/client_slots.rs)已有带超时的请求和响应。明确临时生命周期，重启不自动重放可执行内容。要支持恢复时只恢复经授权的提案与状态，在当前用户和会话下重新判定有效性。
- [QuickJS 与声明式包](../crates/plugins/src/execution/package.rs)保留预编译检查、效果清理和资产挂载。QuickJS 跳过 WS，而 Wasm 在激活时拒绝，应统一预检语义。资产挂载和 MCP 连接失败都要在诊断中体现，不能只依赖日志。对同一份撤权、取消和资源回收用例分别跑两种引擎。
- **发布与信任。** [单包工作流](../.github/workflows/plugin-release.yml)未显式安装 wasm32 目标及 UI 依赖。[市场工作流](../.github/workflows/plugin-market-index.yml)已配置它们，但 push 路径只覆盖 9 个插件，发布循环手列 21 个，定时任务仍可触发。建议两者共享工具链和构建步骤，按工作区发现插件，PR 用临时密钥离线试装。发布阶段同版本同内容可跳过，同版本内容变更要求新版本。使用受信公钥的正式索引须有可验证签名。区分[更新时的版本降级策略](../crates/plugins/src/lifecycle/install.rs)与索引新鲜度，不能用验签替代新鲜度检查。

## 6. 性能与容量

本机 macOS 上运行 `make bench`，三个编译基准均通过。[引擎用例](../tests/bench/tests/plugin_engines.rs)对同一增量操作和拦截器各调用 1,000 次，包含事件总线、授权和载荷转换，排除编译。不含真实模型、网络、浏览器交互和多租户并发。

| 运行形态 | 工具 P95（微秒） | 拦截器 P95（微秒） |
| --- | ---: | ---: |
| 测试用原生实现 | 4.17 | 4.17 |
| Rust Wasm | 13.50 | 16.88 |
| QuickJS 逐次执行源码 | 903.62 | 942.25 |
| QuickJS 预热复用 | 40.79 | 45.17 |

保留按身份隔离的预热复用。当前测量不能推出实际会话吞吐量，也没有证据支持为了这点开销把业务重新编进 Host。建议优先测以下三个可明确构造的负载。

| 约束 | 优化方式 | 下一轮可执行验证 |
| --- | --- | --- |
| [每个挂载一个互斥槽](../crates/ptc-wasm/src/wasm_module.rs)，默认 5 秒包含排队和宿主等待，内存上限默认 16 MiB | 慢操作返回可恢复的操作编号，针对无状态读请求再评估有界并发。保留写入序列和跨主体内存隔离 | 用阻塞的测试模型及多个普通查询测排队与执行 P95，验证取消能回收槽位、不同用户不会复用对方内存 |
| [单次宿主请求上限 256 KiB，每次调用最多 128 次宿主访问](../crates/ptc-wasm/src/wasm_module/instance.rs) | Bot 消息、交付物和运行记录分条追加，按游标分页，比较修订号后写入，禁止将读错当空库 | 让历史总量超过单帧预算，确认仍可增量追加、重启读取和幂等重试。单条超限给出明确错误 |
| 目录服务（原 `fs_catalog_seam.rs`）最多列出 500 个文件，Guest 再逐项读取 | 批量返回有界元数据和下一页游标，按工作区版本失效。文件按上限读取，避免先读全量再截断 | 用超过 128 项的技能目录、超过 500 个文件的混合目录和单个大文件验证完整翻页、调用次数及峰值内存 |

生产 SPA 按仓库的 `gzip -c apps/web/dist/assets/*.js | wc -c` 口径为 **414,634 字节**，低于 512,000 字节预算。该口径未计入动态下载的市场模块。迁移 UI 后同时跟踪壳体、首次打开插件的额外传输量和重复依赖。保留共享 React 与 SDK，避免每个包各自加载一套。

## 7. 实施顺序、回退与验收

按业务路径拆分。优先完成第 1、2 批，随后工作区与界面可并行推进。每一批先补会失败的测试，再改实现，最后验证新装、旧配置升级和失败恢复。无需另立一套插件清单或人工放行环节。

| 批次与负责模块 | 改动和依赖 | 验收及回退 |
| --- | --- | --- |
| 1 · `crates/plugins`、CLI、发行流程 | 增加能力预检和无 HTTP 安装途径。建立临时签名包测试，复用现有安装队列。暂不扩大默认启用范围 | 空目录可解释缺失依赖，已停用项不被重装。失败不改旧包和 Profile，仍可安全模式启动 |
| 2 · Agent、LLM、Harness、策略 | 修复消息、授权、审批、拒绝和模型配置，绑定工具注册序号。完成本地最小对话配置 | 四种 Profile 使用真实签名包完成本地回合。审批、撤权、替换与取消反例通过。失败时回到上一可用签名包，未实现功能显式不可用 |
| 3 · Workspace、MCP、PTC | 在第 2 批身份上下文上接入工作区版本、受限双向流、MCP 连接与嵌套回调 | 实际文件、终端与测试 MCP 工具有可核对结果。拔掉可选提供方只影响对应能力。故障时撤销相关能力并保留其他插件 |
| 4 · Bot、调度、工作流及其依赖方 | 接入真实任务回执和现有调度服务，分区存储，迁移旧状态。恢复观测、蒸馏、子任务与交付物 | 写入中断、重启、过期审批和多用户切换均可恢复。迁移前保留旧数据，采用可重入转换，禁止两个调度器同时派发同一任务 |
| 5 · UI SDK、Web、Desktop | Bot 插槽可先单独修复。按贡献类型逐步移除静态优先级，重连同步 UI 版本 | 同一签名包在 Chrome 和 Electron 完成首次打开、更新、停用和恢复。单个模块加载失败不影响壳体。回退按匹配版本恢复，避免旧组件调用新接口 |
| 6 · 市场与性能 | DSH 元数据解析可独立开发。接入隔离的只读预览，再做支持范围内的转换。补多租户与容量基准 | 两种市场样例均能正确分类，无法执行的包不出现安装承诺。换源后旧缓存不可见。保留本仓旧格式与本地离线安装 |

### 已执行的验证和剩余范围

- **结构和 SDK**　`make check-plugins` 通过 5 个 Cargo 依赖边界测试及 20 个前端边界测试。`make check-arch` 通过 8 项约束。`make wasm` 和 `make test-quickjs` 均通过。离线目录的 4 个示例经 `export_curated` 导出 7 个版本，均通过预构建打包，未对这 7 个版本逐一执行安装。
- **Rust 与 CLI**　`cargo test --locked -p agistack-runtime` 通过 67 项，`cargo test --locked -p agistack-plugins` 通过 125 项，默认忽略的两个 Guest 用例已由上述专项目标单独运行。`make test-plugin-cli` 通过 3 个 Rust 测试和 7 个 Node 测试。Host 的 `profile_snapshot_tests` 通过 7 项。
- **Web**　`make test-web` 通过 90 个文件、505 项测试，包含前述前端边界测试。`pnpm --filter @agistack/web build` 成功。另用实际构建的 SPA 与临时 Cloud Host 在 Chrome 复测 Bot 入口。通过的单元测试不能消除本次实测的点击失败。
- **生命周期**　在隔离副本为每个包执行 `plugin check --strict`、`pack`、`sign`、`verify --trusted-keys`。用[现有进程助手](../tests/e2e/lib/host_process.mjs)启动临时 Desktop，按必需依赖先装提供方，再用[安装助手](../tests/e2e/lib/scenario_helpers.mjs)提交已验签制品，显式关闭风险豁免。非级联停用仍有依赖方的 Agent 返回 400。观测插件单独停用成功，摘要变为 503，再启用后恢复为 200，但内容仍是处理标记。重启和安全模式结果见第 1 节。
- **未覆盖**　本次没有执行完整 `make ci`、真实 Electron 客户端、外部付费模型、真实 ACP 委派、生产 PostgreSQL/S3、多机分区、外部设备操作或线上发布。Cloud 验证限于本机临时环境，未据此认定租户隔离已获生产验证。

### 现有自动化为何没有发现这些问题

[四配置快照](../apps/host/src/plugins/profile_snapshot_tests.rs)检查的是七个 Host 处理器存在性。工作区和 Bot 快照手动注册原生工厂。[全工厂重装测试](../apps/host/src/plugins/profile_snapshot_tests.rs)从已注册行生成期望集合，当前空 Profile 的空集合也能满足断言。[Wasm 测试](../crates/plugins/tests/wasm_module_guest.rs)用测试 Agent 提供响应，能够证明观测 Guest 调用授权有效，不能证明真实 Agent 提供指标。[现有客户端测试](../apps/web/scripts/plugin-browser.mjs)以示例插件为主，部分步骤假定工作区或计划插件已在环境中。

建议把真实包安装与消费者断言纳入现有测试。用临时 Profile 明确安装测试所需能力，并断言至少执行过实际业务操作。把 [CLI](../tests/e2e/plugin_cli.mjs) 的签名与失败恢复流程复用到第一方包，在 [CI](../.github/workflows/ci.yml) 增加安装、交互及重启测试。每次验证都从调用者能读回的结果判定成功，例如重新读取会话、核对写工具调用次数、确认 UI 对话框打开、检查卸载后的处理器与子进程已回收。
