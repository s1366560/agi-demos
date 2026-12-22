# 阶段 5　独立升级与交付验收

[迁移计划](migration.md) · [持续运行基准](soak.md) · [双版本试点](phase-1.md) · [计划审批](phase-2.md) · [模型与执行](phase-3a.md) · [工作区与进程](phase-3b.md) · [业务记录与调度](phase-4a.md) · [Bot 与桥接](phase-4b.md) · [目标架构](architecture.md) · [改造前审计](audit.md)

阶段 5 最初覆盖 **22 个插件**。当前另有两个云插件也支持并行版本，后续运行模式见[按需激活与独立运行](activation.md)。测试在临时 Profile 中用同一平台进程和相同依赖，单独切换一个签名包。对有在途工作的包，切换后发起新工作并核对旧任务或旧页面。对查询和记录类操作，核对同一数据在不同版本的结果和持久性。回退后用新动作辨别恢复的版本。涉及重启的用例另行验证持久化恢复。并行期间不要求撤销已经完成的写入，关闭权限、变更授权和外部故障仍应中止受影响的操作。

## 已移除的接线与仍需编译的部分

- [Host 生产依赖](../../apps/host/Cargo.toml)不再直接引入插件后端。在[启动入口](../../apps/host/src/main.rs)删除了业务工厂清单和两组逐项注册调用。旧原生工厂夹具只供测试。[精简构建](../../tests/e2e/plugin_standalone.mjs)关闭默认特性，正常依赖树没有插件后端。该构建可安装并激活签名 Wasm，缺少原生能力时在发布前拒绝请求，不能用它替代全功能发行版。
- [完整发行版](../../apps/guest-adapters/Cargo.toml)仍编入 **16 个现用原生适配器**，另有 1 个可关闭的历史计划适配器。22 个 Wasm 包中，6 个没有 `host.service` 续接，其余 16 个由签名 Wasm 执行可换版的策略和操作，使用[编译期选择的服务](../../apps/guest-adapters/src/lib.rs)完成进程、会话、存储、调度、模型 I/O 等操作。Browser 和 LSP 为 MCP 包，右栏已经迁移到 Wasm。CUA 保留主线 Wasm 实现和 macOS 助手。服务只在契约匹配后按需初始化，按代创建和释放运行资源。整个发行版共用的端口和持久化服务不随单个租约销毁。
- [运行时](../../crates/runtime/src/scoped_api/service.rs)从受信契约解析服务名，拒绝多服务、通配符和重复注册。目录发现和预检不实例化工厂，首次使用再复核工厂契约。[并发用例](../../crates/runtime/src/provider_tests.rs)覆盖八个修订同时访问、重复注册和错误所有者。项目级条件写入与[记忆租户选择](../../plugins/agistack.memory-graph/contracts/src/storage.rs)使用共享接口。
- [事件总线](../../crates/runtime/src/event_bus/request.rs)将声明、授权和实际注册与当前任务绑定。[工具](../../crates/harness/src/event_bridge.rs)、[嵌套调用](../../crates/harness/src/composite_tools.rs)和 [ACP](../../crates/harness/src/acp_bus.rs)按注册层级和实际提供者处理请求。仅有同名注册无法获得资格。记忆提炼沿用会话工具身份。继续保留协议规定的消息来源名。
- [Web 生产包检查](../../apps/web/src/plugins/packages/bundle.test.ts)扫描实际输出的所有代码块。业务组件、状态、样式和新包词典均从获授权的签名入口加载。9 个需要宿主组合的包通过 [SDK](../../packages/plugin-ui-sdk/src/types.ts) 的 `agistackUi.ports` 提供版本化接口，[组合层](../../apps/web/src/plugins/packages/composition.ts)不再强制新版提供同名顶层导出。未识别的端口版本、缺失入口、权限拒绝都不能触发静态业务组件。工作区入口可用而仍在加载时，Agent 等待其草稿状态。会话历史恢复不再重建输入框。
- [面板释放](../../crates/api/src/client_leases.rs)和[资源票据](../../crates/api/src/client_tickets.rs)一起处理。关闭面板撤销该租约历次签发的票据，清除同路径 Cookie，保留另一窗口的票据。退出账号处理该登录会话，新登录接管的面板继续有效。[并发和换号测试](../../crates/api/src/client_lease_scope_tests.rs)验证续租与关闭的竞态。

