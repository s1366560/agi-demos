# 第一方插件实施与验证

以下记录初次迁移时的实现。后续的[独立升级验收](plugin-upgrade/phase-5.md)说明现有 22 个包的换版、回退与原生适配器边界。

[原始审计](plugin-architecture-audit.md)记录了改造前 20 个包可激活、创建会话失败的现场。加入侧栏插件后，[离线市场测试](../tests/e2e/plugin_market.mjs)用临时发布者从源码构建并签名 22 个包，在同一个 Desktop Profile 中按依赖安装。正常启动时 22 个活动，安全模式下全部停用，重新启动后全部恢复。业务效果由各批的独立测试判定。

## 运行边界

- 18 个 Wasm 模块、3 个 MCP 包和 1 个纯 UI 侧栏包均须安装后才能使用。新建 Profile 按 YAML 的 `default_plugins` 首装，优先使用本地签名包，缺失时查询官方签名索引。安全模式跳过外部包和启动补装。Cloud 不提供本地 Desktop 终端。
- 14 个 Wasm 包使用 [SDK 服务调用](../crates/plugin-sdk/src/lib.rs)和[受限 Rust 服务](../crates/runtime/src/scoped_api/service.rs)。Host 链接这些插件后端的 Rust 实现，注册时不分配权限、不挂路由、不启动调度。安装要求受信发布者、服务导出和匹配的权限、依赖、路由、设置及工具声明。开发风险豁免不能代替该信任。
- 挂载和外部请求都要通过 Guest。Guest 根据操作名选择服务，主体、凭据和原始业务参数留在受限适配器内。等待模型、终端或嵌套回调前释放 Wasm 实例锁。宿主在等待选择前后复核操作权限。服务实现沿用同一插件的作用域和清理栈。替换包仍须匹配当前服务契约，修改 Rust 服务代码或新增此类服务须同步构建 Host。
- 观测、插件管理工具、子代理团队和交付物直接运行 Wasm 业务代码。Browser、CUA、LSP 通过 MCP 连接各自的辅助程序。连接有独立状态，包已激活时仍可能需要配置外部依赖。

## 六批实施

| 批次 | 实现 | 使用实际签名包验证的行为 |
| --- | --- | --- |
| 1 · 安装与恢复 | [启动补装](../crates/plugins/src/lifecycle/provision.rs)按依赖排序，复用现有队列和包摘要。CLI、安装和重启共用传输检查 | [Profile 测试](../tests/e2e/plugin_profiles.mjs)验证未信任、损坏和缺依赖的包未产生安装，重复补装保留停用状态，停用、撤权及恢复生效 |
| 2 · Agent、模型与策略 | [Harness](../crates/harness/src/event_bridge.rs)锁定工具处理者，Agent、Bot 共用[策略决策](../crates/core/src/agent/tool_pipeline/policy.rs)。拒绝优先，缺失或非法决策拒绝执行。会话获得的管理委托只允许限定查询和会话操作 | Desktop、Cloud、Headless、ACP 完成本地回合。HTTP 回读事件，阻塞模型时并发读会话、取消后再发消息。另一租户读不到原会话。全局停用操作被拒绝 |
| 3 · 工作区、MCP、PTC | [工作区资源](../apps/host/src/plugins/workspace_services.rs)绑定当前主体及目录，侧车连接按实例回收。技能与规则支持分页、修订和读取错误计数 | [工作区测试](../tests/e2e/plugin_workspace.mjs)使用实际 PTY 读文件、clangd 跳转、目录切换、过期游标、撤权、MCP 工具和嵌套 PTC。验证 131 个技能、507 条规则、超大文件和无效编码。启停 Agent 后分别检查记忆蒸馏和图查询 |
| 4 · 任务、协作与恢复 | [任务服务](../apps/host/src/plugins/task_services.rs)复用个人日志、计划版本、工作流检查点和调度存储。调度按期次领取。交付物按调用 ID 分条写入，旧数组仍可读 | [任务测试](../tests/e2e/plugin_tasks.mjs)验证计划阻止写文件、过期审批、嵌套批准与拒绝、跨重启恢复、同租户隔离、ACP 子进程、旧记录认领。另测[子代理等待与取消](../tests/e2e/plugin_subagents.mjs)、[交付物分页](../tests/e2e/plugin_deliverables.mjs)和[临时 Git 仓库版本复核](../tests/e2e/tiers/tier2_core_store.test.mjs) |
| 5 · Web 与 Desktop | [装配恢复](../apps/web/src/host/useAssemblyRecovery.ts)处理重连、失效、普通用户刷新。按贡献入口选择导出，旧 SDK 实例失效，卸载样式。Plan、Skills 和 Workflows 仍有壳体组合层依赖 | [Chrome 与 Electron](../apps/web/scripts/plugin-browser.mjs)验证真实 Agent、模型设置、工作区和 Bot。两端对同一个[签名 UI 测试包](../tests/e2e/plugin_ui_upgrade.mjs)执行首次打开、升级、加载失败重试、停用、恢复与回滚 |
| 6 · 市场与性能 | [DSH 只读预览](../crates/plugins/src/dsh_preview.rs)与可安装源分开。[缓存](../crates/plugins/src/market/cache.rs)按 ID、格式、地址、公钥分区，合并并发请求，换源后丢弃迟到结果 | [离线市场](../tests/e2e/plugin_market.mjs)对全部第一方包签名、生成并验证索引，然后从同一批本地制品安装、执行、重启。检查只读条目和版本冲突。基准增加双租户交替调用，另测阻塞模型下的读请求 |