**可独立发布的边界。** 可替换的是现有契约内的 Wasm 业务行为、UI、词典、样式及受支持的签名进程程序。默认发行版仍包含原生实现，修改其中的 Rust 代码、扩充授权面或引入新平台能力需要新平台版本。移除对应特性前，需确认所有在用包及回退保留期内的旧包均已不再调用该适配器。仅当前计划包已解除对旧计划服务的依赖，依赖旧服务的历史审批仍需要 `legacy-plans`。本轮没有删除旧任务的读写通道。

## 每个包如何辨认实际执行的版本

下列动作由测试临时修改业务策略、组件或程序生成，测试用第二版仅存在于临时目录。逐个核对升级和回退时的可观察结果。不同插件没有统一的切换单位，页面、会话、任务和持久化记录分别持有自己的版本。

| 插件 | 可区分的操作与恢复检查 |
| --- | --- |
| [plugin-tools](../../crates/plugins/tests/parallel_tools.rs) | 挂起列表调用，另一版计算数量，回退后新发现恢复列表，两个既有句柄仍按各自原版调用 |
| [rightbar](../../tests/e2e/plugin_parallel_ui.mjs) | 切换默认停靠位置，回退后新窗口采用原布局，已开窗口和延迟分块继续工作 |
| [plan-todo](../../tests/e2e/plugin_plan_upgrade.mjs) | 旧审批卡片、决议回执、两版执行及重启续跑，检查重复批准 |
| [llm-router](../../tests/e2e/plugin_stream_upgrade.mjs) | 观察模型请求体、首帧、取消、工具回合与流结束 |
| [agent-runtime](../../tests/e2e/plugin_stream_upgrade.mjs) | 比较实际发送的用户消息，单独回退 Agent 时模型路由仍运行新版 |
| [dev-workspace](../../tests/e2e/plugin_workspace_upgrade.mjs) | 新终端列数从 100 改为 132 并恢复，旧 PTY 继续可用 |
| [tools-workspace](../../tests/e2e/plugin_workspace_upgrade.mjs) | 文件读取结果按任务版本变化，审批和原目录不串用 |
| [skills-rules](../../tests/e2e/plugin_workspace_upgrade.mjs) | 核对技能读取输出及挂载资源，旧任务仍读原内容 |
| [ptc-wasm](../../tests/e2e/plugin_workspace_upgrade.mjs) | 嵌套工具运行结果按任务切换，核对获准的嵌套调用和旧审批结果 |
| [mcp](../../tests/e2e/plugin_mcp_upgrade.mjs) | 工具输出、列表变更和进程归属，退役进程被回收 |
| [browser](../../tests/e2e/plugin_process_upgrade.mjs) | 两个浏览器桥分别返回自己的标签页，旧连接可完成 |
| [cua](../../tests/e2e/plugin_process_upgrade.mjs) | 录制适配器核对两代应用列表和独占输入顺序，未向物理桌面发送输入 |
| [lsp](../../tests/e2e/plugin_process_upgrade.mjs) | 对照两版定义查询和工作区，回退后由原程序响应 |
| [memory-graph](../../tests/e2e/plugin_memory_upgrade.mjs) | 检查标题及嵌入输入、延迟写入和部分失败 |
| [workflows](../../tests/e2e/plugin_workflow_upgrade.mjs) | 对照 Agent 步骤输入，恢复检查点，回退后对新运行复核 |
| [orchestration](../../tests/e2e/plugin_schedule_upgrade.mjs) | 对照计划触发消息及派发回执，恢复时不重复领取 |
| [observability](../../tests/e2e/plugin_profiles.mjs) | 同一份用量记录按新版计算总量，回退后原始明细保持 |
| [subagent-team](../../tests/e2e/plugin_subagents.mjs) | 按真实任务计算进行中数量，验证子任务等待、取消和归属 |
| [deliverables](../../tests/e2e/plugin_deliverables.mjs) | 区分新建卡片标题，重启后核对超过 256 KiB 的记录 |
| [bot](../../tests/e2e/plugin_bot_upgrade.mjs) | 区分模型系统指令，运行中的调用不中断，后续领取使用新策略 |
| [bot-agent-bridge](../../tests/e2e/plugin_bot_agent_upgrade.mjs) | 对照委派消息与审批回执，避免私有会话混用 |
| [bot-acp](../../tests/e2e/plugin_bot_acp_upgrade.mjs) | 区分通道请求和结果，决议去重，不重发结果未知的请求 |

[17 个带 UI 的包](../../tests/e2e/plugin_signed_ui.mjs)在同一生产页面验证授权模块、租约和资源地址。15 个并行入口持有租约，两个云插件按授权图加载。拒绝 Agent 入口后不得出现对应会话控件、样式或业务调用。双版本交互另由[计划](../../tests/e2e/plugin_plan_upgrade_ui.mjs)、[流式会话](../../tests/e2e/plugin_stream_upgrade_ui.mjs)、[工作区](../../tests/e2e/plugin_workspace_upgrade_ui.mjs)、[业务记录](../../tests/e2e/plugin_records_upgrade_ui.mjs)和 [Bot](../../tests/e2e/plugin_bot_upgrade_ui.mjs)等用例验证。无 UI 的包通过业务结果或实际进程验证。Headless 和 ACP 走[真实入口](../../tests/e2e/plugin_profiles.mjs)。

## 合入主线前的本机实测

本次在 macOS arm64 运行 `make ci`。Rust 工作区常规测试通过 2,049 项，默认忽略 52 项。另行运行签名双版本、Guest、PostgreSQL 和编译基准等专项。Web 118 个文件共 645 项通过，生产 JS 压缩后 267,862 字节。交付测试按组件运行，修复后按受影响的场景复跑。未把网络发布验证计入本机通过项。

[离线市场](../../tests/e2e/plugin_market.mjs)使用临时发布密钥构建并验证索引。四个推荐组合及独立包共激活 22 个插件，运行结构化工作流、生成交付物并读取用量。安全模式下已安装的包全部停止，正常重启后 22 个全部恢复，原交付物仍可读。[首次引导](../../tests/e2e/plugin_first_boot.mjs)还核对确认摘要失效时没有任务入队。[重复引导](../../tests/e2e/plugin_profiles.mjs)保留已停用项的状态。

[审批回执](../../tests/e2e/plugin_plan_upgrade.mjs)用 SQLite 和临时 PostgreSQL 分别验证。工作流覆盖第 50、51、100、101 条审批与重启续跑。[调度用例](../../tests/e2e/plugin_schedule_upgrade.mjs)阻止旧版领取后的特定消息写入，保持该请求挂起，同一 PID 下新版先完成另一条派发。重启放行后旧消息仍采用 V1 指令。再注入回执写入失败，在 V2 模型调用进行中回退到 V1，最终核对五个会话各有一条触发消息和一条完成回执。

记忆用例先挂起旧版 HTTP 嵌入请求，用新版删除记录，再放行旧请求。返回状态为 `superseded`，向量计数保持为 0。注入独立的向量写入错误后，正文仍可读取，提炼结果报告 1 次索引失败。

[独立标签](../../apps/web/src/plugins/packages/PanelProviders.tsx)使用对应入口创建的 Provider 和标签自身的 SDK。工作区标签等待首次读取完成，避免终端创建回执被初始化刷新丢弃。终端 WebSocket 使用该标签的代次和租约。布局停用后释放旧绑定，正常升级仍保有原绑定。[Chrome 和 Electron 实测](../../tests/e2e/plugin_rightbar.mjs)覆盖布局替换和重新启用，Electron 还验证了分栏文件预览和移动真实 PTY 后的 Shell 状态。

单独运行[持续运行基准](soak.md)，在同一 Chrome 页上切换签名测试面板 30 轮。升级和回退各 30 次，至新面板动作成功的 P95 分别为 189.56 和 191.96 ms。最终面板租约及其专属资源计数为零，浏览器仍可访问 91 个模块入口，回收后 JS 堆从 5.96 MiB 增至 9.15 MiB。该基准没有覆盖全部业务插件的长期负载。

## 公开版本与历史兼容

[历史包用例](../../tests/e2e/plugin_history.mjs)从公开签名索引获取指定历史版本并验证摘要和发布者。用隔离 Desktop Host 和 Chrome 打开模型设置、显示旧译文并完成一次回显。模型路由 0.2.4 分别搭配 Agent 0.2.5 和 0.2.6。仅 Desktop 兼容早期缺少执行路由权限的旧契约，不能据此为旧包追加权限。新包不依赖旧词典，只有[明确支持的旧版](../../apps/web/src/plugins/packages/translations.ts)可加载历史键值。