## 首次安装和市场组合包

Cloud 与 Desktop 默认安装 [agistack.rightbar](../plugins/agistack.rightbar/)。停用后，聊天仍可使用。其他插件可独立提供标签或替换整个布局。[客户端测试](../tests/e2e/plugin_rightbar.mjs)通过签名包安装第三方标签，验证拖动、分栏、浮窗、启停和布局替换。Electron 测试另用真实终端在底栏与浮窗间切换，并读取同一个 Shell 变量。

合入 `1719132cc` 后，[首装流程](../crates/plugins/src/lifecycle/first_boot.rs)和[组合包计划](../crates/plugins/src/market_packs/plan.rs)复用实际的安装队列。Agent 和模型服务继续通过受限 Guest 调用，仍要求旧宿主接口的包会收到升级提示。已安装目录即使无法加载也不会自动覆盖。管理员可检查插件日志和状态，使用同一发布者的兼容签名包显式修复。无法确认归属的旧自定义端点凭据需要重新录入。

[四种 Profile 实包测试](../tests/e2e/plugin_first_boot.mjs)覆盖错包、失败恢复、并发重试、卸载保护、市场确认摘要和访问控制。[浏览器测试](../tests/e2e/plugin_first_boot_ui.mjs)覆盖首装失败后进入市场、恢复对话入口及组合包安装。[全量测试](../tests/e2e/plugin_market.mjs)用签名索引核对仓库包，提交四个组合包和独立插件，再验证业务调用、安全模式和重启恢复。测试使用独立目录和临时发布者，不会发布到公共市场。

## 使用与回退

1. 本地编译遵循根目录的 `rust-toolchain.toml`（含 `wasm32-unknown-unknown` 目标）和 `.node-version`（Node.js 26 LTS）以及 `pnpm`，运行 `make init`。`make headless` 会在临时目录中创建密钥、签名安装模型和 Agent、完成一次本地 echo 回合，然后清理。它不会改变现有用户的信任配置。
2. 持久 Profile 按 [CLI 指南](plugin-cli.md)配置可信发布者。可用重复的 `--plugin-package` 补装缺失的包，或在管理页安装。已有包包括停用项均须走显式更新。旧 Host 缺少服务端口，请同时升级 Host 和配套包。包版本 0.2.1 沿用 Host API 0.2 系列。
3. 整批预检失败不会入队。实际安装逐包提交，后一个包挂载失败时回滚该包，前面已成功安装的依赖仍会保留。可通过安全模式启动，先检查出错包和依赖，再通过管理接口处理。回退前保留原签名制品、配置和数据备份，降级需遵守版本策略。避免新旧调度器共用同一数据源并行运行。
4. [旧数据处理](bot-storage.md)要求核对所有者。认领的 Bot 默认禁用。旧混合历史仅供授权导出，计划、待办、目标、工作流的旧 KV 只读保留。调度恢复需重新绑定会话并确认。领取后发送前崩溃，或发送成功但未收到回执时，检查 `/schedules?unconfirmed=1` 和会话期次记录。未确认的操作不自动重发，可能漏执行该次任务。

## 复测

```sh
make check-plugins
make test-plugin-cli
make test-plugin-packages
make test-plugin-clients
make headless
make ci
```

实包和图形客户端测试有独立 Make 目标，需分别运行。仓库 CI 的签名包任务使用临时密钥，默认不发布。客户端目标需要本机有 Chrome 与 Electron。`make ci` 继续覆盖格式、严格 Clippy、TypeScript、架构、Wasm、生成类型、Rust、Web、QuickJS、编译基准与生产 JS 体积。

本地 Cloud 使用单节点 SQLite。模型使用本地 echo 和模拟 HTTP 服务，ACP 启动实际进程。浏览器 MCP 对接本地测试桥，CUA 测试验证缺失辅助程序的错误和清理。未操作真实桌面，也未验证付费模型、浏览器扩展、生产 PostgreSQL/S3、多节点故障转移或远程发布。未确认调度记录通过测试数据模拟。完整签名包测试不等于逐一覆盖全部业务路由。