首次并行发行中，19 个插件以 0.3.0 为基线，右栏和 plugin-tools 使用 0.2.3，CUA 从公开的 Wasm 0.3.1 升到 0.3.2。cloud-edge 和 cloud-sandbox 由 0.2.0 升到 0.2.1。发布时不覆盖任何旧资产。[市场生成器](../../crates/plugins/src/market_index/sources.rs)读取 GitHub 的后续发布页，保留首屏之外的历史版本。

首次从未声明并行能力的旧包迁入时，没有可回退的并行版本。需要保留旧界面的依赖时，先等旧租约释放。此后安装第二个兼容的签名版本，才能按发布修订号回退。同版重装不会生成一份可回退的旧版本。停用、撤销权限和故障恢复仍遵循现有规则。

回退前，插件管理页会通过 `GET /api/v1/plugins/{id}/rollback/{revision}` 核对本机保留的上一个签名包。若返回 `null`，可直接向同一地址发送空体 POST，旧客户端的空对象 `{}` 也表示普通回退。若返回审批单，先核对目标版本、签名者和需要恢复的权限。拥有插件管理和权限管理权限的管理员可确认并将原审批单作为 POST 请求体。Host 在执行前重新检查签名、制品、授权和修订，审批过期时需要重新预览。此过程不依赖在线市场。

例如，Skills 0.3.0 至 0.3.3 使用 `load_skill` 和 `read_skill_resource`。升到 0.3.4 后这两项旧工具授权会被移除。回退时未确认这两项授权，当前版本继续提供服务。确认后可恢复原包。CUA 0.3.2 至 0.3.4 升级到带运行时技能的版本需核对三项新增事件权限。回退时这些新增权限会被移除。

工作流从 0.3.0 或 0.3.1 切到使用日志存储的新包时，先完成等待中的工作流和审批。切换期间暂停接收新运行。如果本机或共享存储仍有运行依赖原制品，或无法核实其状态，会保留当前版本。批准日志权限后，新版独立运行，旧包仅供回退。反向切换也要先检查在途运行。权限相同的兼容版本仍可为历史任务共同保留执行策略。

右侧栏从带布局计算的版本回退到保留的 0.2.3 声明式面板时，原插槽与页面租约继续有效。只读布局接口随权限撤销，仍打开的新版页面使用本地布局。

[在线包校验](../../tests/e2e/plugin_online_packages.mjs)逐包下载官方资产，核对索引签名、发布者、摘要、版本、运行时类型和并行声明。[首装测试](../../tests/e2e/plugin_online.mjs)和[客户端测试](../../tests/e2e/plugin_online_ui.mjs)都按工作树中的发布版本核对公网索引，在空白 Desktop 和 Cloud 环境运行。客户端测试分别使用 Electron 和 Chrome，聊天回合使用本地回显。发布前的临时市场测试不能替代该验收。

### 公网双版本验收

[模型与会话测试](../../tests/e2e/plugin_online_upgrade.mjs)分别验证模型路由 0.3.0 与 0.3.1、Agent 0.3.1 与 0.3.2。新版路由处理分段文本数组。Agent 0.3.2 修复会话恢复与实时投影的竞态。HTTP 快照与事件页独立读取，事件页包含完整历史也不能证明快照足够新。较低事件计数的快照不能覆盖当前回合，计数相同时仍可刷新面板。[Chrome 回归测试](../../tests/e2e/plugin_stream_upgrade_ui.mjs)让历史请求跨过第一段流式回复，验证停止指令针对屏幕上的回合，并检查中止回执、原页面草稿和另一条流。

[其余 20 个插件的逐包测试](../../tests/e2e/plugin_online_catalog.mjs)从签名市场下载两版，验证发布者、归档摘要和并行声明。17 个插件从 0.3.0 到 0.3.1，右栏和 plugin-tools 从 0.2.3 到 0.2.4，CUA 从 0.3.2 到 0.3.3。这批补丁完善了中英文市场说明，保留授权范围和业务接口。两版可以共用相同界面代码，按各自签名包内的摘要、版本图和租约代次验证。

每个插件先在旧版执行一次业务并挂起流式请求。切换后，启动新流并验证新版业务，再按当前修订号回退。验证回退后的业务和新请求之后，放行两条在途流，逐条比对消息、事件序列与完成回执。宿主进程、其余包的版本、修订、摘要和授权保持不变。工作区保留同一终端和环境变量，Browser、LSP 和 MCP 在受控本机对端挂起真实工具调用。模型由本地服务模拟，桌面操作使用记录型助手。

Bot Agent 和桌面 ACP 委派还要求子任务收到桥推送并持久化心跳。宿主把订阅日志绑定到当前执行身份，验证租户、用户、角色和授权，再提交桥事件，避免轮询完成掩盖推送失败。此修复需要更新宿主。

Cloud 对本机能力单独验证。dev-workspace 两版都必须在预检阶段被拒绝。Browser 与 LSP 的在线替换分别因禁止本机 stdio 和缺少桌面工作区而拒绝，旧包和在途会话必须保持不变。另在停用这两个插件后切换和回退签名包，再启用时检查仍不能启动本机进程。Cloud 的 ACP 只检查端点过滤，CUA 检查系统权限边界，plugin-tools 检查已授权会话的工具目录。此类检查不代表已在云端执行本机操作。

### Desktop 公网双版本同时挂载

在具备图形会话的机器上运行 `make test-plugin-desktop-public`。可设置 `AGISTACK_DUAL_SCREENSHOTS` 指向空目录，保存各插件切换和回退时的同屏截图。请为公网下载预留时间。

[公网验收](../../tests/e2e/lib/public_dual_packages.mjs)先验证官方索引、发布者、版本和压缩包 SHA-256，逐对解包，分别比较实际入口脚本和 Wasm 字节。临时 Desktop 配置从市场安装运行依赖。随后在同一个 Electron 主窗口中逐项首装 12 个旧版插件，按指定版本独立升级和回退。每次都核对市场来源、签名者、安装摘要、执行脚本和其他插件的状态。缺少指定版本、验签失败或任一侧内容相同时会终止。全程不导入临时发布者，不从本地安装插件。

- [Bot 和计划](../../tests/e2e/lib/public_dual_bot_plan.mjs)对照决策请求、群聊和私聊、计划标题与清单进度、审批回执和单次续跑。
- [数据与工作流](../../tests/e2e/lib/public_dual_records.mjs)对照记忆标题、平均回合、工作日调度、嵌套输入、就绪任务和技能文本。
- [工具和交付物](../../tests/e2e/lib/public_dual_panels.mjs)检查应用排序、MCP 工具说明、在途响应和最新交付物。[工作区布局](../../tests/e2e/lib/desktop_dual_rightbar.mjs)检查同一面板宽度下的列数和可见工具计数。

两种验收共用下述并排显示区域和连续性断言。公网验收直接执行正式包，模型、设备及 MCP 对端仍由本地测试控制。

### Cloud 公网双版本同时挂载

在安装了 Google Chrome 的机器上使用独立测试用 PostgreSQL 和本机 MinIO。[测试配置](../../tests/e2e/lib/plan_pg.mjs)从环境读取 `TEST_DATABASE_URL`、`AGISTACK_MINIO_FIXTURE_ENDPOINT`、`AGISTACK_MINIO_FIXTURE_ACCESS` 和 `AGISTACK_MINIO_FIXTURE_SECRET`。数据库需允许建表，MinIO 需允许创建临时桶。每轮使用独立项目和桶，服务保留写入的数据，勿指向生产环境。

运行 `make test-plugin-cloud-public`。可设置 `AGISTACK_DUAL_SCREENSHOTS` 保存每个插件升级后的两列和回退后的三列截图。缺少存储配置时验收失败，显式选择 PostgreSQL，禁止降级到 SQLite。

[Cloud 用例](../../tests/e2e/plugin_cloud_dual_mount.mjs)在空白配置启动一个宿主，使用与 Desktop 相同的 12 对公网正式签名包。管理 API 在线首装、升级和回退。[真实 Chrome](../../tests/e2e/lib/cloud_dual_chrome.mjs)登录并在同一页面获取、续订和释放各版本租约。测试并排区域保留原有组件，通过生产加载器执行签名客户端。两个在途回合、草稿、WebSocket、其他插件的权限和版本均受[共享断言](../../tests/e2e/lib/dual_mount.mjs)保护。模型使用受控本地服务。

[存储检查](../../tests/e2e/lib/cloud_dual_storage.mjs)为每个插件新建会话，在升级前读取超过 32 KiB 的工作区文件，要求事件中仅含溢写预览。升级后从原 MinIO 对象搜索预览之外的随机标记，回退后按命中偏移读回该标记，两次都核对 PostgreSQL 会话中的原始引用。

[Cloud 权限检查](../../tests/e2e/lib/cloud_dual_panels.mjs)覆盖原版、新版和回退后的 CUA 与 MCP。CUA 禁用系统输入和应用授权，两代都不会显示桌面授权统计。MCP 只提供 HTTP 与 WebSocket，拒绝本机 stdio 注册。两者均核对实际加载的脚本、界面状态和服务端拒绝结果，不向物理桌面发送操作，也不启动本地 MCP 服务。

### Desktop 本地双版本组件同时挂载

用 `make test-plugin-desktop-dual` 单独运行[逐项验收](../../tests/e2e/plugin_desktop_dual_mount.mjs)。需要工作区依赖、Wasm 编译目标、Electron、Python 3 和可用的图形会话。可选环境变量 `AGISTACK_DUAL_SCREENSHOTS` 指向空的截图目录。每个插件分别保存升级后的 A、B 同屏画面和回退后的 A、B、新 A 同屏画面。

脚本把插件源代码复制到临时目录，修改业务逻辑和可见组件，编译并用临时发布者签名。每对包都要通过验签，`ui/client.mjs` 与 `backend/plugin.wasm` 的摘要必须分别不同。这个发布者仅在隔离的 Desktop 配置中受信。原始插件、用户配置和公网索引保持不变。

[测试构建](../../tests/e2e/lib/desktop_dual_packages.mjs)用 Vite 将[并排显示区域](../../tests/e2e/lib/desktop_dual_surface.jsx)加入宿主画布旁。该区域只在本次构建中存在。Electron 使用一个主窗口和原有 IPC 保护。各列通过生产模块加载器读取签名包，按各自实际会话快照构造 SDK 作用域，使用单独租约和样式。宿主交互和插件操作走真实 API。上游模型、设备输入和本地工具对端由测试控制。

每次只更新一个插件。回退后，旧版和新版组件原节点均须保持可见和可续租，新实例须再次执行旧版逻辑。验收同时核对进程、页面、流式连接、草稿、两个在途回合及其余插件的修订、制品和授权。

- [Bot 与计划](../../tests/e2e/lib/desktop_dual_bot_plan.mjs)验证在途群聊、私聊准入、三张实际审批卡片、重复回执和单次续跑。
- [数据与工作流](../../tests/e2e/lib/desktop_dual_records.mjs)检查记忆、遥测、调度、工作流审批、团队任务和技能处理逻辑。
- [工具与面板](../../tests/e2e/lib/desktop_dual_panels.mjs)验证 CUA 和 MCP 在途调用、交付物回读及右栏布局。从 0.3.0 开始，rightbar 使用正式 Wasm 包的只读布局路由计算列数。

## 复验

```sh
df -h .
make disk-usage
make check-plugins
make ci
make test-plugin-delivery
make test-plugin-history
node --test --test-concurrency=1 tests/e2e/plugin_online_packages.mjs tests/e2e/plugin_online.mjs tests/e2e/plugin_online_ui.mjs tests/e2e/plugin_online_upgrade.mjs tests/e2e/plugin_online_catalog.mjs
```

`test-plugin-delivery` 先验证精简构建，再依次执行 CLI、签名包、实际 MCP 程序、Chrome 与 Electron 客户端、Desktop 双版本组件同时挂载及 30 轮[持续运行测试](soak.md)。完整市场首装还覆盖安全模式、停用项、缺失依赖、同版重装和回退。PostgreSQL 与 MinIO 需独立的临时资源，按[测试夹具](../../tests/e2e/lib/plan_pg.mjs)提供连接变量。未经配置时相关测试会跳过。真实外部模型、多机网络分区、跨操作系统的设备输入与线上发布后的运行质量均不在本机实测范围。
