# AGI Stack 零特权双平面插件架构、代码结构与独立发布设计

**v2.1 设计草案** · 现状基于 `agi-demos` v0.2.0，参考 `deepseek-harness` 的 Cordis 插件机制。

**核心决策**　按完整插件 ID 将清单、后端、业务契约、UI 和测试归到 `plugins/<id>/`。宿主负责装配与授权。第 2 章记录重构前的基线，第 3–6 章定义目标接口，[第 7 章](#7-代码结构重构与模块边界)说明代码归属与依赖方向，[第 8 章](#8-分阶段迁移与验收)说明实施顺序、验证和回滚。已实现的范围见[当前实现](#当前实现)，其余内容为目标设计。

## 当前实现

> **2026-12-17 更新**　以下阶段记录保留了原生工厂迁移时期的实现。生产 Host 现已改为加载独立安装的插件包。其中 14 个 Wasm 模块调用与 Host 一起编译的受限 Rust 服务，4 个直接执行业务代码，另有 3 个 MCP 包和 1 个[纯 UI 侧栏插件](../plugins/agistack.rightbar/README.md)。参考[实施前审计](plugin-architecture-audit.md)和[六批实施说明](plugin-architecture-implementation.md)。

- **Phase 0**　Cargo 与 pnpm 已接入插件目录。`make check-plugins` 验证 Rust 和前端依赖边界。`make check-export-ts` 在隔离目录连续生成两轮契约，再比对仓库文件。四个运行配置的回归见[宿主快照](../apps/host/src/plugins/profile_snapshot_tests.rs)和[插件 HTTP 测试](../tests/snapshots/tests/plugins_api_wasm.rs)。
- **Phase 1**　[ABI](../crates/plugin-abi/src/lib.rs)、[工厂与作用域](../crates/runtime/src/host_api.rs)、[事件总线](../crates/runtime/src/event_bus.rs)、[配置事务](../crates/plugins/src/config/transaction.rs)、[多行提交](../crates/plugins/src/lifecycle/batch.rs)和[原生与磁盘实例](../crates/plugins/src/lifecycle/instances.rs)已接入。`HostKernel::open_scope` 逐级创建子作用域，插件从挂载点取得上下文。自动随 Agent 会话开关子作用域留在 Phase 5。Schema 2.1 当前支持 `multi_instance`、`runtime.limits.max_memory_bytes`、发布模式与拦截器 `short_circuit`。
- **Phase 2**　[观测](../plugins/agistack.observability/README.md)、[计划与待办](../plugins/agistack.plan-todo/README.md)、[交付物](../plugins/agistack.deliverables/README.md)的后端、清单和公开契约已按 ID 聚合。宿主保留工厂装配和受限端口。三个插件都支持原生挂载，观测插件同时验证独立编译的 Rust Guest。
- **执行与测试**　[执行适配器](../crates/plugins/src/execution/mod.rs)与 [UI 组装](../crates/plugins/src/ui/mod.rs)已分开。Rust 与 QuickJS 共享[工具和事件绑定](../crates/runtime/src/scoped_api/guest.rs)。[插件公共类型](../packages/plugin-contracts/src/index.ts)由 Rust 测试依赖 `ts-rs` 导出，[离线测试工具](../packages/plugin-testkit/src/index.ts)可直接运行 [TypeScript SDK](../packages/plugin-sdk/src/index.ts) 插件。
- **Phase 3**　[UI SDK](../packages/plugin-ui-sdk/src/index.ts)、[通用组件](../packages/ui-primitives/src/)、[构建预设](../packages/plugin-bundler/src/index.mjs)与三个试点的 UI 已迁出宿主。通过[启动图](../crates/api/src/client_assets.rs)、[资源票据](../crates/api/src/client_tickets.rs)、[受限事件流](../crates/api/src/plugin_events.rs)和[会话投影](../crates/harness/src/runtime/plugin_projections.rs)接入 Web 与 Desktop。详见[前端与实时协议](#前端与实时协议)。
- **Phase 4**　[开发者 CLI](plugin-cli.md) 提供六种插件模板。[制品与信任校验](../crates/plugins/src/agipkg/)覆盖打包、签名、安装、重启和重新挂载。[静态市场](plugin-market.md)支持本地包、Git Releases、OCI、npm 和 DSH v1 源。`make test-plugin-cli` 在仓库外构建模板，并用独立的真实宿主验证调试、签名、路由与升级失败恢复。安装仍按 Profile 生效，Cloud 仅接纳受信外部包，租户级开发豁免待安装范围可隔离后再开放。
- **Phase 5 内置插件迁移**　21 个原生插件都在 [plugins/](../plugins/) 下维护清单和后端，14 个提供 Rust 契约包，其中 11 个导出业务 TypeScript 包。13 个插件提供独立 UI 包。Web 和 Desktop 共用这些入口。平台和插件类型各有唯一的导出位置，旧平台转发文件已移除。具体归属见[第 7.4 节](#74-内置插件的代码归属)。
- **范围**　上述迁移覆盖现有插件。第 3.6 节的 `client_slots`、会话动态挂载和推荐卡片仍为目标设计。内置原生工厂随宿主编译，只有支持 Guest 目标的插件才可作为独立 Guest 加载。

### 设置与插件详情

Web 与 Electron 使用同一个[设置弹窗](../apps/web/src/host/SettingsModal.tsx)。通用页只挂载本地偏好和当前作用域的 `settings.section` 扩展。模型、智能体、工作区随插件注册。聊天里的模型和工具权限显示当前 Host 的值，点击进入对应设置。执行与计划模式、智能体预设继续按会话操作。预设目录只列出启用且可发现的项目，旧预设缺少 `discoverable` 时默认为可发现。

`GET /api/v1/ui/assembly` 按身份返回 `host_access` 和 `settings_sections`。缺少插件检查权限时，专用面板只能通过自己的授权路由获取数据。每个插件通过清单决定入口。

- `settings.placement = "settings"` 将常用项放入对应分类。其他插件可用 `"plugin"` 将表单放入详情。旧清单的 `models`、`agent-loop` 和 `workspace` 仍映射到常用分类，其余分类归入插件详情。
- `settings.ui_schema` 可通过 `search_keywords` 补充搜索词。字段上可声明 `tab` 定位专用视图的子页，或用 `confirm_value` 要求通用表单在提交该值前确认。所有权限检查仍由服务端执行。
- 顶层密钥字段可在 JSON Schema 中声明 `x-secret-scope` 指向同级非密钥字段。模型 API Key 关联 `provider` 和 `base_url`。通用配置按 Profile 隔离此类密钥，读取及保留旧值时会核对金库中的关联字段。关联字段不能通过 `patch_fields` 局部更新。修改关联字段或升级后遇到未绑定的旧密钥，需要重新填写或清空密钥。
- [共享编辑器](../apps/web/src/host/UnifiedSettingsAssembler.tsx)按实例挂载专用视图、隔离 iframe 或 Schema 表单。停用插件只使用清单中的 Schema 预配置，不运行其插件代码。再次启用时由实例消费保存的配置。

打开配置时，编辑器通过 `GET /api/v1/plugins/{id}/config?versioned=true` 读取脱敏值、配置版本和 Profile 版本。保存使用打开草稿时的两个版本。发生冲突或响应丢失后先读取最新值，用户可以丢弃草稿或合并本地修改并复核。插件授权也保留编辑开始时的 Profile 版本，后台轮询不会更新草稿的基准。

模型配置将自定义端点地址和密钥一起存入插件的加密凭据金库。每个提供商可分别保存默认端点和一个自定义端点的密钥。同一自定义端点可以复用已保存的密钥，切换到不同地址不会自动带上它。升级后，如果旧密钥没有可验证的地址绑定，请在模型设置中为自定义端点重新填写一次。删除提供商密钥会移除该提供商的两类金库记录。

模型路由的 `/status` 仅向有配置权限的用户返回 `vault_providers`。切换模型后仍可在提供商列表管理和删除自定义端点的凭据。此列表只包含提供商标识，不能用来判断默认端点或 Bot 模型是否可用。

### 当前补丁与管理接口

`profile.patch.yaml` 的 v1 读取路径保留原文件，写操作在同一 Profile 的文件锁内检查修订号和原始字节，首次成功写入时转为 v2。启停的优先级由低到高为 Profile 默认值、按顺序应用的 Bundle、显式行。当前 Bundle 只接受启停值，避免把授权和凭据作为组合包默认值引入。下例中 `demo.reader` 的最终状态为停用。

```yaml
version: 2
revision: 7
bundles:
  - id: coding
    rows:
      demo.reader: {enabled: true}
rows:
  demo.reader: {enabled: false}
```

管理端从 `GET /api/v1/plugins` 或配置读取响应的 `X-Agistack-Patch-Revision` 获取整份版本。请求须通过平台管理员和相应权限检查。以下路径相对 `/api/v1/plugins`。

| 操作 | 请求约定 |
| --- | --- |
| 写配置、启停或授权 | 旧端点增加可选 `expected_patch_revision`。配置仍可用 `expected_revision` 保护单行。 |
| `PATCH /{id}/config` | 提交 `changes`、`expected_revision` 和 `expected_patch_revision`。只允许当前启用的实例更新清单 `settings.patch_fields` 显式声明的非密钥标量。模型目录的 `catalog_url` 和 `auto_sync_catalog` 独立于当前模型绑定和凭据，自动同步开关用于下次启动。 |
| `POST /batch/toggle` | 提交 `expected_patch_revision` 与 `changes: [{row_id, enabled}]`。显式列出相关依赖行，批次只递增一次版本。提交后再发启停通知，回滚时丢弃通知。 |
| `POST /batch/patch` | 提交 `expected_patch_revision` 和非空的 `changes`。每行只出现一次，`op` 默认为 `patch`，也可为 `insert` 或 `remove`。显式指定 `granted_permissions` 另需权限管理授权。 |
| `POST /rows` | 提交 `plugin_id`、`row_id` 与 `expected_patch_revision`。接受声明 `multi_instance = true` 的 Schema 2.1 原生工厂和已安装的磁盘包。新行初始停用，管理器生成隔离存储所用的 `instance_key`。 |
| `DELETE /rows/{row_id}` | 通过查询参数传 `expected_patch_revision`。只能删除附加实例，存在活跃依赖时拒绝。 |

例如，以下请求在同一版本内停用默认行并启用新实例。`expected_revision` 仅与 `config` 一起使用。删除只接受 `row_id` 和 `op`。成功响应的 `revision` 和响应头给出同一个新版本。

```json
{
  "expected_patch_revision": 7,
  "changes": [
    {"row_id": "demo.reader", "enabled": false},
    {"row_id": "demo.preview", "op": "insert", "plugin_id": "demo.reader",
     "enabled": true, "config": {"label": "preview"}, "expected_revision": 0}
  ]
}
```

列表中的 `id` 是行 ID，附加行另返回原始 `plugin_id`。附加行不继承原包的已存配置或凭据。引用磁盘包时补丁记录 `source: installed`，安全模式跳过该包及其附加行。升级或卸载前须先删除其附加行。

整份版本过期返回 `409 plugin_manager/revision_conflict`，单行配置过期返回 `409 CONFIG_CONFLICT`。客户端重新读取后再决定是否重试。旧版客户端撤销必需权限时保留原有的停用保护。

### 当前事务的保证与限制

- **写入与通知**　同一 Profile 的写入串行执行。混合批次在启动前校验行身份、版本、授权和依赖，整批只递增一次补丁版本。[生命周期事务](../crates/plugins/src/lifecycle/staged.rs)在提交后释放写锁，再通知订阅者。激活或写盘失败时丢弃这一轮的启停通知，保留旧实例及原授权。重新加载相同实现时保留未持久化的设置、版本和作用域覆盖，快照只保留在内存中。成功更新插件包时，仅未更换实现的依赖方恢复旧快照。
- **密钥与恢复**　批次处理未决恢复后，按各行隔离的资源身份增删配置密钥。[批次补偿](../crates/plugins/src/config/row_removal.rs)把旧值放在金库里，磁盘上的 `profile.patch.cleanup` 只允许为空文件。中断后按已提交版本判断应恢复原实例的密钥还是完成清理。遇到 `503 CONFIG_RECOVERY_PENDING` 时，先恢复金库与配置目录的可用性，重新读取版本和行状态，避免重复提交已经生效的删除。
- **并发可见性**　[生命周期视图](../crates/runtime/src/host_api/lifecycle.rs)在激活时暂存 Fiber、HTTP 和 WS 路由、事件、授权、设置及清单。提交前外部请求沿用旧注册，写盘成功后通过共享标记统一发布，再释放旧实例。切换期间受影响行的旧设置只读，未参与的行仍可更新。原生插件从 [`ScopedHostApi::settings_cell()`](../crates/runtime/src/scoped_api.rs) 取得只读句柄，写入须改用 `settings_update()`，由宿主校验作用域、归属与生命周期。插件自己的金库 API 不能访问 `__host_cfg` 保留键。补丁回滚无法撤销插件已发送到外部系统的操作。

### 后端运行与兼容范围

- **Rust**　[SDK 宏](../crates/plugin-sdk-macros/src/lib.rs)编译时校验 `agistack-plugin.toml`。带持久化端口的工厂用 `plugin_manifest!()`，无宿主构造依赖的插件用 `#[agistack_plugin]`。安装器校验包内路径、文件大小、导入、ABI 与完整清单，失败时保留旧版本。Guest 的单一同步导入由 Wasmtime 桥接到宿主异步事件请求。需要其他异步唤醒机制的 Guest 操作返回 `pending`。
- **按需进程**　[观测](../plugins/agistack.observability/agistack-plugin.toml)与[工作区面板](../plugins/agistack.rightbar/agistack-plugin.toml)通过 Schema 2.2 声明 `process` 和 `on_request`。安装或显式激活时用临时进程验证已签名的 Wasm 模块。宿主注册路由与 UI，工作进程由每个租户首个通过鉴权的 GET 请求启动。插件已启用但工作进程尚未启动时，管理接口返回 `execution.state = "dormant"`。开发者可用 [rust-process 模板](plugin-cli.md#创建按需启动的-rust-插件)验证该流程。
- **QuickJS**　[编译缓存](../crates/ptc-wasm/src/ptc/warm/cache.rs)位于 Profile 的 `cache/quickjs` 下，记录 QuickJS 版本、引擎哈希、原始和包装源码摘要。本地缓存只复用本进程已登记摘要的字节码，缓存不可写时可使用内存。受信签名制品可附带 `runtime.bytecode_entry`，执行前复核引擎与源码，失配时回退源码编译。未验证的随包字节码不会执行。保留 `from_runtime_spec_source` 逐次求值入口，供兼容执行器和基准使用。
- **实例隔离**　挂载前在独立实例内以脱敏配置、无工具权限执行 `activate`。依赖调用者授权的操作应放到业务回调。每个挂载最多保留 4 个实例，按调用主体与工具授权隔离，实际实例首次调用时激活。配置变化在下次调用前通过 `onConfigChange` 通知。正常轮转和卸载调用 `dispose`，异常实例直接丢弃。每次调用重置燃料与时限。默认线性内存上限为 16 MiB。
- **计划与交付物**　计划审批经 [Agent 授权契约](../plugins/agistack.agent-runtime/contracts/src/lib.rs) 校验会话，通过 `agent.command.send_message` 恢复现有会话。ACP 接入事件总线后会核对计划服务是否激活，停用时拒绝切换到计划模式。无事件总线的独立运行保留本地回退。Desktop 交付物使用定向 `workspace.snapshot` 和受限读写请求，通知只负责使读取失效。`POST /revert` 要带上 `GET /changes` 返回的 `path`、`folder_root`、`revision` 和 `file_version`。旧客户端仅传目录版本会收到 409，应重新展示差异并让用户确认。两个现有 Web 入口均已更新。

### 前端与实时协议

- **界面归属**　[观测](../plugins/agistack.observability/ui/src/)、[计划与待办](../plugins/agistack.plan-todo/ui/src/)和[交付物](../plugins/agistack.deliverables/ui/src/)等 13 个 UI 包各自维护入口、组件、样式与测试。宿主装配公开入口，向组件注入 `PluginUiSdk`、作用域和命令。测试可以使用 [createTestUiSdk](../packages/plugin-testkit/src/ui.ts)。停用时释放订阅、中止流、撤下子插槽及不再使用的样式表。
- **模块与资源**　内置界面使用构建时注册表。对外部模块，`GET /api/v1/ui/boot-graph` 返回可用的 `plugins`，每行包含 `plugin_id`、`rev`、`entries`、`external_imports` 和当前主体的脱敏 `config`。缺少授权或依赖、依赖成环的行不会进入图。导入共享包使用宿主 Import Map，跨插件导入只按声明的 ID 解析到依赖的首个公开入口。
- **浏览器认证**　JWT 请求启动图时取得会话绑定的 `HttpOnly`、`SameSite=Strict` Cookie，寿命至多 120 秒，且不超过原 JWT 的有效期。票据只允许读取 `/api/v1/plugins/{id}/modules/{rev}/...` 与组合入口。服务端逐次检查成员角色、插件授权与版本。模块版本包含 UI 声明及同目录公开资源的摘要，分块使用同一版本目录。生产插件应将前端资源集中在独立的 `assets.ui_dir`，避免将私有文件放在入口目录内。
- **组合加载**　`GET /api/v1/plugins/combo.mjs?entries=<id>@<rev>,...` 按请求顺序生成原生 ESM 导入语句，`combo.mjs.map` 对应这些语句的 Indexed Source Map。单请求 URL 最长 3 KiB，客户端自动拆分。使用 `private, max-age=31536000, immutable` 缓存组合入口。旧 `assets` 地址仍可供带鉴权头的客户端使用。
- **插槽**　Schema 2.1 在 `ui.slots[]` 上支持 `entry`、`export_name`、`scope` 和 `match_key`。外部组件需要 `ui:client_module` 与相应 `ui:slot:<name>` 授权。作用域由宿主提供。按 `id@rev` 隔离渲染失败，修复后随新版本重新挂载。[构建预设](../packages/plugin-bundler/src/index.mjs)将 CSS 限制在该插件 DOM 范围内，共享运行时由宿主提供。
- **实时通道**　普通用户订阅 `/api/v1/p/{plugin_id}/events/stream?topic=...` 需要 `<plugin_id>:read`。只发送同一租户中由该插件声明 `client_visible = true` 且具备发布权限的事件。会话事件另检查访问权。管理流仍要求 `host:events:inspect`。流式路由声明 `response_mode`，前端通过 `sdk.routes.stream(path, body, {signal})` 迭代和取消。
- **投影**　全局挂载的插件凭 `projection:register:<id>` 注册投影。通过 `event:request:agent.command.plugin_event` 写入自有事件时，Agent Runtime 校验来源、调用主体写权限和既有会话归属，拒绝私有会话和正在写入的会话。投影只处理自有自定义事件及允许的生命周期标记。快照按 `<plugin_id>:<projection_id>` 存放在 `plugin_projections`，仍通过原 `projection` 帧发送。重连及 Fork 按对应日志重放。自动挂载会话级插件留在 Phase 5。

### 插件与工作区验证

从仓库根目录执行。`make ci` 覆盖格式检查、Clippy、类型检查、双目标构建、契约双轮生成、工作区测试、SDK、编译基准和 Web 产物预算。单独复验可使用以下命令。

```sh
make check-plugins check-export-ts
make wasm test-quickjs
make test-plugin-cli test-plugin-clients
pnpm --filter @agistack/dev-workspace-ui test
pnpm --filter @agistack/plugin-testkit test
make bench
cargo build --locked -p agistack-host
node --test --test-concurrency=1 --test-name-pattern='T1-MICRO-0[78]|T2-CORE-04|T2-CORE-07' tests/e2e/tiers/tier1_sec_micro.test.mjs tests/e2e/tiers/tier2_core_store.test.mjs
```

[客户端验收](../apps/web/scripts/plugin-browser.mjs)使用隔离的临时目录，运行生产 Web 构建、真实 Chrome 与 Electron。需要本机安装 Chrome（也可用 `CHROME_BIN` 指定路径）和 Electron 运行文件。`make test-plugin-clients` 在 Cloud 和 Desktop 分别验证安装预检与发布者风险提示。Electron 还会在重启后读取原有目录，通过设置页移除附加目录，核对请求修订号和磁盘目录。`T3-COMB-08` 另需 Cargo，先验证 Cloud 对回环模型地址的拒绝，再对注入脚本模型的 Cloud HTTP 路由执行审批测试，最后验证桌面审批。

[编译基准](../tests/bench/tests/plugin_engines.rs)在原生、Rust Guest、QuickJS 源码与热实例上分别调用同一工具和拦截器各 1,000 次，逐次验证结果。P95 包含事件总线、授权、参数转换和拦截链，不包含编译。报告的 VmRSS 是各轮测量结束时整个基准进程的驻留内存。在 macOS 上从 `ps` 读取 RSS，在 Linux 上读取 `/proc/self/status`。工具和拦截器分别要求热调用 P95 比源码入口至少降低 80%。

## 1. 背景、设计目标与刚性架构不变量

### 1.1 背景与核心命题

`deepseek-harness`（下称 **DSH**）基于 Cordis 构建了“一切皆插件”的智能体运行时，在能力解耦（Capability Seam）、会话级作用域覆盖（`ScopedLayers`）、分层配置事务对账（`Profile -> Bundle -> cordis.patch.yml`）、前端模块图与类型化插槽系统（`WebBootGraph` + `SlotMap`）、编译期共享外部模块表（`tsdown.client.ts`）以及离线静态市场索引生成（`plugin-market-generator`）上形成了完整的工程闭环。但其底层运行于单一 Node.js 信任域，外部插件安装强依赖运行期宿主机器执行 `pnpm`，且 `node:vm` 与 `script-realm` 均不构成多租户安全边界。

`agi-demos`（**AGI Stack**）已在单二进制多 Profile Rust 微内核（`cloud | desktop | headless | acp`）上落地了 Schema v2 零特权插件架构、Fail-Closed `PermissionGrantTable`、`(tenant_id, plugin_id)` 隔离存储与 AAD 凭据金库（`ApplicationCredentialVault`），以及纯 Rust 有界归档解压器（`extract_archive_safe`）。然而在插件作用域粒度、WASM 热路径性能、跨端流式投影、前端任意 Slot 组件挂载、**插件 SDK 共享库解耦**以及**树外插件独立编译、确定性打包、签名与发布**六个方面仍存在结构性缺口。

重构前以 Plan/Todo 为例，后端注册在 `apps/host/src/plugins`，业务服务在 `crates/harness`，DTO 在 `crates/contracts`，预览与会话状态又分散在 Web 的组件和 Agent 插件中。按插件归组后，作者可以在一个目录内修改功能、运行测试并构建制品。跨插件依赖通过公开契约和宿主授权的能力表达。

### 1.2 不可妥协的架构不变量（Non-Negotiable Invariants）

以下约束补充仓库 `AGENTS.md`。原有的上下文压缩、工具结果恢复、桌面隔离等要求继续适用。

1. **Wasm32 纯净可移植性**　`crates/core`、`crates/runtime` 以及新增的 `crates/plugin-abi`、`crates/plugin-sdk` 必须在 `wasm32-unknown-unknown` 目标下零警告编译，严禁引入 `tokio` 或 `std::time` 直接依赖。
2. **WebSocket 三帧契约零漂移**　`crates/api` 与 `apps/web` 之间的会话主通道严格保持 `session_event`、`stream_frame`、`projection`（及终态 `error`）三类帧，所有 DTO 由 Rust 经 `ts-rs` 单向生成。插件扩展会话状态必须折叠进 `projection` 帧的扩展命名空间，不得私自扩张顶层帧种类。
3. **绝对零特权架构（Zero-Privilege）**　不存在内置特权插件。宿主微内核仅承担 5 项平台职责（插件生命周期、UI 与设置组装、事件驱动跨插件通信、`/api/v1/p/{plugin_id}/*` 路由与 WS 隔离、安全/权限/租户/审计）。静态打包进 `agistack-host` 的内置插件与树外独立编译安装的 `.agipkg` 插件共享完全一致的 Schema 清单与 `ScopedHostApi` / `PluginUiSdk` 门面。
4. **生产安装不依赖外部编译工具链**　生产运行期宿主（含云端容器与桌面端 Electron 子进程）绝不依赖外部 `node`、`npm`、`pnpm` 或 `cargo` 现场拉包编译。依赖解析与制品构建在发布前完成。宿主验证并挂载制品，允许在自身沙箱内生成引擎缓存。
5. **Agent-First 决策与全链路审计**　所有主观语义判断（插件按需推荐、动态能力路由、异常恢复引导）均由 Agent 通过受审计的结构化工具调用完成。确定性代码仅负责协议校验、配额计数、加密验签与事务回滚。
6. **桌面端凭据自治与前端体积红线**　所有插件密钥统一托管于 `ApplicationCredentialVault`（零 OS Keychain 依赖）。`apps/web` 生产构建（含共享插件运行时底座）gzip 体积严格控制在 `500 KB` 以内。
7. **零 Clippy 豁免**　全工作区通过 `cargo clippy --workspace --all-targets -- -D warnings`，异步路径严禁跨 `.await` 持有同步锁。

---

## 2. `deepseek-harness` 与 `agi-demos` 逐层对照诊断矩阵

| 架构维度 | `deepseek-harness` 机制 | `agi-demos` 现状 (`v0.2.0`) | 差距诊断与架构取舍 |
| :--- | :--- | :--- | :--- |
| **1. 安全与多租户边界** | 单 Node 进程共享 `ctx`。`node:vm` 与 `script-realm` 非安全沙箱 | Fail-Closed `PermissionGrantTable` + `ScopedHostApi` + 多租户 AAD 金库 + QuickJS WASM 配额 | **保留并强化 AGI Stack**　维持能力表与多租户隔离，补齐制品 Ed25519 签名供应链校验 |
| **2. 能力解耦与作用域** | `ScopedLayers`、Preset 隔离与五种事件分发模式 | 订阅支持租户过滤，`request_to` 可指定提供方。处理器按主题全局注册，部分注册按 `"default"` 校验，`publish` 串行等待 | 将处理器、拦截器和设置按作用域分层，保留指定提供方和授权校验 |
| **3. 分层装配与事务回滚** | Profile、Bundle 与多行补丁，激活失败可回滚 | `profile.patch.yaml` v1 按插件保存覆盖项，已有单插件配置版本检查、原子替换和金库补偿，安装失败也有回滚路径 | 增加 Bundle、多实例行、整份补丁的并发控制及跨行激活回滚 |
| **4. 外部后端插件执行** | Node ESM 常驻 Fiber，状态随 `apply(ctx)` 驻留，`ctx.hmr` 增量驱逐模块 | `WasmPluginToolHost` 每次调用拼接全量 JS 源码并 `new _AsyncFunction` 重新解析求值。无外部编译型 `.wasm` 插件形态 | **双轨运行时优化**　QuickJS `.qjsc` 字节码缓存 + 常驻 Fiber 实例池 + 新增 Rust 编译型 `wasm_module` 运行时 |
| **5. 跨端协议与会话投影** | Typert 一元与双工流、可注册的会话事件折叠 | 已有流式 HTTP/SSE、插件 WS 和 `ProjectionUnit`。管理事件流需要 `host:events:inspect`，插件缺少面向普通用户的可见主题和投影注册入口 | 增加受限订阅、流式路由声明和插件投影适配 |
| **6. 前端模块图与 UI Slots** | 模块组合、Source Map、插槽生命周期与样式隔离 | 已装配视图、插槽、命令和设置，支持内置 `header.actions` 组件。外部插槽主要显示按钮或卡片，JWT 模式的 Blob URL 无法作为相对分块的基址 | 引入 `ClientBootGraph`、受控资源加载、组件入口与分作用域的插槽管理 |
| **7. 运行时自省与动态扩展** | 跨端自省、会话动态包与插件推荐 | `runtime_inspect` 覆盖宿主六类状态，Bot 已有任务审批卡片 | 增加 `client_slots` 查询、会话动态插件和插件推荐卡片 |
| **8. 插件 SDK 共享库抽象** | 通过 `peerDependencies` 共享运行时，区分外部模块与可内联库 | `domain_plugins.rs` 混合多个业务域，Bot 已拆出协议与运行时。内置 UI 依赖宿主组件及其他插件 Store，外部模块的宿主全局对象仅提供 React | 分离 ABI、Guest SDK 和 UI SDK，按插件归属 DTO，集中管理共享模块 |
| **9. 独立编译打包与发布** | 独立编译预设与离线市场索引生成 | 已有下载摘要校验和有界解包。Host CLI 尚无 `plugin` 子命令 | 增加树外脚手架、确定性签名包和 Git、OCI、npm 静态市场索引 |
| **10. 代码组织** | 插件包通过服务定义与宿主组合 | Rust 注册、业务服务、Web 包装组件和测试分散在多个工作区成员 | 用 `plugins/<id>/` 统一源码归属，分别保留 Cargo 与 pnpm 构建入口 |

---

## 3. 双平面目标插件架构与核心优化设计

### 3.1 微内核层 · `ScopedLayers` 多级作用域与五模态事件总线 (`crates/runtime`)

参考 DSH 的 `packages/core/scope`，在 `crates/runtime` 中分离能力的定义、提供与消费。

1. **四级作用域栈 (`ScopePath` & `ScopedLayers<T>`)**
   - 作用域路径为 `Global -> Tenant(tenant_id) -> Workspace(workspace_id) -> Session(session_id, Option<agent_id>)`。
   - `HostEventBus` 的 Request Handler 表、Waterfall 拦截器表以及 `SettingsRegistry` 统一基于 `ScopedLayers` 存储。全局插件注册于 `Global` 层，租户定制连接器挂载于 `Tenant` 层，带 `isolate: true` 的 Agent Preset、Subagent 或会话级动态插件挂载于 `Session` 层。
   - **就近遮蔽与分层回收**　请求从调用方最深层 `ScopePath` 向上查找，Waterfall 拦截器按作用域自外向内合并。Session 或 Subagent 结束时，关联的 `EffectStack` 统一撤销该层注册项并清理资源。
2. **消除 `"default"` 租户硬编码与规范化 Seam 依赖**
   - `ScopedHostApi` 注册事件处理器、拦截器、HTTP 和 WS 路由时按挂载作用域校验权限，移除固定的 `"default"` 租户参数。调用时仍校验请求主体，作用域回退不能扩大授权。
   - `PluginManifestV2` 中的 `provides` 与 `dependencies.target` 共用以下命名空间。
     - 保留 Schema 2.0 的 `capability:<domain>` 解析与依赖匹配。新能力可声明 `seam:<domain>`，例如 `seam:memory-store`。
     - `tool:<tool_name>`
     - `event:<topic>`
     - `projection:<namespace>`
     - `ui-slot:<slot_name>`
3. **五种显式事件分发模式 (`DispatchMode`)**
   - 在 `HostEventBus` 与 `ScopedHostApi` 中明确区分并校验五种分发原语，并在 `TopicCatalogEntry` 记录模式契约。
     - `events_emit`（`DispatchMode::Emit`）非阻塞入队投递，不阻塞主链路，单订阅者异常记入审计日志。
     - `events_parallel`（`DispatchMode::Parallel`）使用 `futures::future::join_all` 并发等待所有匹配订阅者完成，慢插件不再串行阻塞兄弟插件。
     - `events_serial`（`DispatchMode::Serial`）按 `(priority, registration_seq)` 严格有序异步执行。
     - `events_bail`（`DispatchMode::Bail`）按优先级顺序调用处理器，遇到首个 `Ok(Some(value))` 立即短路返回，适用于权限裁决、路由抢占与缓存命中。
     - `events_run_intercept`（`DispatchMode::Waterfall`）保留现有洋葱圈中间件模型，强制未显式声明 `short_circuit: true` 的拦截器必须调用 `next(env)`。

### 3.2 装配与配置层 · `Profile -> Bundle -> Multi-Row Patch` 事务化对账 (`crates/plugins`)

原有 `ProfilePatchFile` v1 按 `plugins[plugin_id]` 持久化，[配置提交模块](../crates/plugins/src/config/commit.rs)为密钥写入提供补偿和重启恢复。v2 复用这些机制，扩展到有依赖关系的多行变更。

1. **多实例行定址（`EntryRowId`）与 Bundle 组合层**
   - 将 `profile.patch.yaml` 升级为 `version: 2`，在内存中兼容读取旧格式。
     - `bundles: Vec<BundleSelection>` 支持在基础 Profile 之上叠加有序的组合包补丁层（如 `bundle-coding`、`bundle-research`、`bundle-enterprise-audit`）。
     - `rows: BTreeMap<EntryRowId, RowPatchSpec>` 区分包 `plugin_id` 与实例 `row_id`。默认行沿用插件 ID。声明 `multi_instance` 的插件可用 `op: insert` 新建行，各行拥有独立的配置、授权和按租户隔离的存储。行 ID 在同一 Profile 内唯一，禁止与其他插件的默认行冲突。
2. **乐观锁并发控制（`revision`）与事务化激活回滚**
   - **配置版本**　保留 `config_revision`、可选的 `expected_revision` 和冲突响应 `409 CONFIG_CONFLICT`。旧客户端继续操作默认行，单行写入在同一写锁内合并最新补丁并递增整份补丁版本。
   - **补丁版本**　v2 管理接口对启停、配置、授权和增删行使用整份补丁的 `revision: u64` 做比较并交换。版本不匹配时返回 `409 plugin_manager/revision_conflict`，不触碰金库和运行实例。批次成功只递增一次补丁版本。
   - **事务边界**　先校验配置、授权与依赖，保存受影响行和磁盘原字节，密钥补偿记录仅存于金库。暂存新实例并验证激活状态后再发布补丁与注册项。依赖缺失、激活超时、`FiberState::Failed` 或写入失败时撤销新注册，恢复旧实例、补丁与密钥。重启时先完成未决恢复，恢复失败则拒绝应用该批变更。
   - **兼容读取**　v1 映射到默认行，保留启停、来源、配置版本和已授予的权限。仅读取不改写文件。旧管理配置使用固定 `"default"` 金库命名空间，迁移时按原 Profile 和插件核对归属，禁止将凭据复制给新实例或其他租户。

### 3.3 后端执行引擎层 · QuickJS 预编译字节码、常驻实例池与原生 `WasmModule` (`crates/ptc-wasm` & `crates/plugins`)

消除 `crates/plugins/src/execution/wasm_host.rs` 每次调用重新拼接并解析全量 JS 源码的性能损耗，并支持加载编译型 WASM 插件。

1. **安装/加载期 `.qjsc` 字节码预编译**
   - 在 `finalize_staged_install` 或首次启动对账时校验 `wasm_js` 入口。只有经过可信签名验证、引擎版本及源码摘要均匹配的随包字节码可直接载入。缺失或不兼容时，由 `agistack-ptc-wasm` 从已校验源码生成带 `(quickjs_version, source_sha256)` 校验头的缓存。缓存独立于只读制品，语法错误在安装或校验期报告。
2. **Fiber 驻留热实例（Warm Instance）与配额重置**
   - 插件在 `FiberState::Active` 期间持有已求值模块导出的热上下文（支持可选的 `activate(host, config)`、`onConfigChange(nextConfig)` 与 `dispose()` 钩子），单实例严格限制内存上限（`runtime.limits.max_memory_bytes`，默认 `16 MiB`）。
   - 每次 `handleTool` / `handleRoute` / `handleEvent` 直接调用已绑定导出函数，调用前重置 `max_fuel` 与 `max_wall_ms` 计时器，调用后执行微任务排空与内存水位检查（超限则主动轮转重建实例）。性能目标与测量方法见第 8 章。
3. **新增编译型 `PluginRuntimeKind::WasmModule`**
   - 复用宿主 `wasmtime::Engine`，支持加载由 Rust/C/Go 独立编译的标准 `.wasm` 模块（详见第 4.2 节 `agistack-plugin-sdk` ABI），通过编译基准比较与 `native_module` 的调用开销。

### 3.4 跨端通信与投影层 · 租户级事件流、流式路由与 `SessionProjection` Seam (`crates/core`, `crates/api`, `apps/web`)

1. **修复前端普通租户插件实时事件订阅**
   - 保留 `/api/v1/events/stream` 管理流及前后端的 `host:events:inspect` 检查，包括 `wire.*` 的额外授权。`PluginUiSdk.events.subscribe` 对普通用户使用独立的插件事件流。
   - 在 `EventPublishSpec` 增加默认关闭的 `client_visible`。`/api/v1/p/{plugin_id}/events/stream` 仅转发由该已激活插件声明并发布、当前主体有权读取且租户匹配的脱敏事件。涉及会话的事件还要验证会话访问权。插件卸载或权限撤销后停止投递。
2. **声明式流路由（Server-Sent Stream & Bidirectional WS RPC）**
   - 复用现有 `PluginBodyStream` 与 `HostWsRouteRegistry`，在 `PluginRouteSpec` 中声明 `response_mode: "unary" | "sse_stream" | "duplex_ws"`，前端 `PluginUiSdk.routes.stream(path, body, { signal })` 原生返回支持 `AbortSignal` 取消的 `AsyncIterable<T>`。
3. **开放零特权 `SessionProjection` 插件扩展点**
   - 在不改动三帧 WebSocket 顶层结构的前提下，于 `SessionEventPayload` 中规范化带 `ignorable: true` 语义的插件会话事件 `PluginCustom { plugin_id, event_type, payload }`。
   - 在 `SessionSnapshotDto` 增加 `plugin_projections: BTreeMap<String, Value>`，由现有 `ServerWireFrame::Projection { session_id, snapshot }` 携带。复用 `ProjectionUnit` 的折叠与恢复机制，宿主按插件和投影命名空间隔离状态，以 `(prev_state, session_event) -> next_state` 支持重放、重连和会话 Fork。

### 3.5 前端组装与插槽层 · `ClientBootGraph`、全插槽组件挂载与分级隔离 (`apps/web`)

`apps/web/src/host/` 负责装配与资源加载，`apps/web/src/slots/` 负责插槽生命周期。

1. **构建 `ClientBootGraph` 并根除 JWT 临时 Blob URL 缺陷**
   - 宿主按当前激活插件与访问者 `Principal` 生成带脱敏同步配置与内容哈希 `rev` 的 `ClientBootGraph`（可通过首页注入或 `/api/v1/ui/boot-graph` 拉取），并提供 `/api/v1/plugins/combo.mjs?entries=<id1>@<rev1>,<id2>@<rev2>` 不可变缓存（`Cache-Control: private, max-age=31536000, immutable`）与按需 Indexed Source Map v3 合成（单请求 URL 长度上限 3 KiB）。
   - JWT 模式由宿主签发短期、绑定会话且仅限资源读取的 `HttpOnly`、`SameSite=Strict` Cookie。每次请求入口、相对分块和资源都校验插件身份、版本与授权。保留 `ui:client_module` 授权和同源路径检查。移除 `ExternalClientModuleHost.tsx` 的 Blob 中转，恢复标准 ESM 相对导入。
2. **从内置组件注册扩展到插件声明的组件入口**
   - 扩展 `PluginUiSlotSpec` 支持 `entry: Option<String>`、`export_name: Option<String>`、`match_key: Option<String>` 与 `scope: "root" | "session" | "session_maybe"`。
   - 保留现有 `header.actions`、按钮、设置卡片和沙箱 iframe 渲染。对已授权且声明了入口的 `client_module`，`syncPluginUiSlots` 加载指定导出并注入作用域上下文，支持工具卡片、对话节点、输入框和侧栏等插槽。
3. **父子 Slot 所有权、DOM 样式作用域与热重载错误自愈**
   - `SlotRegistry.tsx` 增加父子声明绑定与 `registry.inject(slotName, callback)`，父插槽卸载时自动递归清理子插槽贡献。
   - 所有 `SlotHost` 渲染出口统一包裹 `display: contents` 的 `<div data-slot={name} data-plugin={entry.pluginId}>`（行内插槽用 `<span>`），配合构建期自动注入的 CSS `@scope` 规则截断跨插件样式污染。
   - `SlotHost` 的崩溃退位列表 `abdicated` 改为记录 `${entry.id}@${entry.rev}`，插件热修复更新 `rev` 后自动清除退位标记并恢复挂载。

### 3.6 Agent-First 自省与动态演进层 · 跨端 `runtime_inspect`、会话动态插件与推荐卡片

1. **双向 `runtime_inspect`（新增 `scope: "client_slots"`）**　仅在注册了 `agistack.plugin-tools` 且调用已获授权的 Profile 中，支持向当前活跃会话连接的浏览器客户端发起带 `5000ms` 超时的只读查询，返回实时已注册 Slot 树、各插槽占用插件及最近一次前端 `SlotEntryBoundary` 渲染异常摘要。
2. **会话级双端动态插件**　每个临时包的版本不可变。后端运行在会话作用域的 `WasmPluginToolHost` 中，前端经用户在 `conversation.composer` 审批后挂载到同一会话。将渲染异常摘要送入 Agent 下一轮上下文，修订产生新版本。关闭会话时销毁两端实例。
3. **插件推荐 `ActionCard`**　Agent 通过受审计的结构化工具调用判断任务所需的可选能力，将推荐写入会话。用户确认后，宿主按原有安装和权限流程处理。

---

## 4. 插件 SDK 三层共享库抽象设计

仓内插件与树外插件共用以下三层接口。契约、后端 SDK、前端运行时和构建工具分别发布，源码位置与依赖约束见第 7 章。

```text
Layer 3: 前端 UI 共享库与打包器
  ├── @agistack/plugin-ui-sdk       (React Hooks / SlotHost / PluginUiSdk / Theme / i18n)
  ├── @agistack/ui-primitives       (Quiet Studio v2 语义 Token 组件库，零硬编码颜色)
  └── @agistack/plugin-bundler      (Vite/Rolldown 预设：外部化模块表 + 纯净度门禁 + CSS @scope + 资源哈希)

Layer 2: 后端双轨 Guest SDK
  ├── crates/plugin-sdk             (Rust Guest API，支持 in-host 与 wasm32)
  ├── crates/plugin-sdk-macros      (构建期过程宏 #[agistack_plugin])
  ├── @agistack/plugin-sdk          (TS/JS 包: definePlugin 强类型构建器，编译至 QuickJS ESM / .qjsc)
  └── @agistack/plugin-testkit      (MockScopedHost 内存态单元测试运行器，零宿主进程启动)

Layer 1: 可移植跨语言 ABI 契约底座
  ├── crates/plugin-abi             (wasm32-clean Rust crate: Manifest v2.0–2.2, Envelope, Http/Ws, Projection, Error)
  └── @agistack/plugin-contracts    (由 Rust 导出的 TS 类型与无状态常量，可内联)
```

### 4.1 契约底座（`crates/plugin-abi` 与 `@agistack/plugin-contracts`）

- `crates/contracts` 保留平台公共 DTO。`domain_plugins.rs` 中的业务 DTO 按所有权迁到插件的 `contracts` 包，跨插件调用只共享公开类型。
- `crates/plugin-abi` 的运行时依赖仅有 `serde`、`serde_json`，定义 `PluginManifestV2`、`EventEnvelope`、`DispatchMode`、`ScopePath`、`PluginError`、`ProjectionFoldInput` 及可序列化的 HTTP 请求和响应数据。Runtime 将授权主体映射为最小上下文，保留 `PrincipalContext`、`PluginBodyStream`、WS 会话及回调。
- `@agistack/plugin-contracts` 从 Rust 通过 `ts-rs` 导出公共插件接口，允许内联类型和无状态常量。导出依赖仅用于生成步骤，不进入 Guest 运行时。

### 4.2 后端双轨 Guest SDK（`crates/plugin-sdk` & `@agistack/plugin-sdk`）

#### 轨 A · Rust 双目标统一 SDK（`crates/plugin-sdk`）

`crates/plugin-sdk-macros` 作为独立的 `proc-macro` crate 提供 `#[agistack_plugin]`，由 `crates/plugin-sdk` 重导出。宏根据构建目标生成两种适配。

- **`in-host`**　SDK 可选依赖 `agistack-runtime`。`GuestHostApi` 委托给 `ScopedHostApi`，宏生成符合 `Send + Sync` 和宿主异步约束的 `PluginFactory` 与 `ZeroPrivilegePlugin` 适配器。
- **默认 `wasm32-unknown-unknown`（树外独立编译模式）**　宏生成标准 C-ABI 线性内存导出函数表，通过单一受控宿主导入函数 `__agistack_host_call(op_ptr, op_len, req_ptr, req_len) -> u64` 与宿主 `WasmModuleHost` 通信。

```rust
// crates/plugin-sdk 核心 Guest 门面与 ABI 约定
#[cfg_attr(feature = "in-host", async_trait)]
#[cfg_attr(not(feature = "in-host"), async_trait(?Send))]
pub trait AgiStackPlugin: Default + 'static {
    fn manifest() -> PluginManifestV2;
    async fn activate(&mut self, host: &GuestHostApi) -> Result<(), PluginError>;
    async fn handle_tool(&self, tool: &str, args: Value, ctx: CallContext, host: &GuestHostApi) -> Result<Value, PluginError> {
        Err(PluginError::not_implemented(tool))
    }
    async fn handle_route(&self, req: PluginHttpRequest, host: &GuestHostApi) -> Result<PluginHttpResponse, PluginError> {
        Ok(PluginHttpResponse::not_found())
    }
    async fn handle_event(&self, env: EventEnvelope, host: &GuestHostApi) -> Result<Value, PluginError> {
        Ok(Value::Null)
    }
    fn fold_projection(&self, projection_id: &str, state: Value, event: &Value) -> Result<Value, PluginError> {
        Ok(state)
    }
}

// wasm32 Guest 导出的确定性 ABI 符号表：
// - __agistack_abi_version() -> u32
// - __agistack_alloc(size: u32) -> u32
// - __agistack_dealloc(ptr: u32, size: u32)
// - __agistack_manifest() -> u64          // (ptr << 32) | len
// - __agistack_activate(cfg_ptr: u32, cfg_len: u32) -> u64
// - __agistack_invoke(kind: u32, ptr: u32, len: u32) -> u64
// - __agistack_dispose()
```

#### 轨 B · TypeScript QuickJS SDK（`@agistack/plugin-sdk`）

- `@agistack/plugin-sdk` 提供 `definePlugin(...)`。构建器从实现提取工具、路由和事件签名，与源码清单核对后生成 `agistack-plugin.json`。接口冲突或缺少声明时构建失败，禁止根据代码推断并追加授权。
- 提供 `@agistack/plugin-testkit`，内置 `createPluginTestHarness(plugin, { config, permissions })`，在本地 Node / Vitest 中完整模拟 `ScopedHostApi` 权限拒绝（Fail-Closed 测试）、KV 存储、金库读写与事件拦截链。

### 4.3 前端 UI 共享运行时 SDK 与打包纯净度体系

前端将共享运行时、可内联库和构建期校验分开管理。

1. **宿主共享外部模块表（Host Shared Externals，严禁插件私自打包）**
   - `apps/web` 通过 `<script type="importmap">` 与冻结的模块注册表共享以下依赖。
     - `react`、`react-dom`、`react/jsx-runtime`
     - `zustand`、`zustand/react/shallow`
     - `@agistack/plugin-ui-sdk`
     - `@agistack/ui-primitives`
   - 任何树外 `client_module` 插件编译产物均保留标准 ESM `import { usePluginSdk } from '@agistack/plugin-ui-sdk'` 语句，由浏览器直接解析到宿主同一内存实例。
2. **允许内联层（Inline-Safe Libraries）**
   - `@agistack/plugin-contracts` 以及插件自身引入的纯计算/格式化轻量依赖（无全局 DOM/React Context 状态）允许打包器 Tree-shake 内联进插件自己的 `ui/client.mjs`。
3. **编译期纯净度门禁（`@agistack/plugin-bundler` Purity Gate）**
   - 构建器拒绝以下三类产物。
     - 私自将 `react` 或 `react-dom` 打包进插件产物。
     - 跨插件直接值导入其他插件源码或宿主私有路径（`@/components/*`、`@/stores/*`）。
     - CSS 文件中出现未通过 `var(--*)` 引用的硬编码颜色值（守护 Quiet Studio v2 亮暗双主题一致性）。
   - 同时自动完成 CSS `@scope` 包裹与 `ui/assets/<name>.<hash8>.<ext>` 资源提取重写。

---

## 5. 插件独立编译、确定性打包、签名与多源发布体系

### 5.1 仓内与树外共用的插件源码布局

仓内的 `plugins/<id>/` 就是独立仓库的根目录。下例展示带 UI 的 Rust 树外插件。QuickJS 版本将后端入口换成 `backend/package.json` 与 `backend/src/index.ts`。第 7.2 节以仓内 Plan/Todo 展开模块划分。两者采用相同的相对路径，支持按需省略无关目录。

```text
acme.jira-sync/
├── agistack-plugin.toml             # 声明身份、权限、依赖及构建入口
├── backend/
│   ├── Cargo.toml                   # Rust wasm_module 后端
│   └── src/lib.rs
├── contracts/                       # 可选的业务协议包
├── ui/
│   ├── package.json
│   ├── vite.config.ts               # defineAgiStackPluginBuild()
│   └── src/
│       ├── index.tsx                # 导出视图与插槽组件
│       ├── styles.module.css
│       └── assets/
├── skills/                          # [可选] SKILL.md 技能包
├── workflows/                       # [可选] 声明式工作流 YAML/JSON
├── rules/                           # [可选] 项目规则 Markdown
├── locale/
│   ├── en.json                      # { "meta": { "title": "...", "description": "...", "detail": "docs/DETAIL.md" }, "ui": { ... } }
│   └── zh-CN.json
├── docs/
│   └── DETAIL.md
├── icon.svg                         # 自包含矢量图标（<= 256 KiB）
└── tests/
    └── plugin.test.ts               # 基于 @agistack/plugin-testkit 的离线单元测试
```

### 5.2 确定性归档格式规范（`.agipkg`）

目标产物 `<id>-<version>.agipkg` 使用确定性 GZIP 压缩的 USTAR/PAX 归档。现有本地安装入口识别 `.tar.gz`、`.tgz` 和 `.zip`。增加 `.agipkg` 识别与验签后，复用 `crates/plugins/src/archive.rs` 的有界解包逻辑，保留单包 `64 MiB`、单文件 `16 MiB` 和禁止符号链接等限制。

1. **内部标准布局**
   - `agistack-plugin.json` 保存规范化后的 Schema 2.1 或 2.2 清单，包含构建器填充的 `artifact_hashes` 与 `sdk_api_version`。打包保留 2.2 清单中声明的执行与激活策略。
   - `CHECKSUMS.sha256` 按路径排序，覆盖规范化清单与全部载荷文件，排除摘要表自身和 `SIGNATURE.ed25519`。
   - `SIGNATURE.ed25519` 记录 `key_id`（公钥 SHA-256 前 16 字节的十六进制）、`public_key_ed25519`、`created_at_utc` 及对 `canonical(agistack-plugin.json) || "\n" || CHECKSUMS.sha256` 的 64 字节 Ed25519 签名。先打包再签名，验签时根据外部信任配置认定发布者。
   - `backend/plugin.wasm`（`wasm_module`）或 `backend/entry.mjs` 和可选的 `backend/entry.qjsc`（`wasm_js`），纯 UI 插件可省略。
   - `ui/client.mjs`、`ui/client.mjs.map`、`ui/client.<chunk>.mjs`、`ui/assets/*`。
   - `skills/*`、`workflows/*`、`rules/*`、`locale/*.json`、`docs/*`、`icon.svg`。
2. **字节级可复现规则（Reproducible Packaging）**
   - 归档内所有条目按 UTF-8 路径严格升序写入。
   - TAR Header 中 `mtime = 0`、`uid = 0`、`gid = 0`、`uname = ""`、`gname = ""`，文件权限统一为 `0644`（目录 `0755`）。
   - GZIP Header 中 `mtime = 0`、`OS = 255 (unknown)`。
   - SourceMap 的 `sourceRoot` 统一归一化为 `agistack-plugin://<id>@<version>/`，剔除构建机物理路径。

### 5.3 宿主内置开发者 CLI 规范

[命令分发](../apps/host/src/plugin_cli.rs)在打开运行配置和存储之前处理 `agistack-host plugin`。只有本地开发和 CI 的构建命令可以调用编译工具链。生产安装仅校验并装载预构建制品。

```text
# 1. 初始化独立插件仓库脚手架
agistack-host plugin init <dir> --template <rust-wasm|rust-process|ts-fullstack|ui-only|mcp-bundle|declarative>

# 2. 本地树外热重载开发（监听变更 -> 增量编译 -> 推送至本地运行中的 Host 热替换 Fiber 与前端模块图）
agistack-host plugin dev <dir> [--host http://127.0.0.1:8000] [--once] [--accept-risk]

# 3. 静态契约、权限最小化、WASM 导入表、前端纯净度与多语言资源完整性门禁
agistack-host plugin check <dir> [--strict]

# 4. 生成字节级可复现的 .agipkg（含 QuickJS .qjsc 预编译与 CHECKSUMS.sha256）
agistack-host plugin pack <dir> [--prebuilt] --out-dir ./dist

# 5. Ed25519 密钥对生成、离线制品签名与独立验签
agistack-host plugin keygen --out ~/.agistack/keys/publisher.key
agistack-host plugin sign ./dist/acme.jira-sync-1.2.0.agipkg --key ~/.agistack/keys/publisher.key
agistack-host plugin verify ./dist/acme.jira-sync-1.2.0.agipkg [--trusted-keys ./trusted-keys.json]

# 6. 从多源列表离线生成静态插件市场索引（零插件代码执行）
agistack-host plugin index-gen --input ./sources.yaml --output ./site/index.json --title "AGI Stack Market"
```

### 5.4 多渠道发布与离线静态市场索引生成器

索引构建参考 DSH 的 `apps/plugin-market-generator`，在发布端生成静态文件。运行中的宿主直接读取索引。

1. **三类发布载体支持**
   - **Git Releases（GitHub / GitLab / Gitea）**　识别 `<plugin-id>@X.Y.Z` 或 `vX.Y.Z` Release Tag 下的 `.agipkg` 资产附件。
   - **OCI Registry Artifact（企业内网与云原生分发）**　支持 `oci://ghcr.io/<org>/<plugin>:<version>`（MediaType `application/vnd.agistack.plugin.v2+tar+gzip`），无缝接入企业 Harbor / ECR 鉴权与镜像同步。
   - **npm Registry（DSH 生态兼容）**　保留现有 `market_parsers.rs` 对 `dsh_v1_index` 和 `tarball` 地址的解析，支持渐进式迁移或桥接纯声明式/MCP 包。
2. **离线静态索引生成（`plugin index-gen`）**
   - 仅通过受 `net-guard` SSRF 保护的只读请求拉取包头与 `.agipkg` 字节流，在内存中基于 `BoundedReader` 校验 `CHECKSUMS.sha256` 与 `SIGNATURE.ed25519`，绝不执行包内任何脚本或 WASM。
   - 提取最高稳定版的 `locale/*.json` 多语言元数据、`icon.svg`（小于等于 `16 KiB` 内联为 `data:image/svg+xml;base64,...`，超出则输出至同级 `icons/<id>-<hash8>.svg` 并自动清理过期图标）、所有可用版本的 `compatibility.host_api`、`download_url`、`sha256` 与 `signer_key_id`，输出静态 `index.json`（任何静态托管服务如 GitHub Pages、S3、MinIO 均可直接对外提供市场服务）。
3. **宿主分级信任与验签门禁（Tiered Trust Policy）**
   - `Official`（匹配编译固化的官方根公钥）与 `TrustedPublisher`（匹配管理员在 `trusted_publishers.json` 配置的企业/社区公钥）自动通过验签并展示已验证发布者标识。
   - `SelfSigned / Unsigned` 在 Cloud 下默认拒绝安装，除非平台超级管理员显式开启租户开发豁免。Desktop 与 Headless 要求显式传入 `accept_risk = true` 并记录审计。签名无效或文件被篡改时直接拒绝。

---

## 6. Schema 2.1、2.2 与核心接口增量变更清单

### 6.1 `schemas/agistack-plugin.schema.json` 向后兼容增量字段

Schema 2.0 继续按现有语义解析。Schema 2.1 与 2.2 的增量字段须在 JSON Schema、Rust 解析与校验、生成的 TypeScript 契约中同步声明。`PluginManifestV2` 会显式检查版本。

1. **`runtime.kind` 扩展**　枚举由 `["native_module", "wasm_js", "mcp", "declarative"]` 扩展为 `["native_module", "wasm_module", "wasm_js", "mcp", "declarative"]`。
2. **`runtime.bytecode_entry`**　可选字符串（如 `"backend/entry.qjsc"`），声明随包预编译的 QuickJS 字节码路径。
3. **`runtime.limits.max_memory_bytes`**　可选整数（范围 `1048576` 至 `268435456`，默认 `16777216` 即 16 MiB），约束常驻 WASM 实例线性内存上限。
4. **`multi_instance`**　布尔值（默认 `false`），声明该插件是否允许在 `profile.patch.yaml` 中通过 `op: insert` 实例化多条独立 `EntryRowId`。
5. **`events.publishes[*]` 新增字段**
   - `mode`: `"emit" | "parallel" | "serial" | "bail" | "waterfall"`（2.1 起默认 `"emit"`，2.0 保留原有发布语义）
   - `client_visible`: `boolean`（默认 `false`，控制该主题是否允许同租户前端通过 `PluginUiSdk.events.subscribe` 订阅）
6. **`routes[*].response_mode`**　`"unary" | "sse_stream" | "duplex_ws"`（默认 `"unary"`）。
7. **顶层 `projections` 数组**　以下片段放入清单 Schema 的 `properties` 中。
   ```json
   {
     "projections": {
       "type": "array",
       "default": [],
       "items": {
         "type": "object",
         "required": [
           "id",
           "event_types"
         ],
         "additionalProperties": false,
         "properties": {
           "id": {
             "type": "string",
             "pattern": "^[a-z0-9][a-z0-9._-]{0,63}$"
           },
           "event_types": {
             "type": "array",
             "items": {
               "type": "string"
             },
             "minItems": 1
           },
           "initial_state": {
             "type": "object",
             "default": {}
           }
         }
       }
     }
   }
   ```
8. **`ui.slots[*]` 扩展字段**
   - `scope`: `"root" | "session" | "session_maybe"`（默认 `"root"`）
   - `entry`: `string | null`（当 `renderer == "client_module"` 或 `"sandbox_iframe"` 时指向包内前端模块路径）
   - `export_name`: `string | null`（模块具名导出组件，默认 `"default"`）
   - `match_key`: `string | null`（用于 `keyed` 插槽匹配，如 `tool.call.toolview` 的工具名）
9. **`ui.external_imports`**　字符串数组，默认 `[]`，声明除宿主共享表以外依赖的公开 ESM 入口，供 `ClientBootGraph` 拓扑排序。模块引用需经宿主解析，禁止直接导入另一插件的源码。
10. **`sdk_api_version` 与 `artifact_hashes`**　构建器写入 SDK 接口版本及各载荷相对路径的 SHA-256。摘要映射排除清单自身、摘要表和签名，生成顺序为载荷、清单、摘要表、签名。旧包缺少这些字段时仍可解析，安装信任策略见第 5.4 节。
11. **`runtime.execution` 与 `runtime.activation`**　Schema 2.2 的[按需策略](../crates/plugin-abi/src/manifest/execution.rs)适用于受信签名且 `parallel = true` 的独立 `wasm_module`。省略两项沿用已有行为。进程模式同时声明 `execution = "process"` 和 `activation = "on_request"`，只支持鉴权后一次返回的 GET 路由、精确授权的事件请求和 UI 声明。客户端插槽逐项匹配 `ui:slot:<slot>` 与 `ui:client_module`。仅由工具调用触发的模块可单独声明 `activation = "on_tool"`，参见[插件管理工具](../plugins/agistack.plugin-tools/agistack-plugin.toml)。

### 6.2 核心 Rust 与 TypeScript 新增/重构模块映射

| 目标模块 | 接口与职责 |
| :--- | :--- |
| `crates/plugin-abi/`（新增） | `PluginManifestV2`（迁自 `runtime` 并重导出）、`ScopePath`、`DispatchMode`、`PluginProjectionSpec`、`PluginError`、`ArchiveSignatureEnvelope` |
| `crates/plugin-sdk/` | `AgiStackPlugin`、`GuestHostApi` 与双目标适配接口 |
| `crates/plugin-sdk-macros/` | 实现 `#[agistack_plugin]`，生成宿主工厂或 Guest ABI 导出 |
| `crates/runtime/` | 使用 ABI 的 `ScopePath`，实现 `ScopedLayers` 和 `EffectStack` 回收，定义 `PluginFactory` 接口 |
| `crates/runtime/src/event_bus.rs` 和 `scoped_api.rs` | 五种分发模式及按作用域授权的事件、HTTP、WS 注册 |
| `crates/plugins/src/config/` | `ProfilePatchFileV2`、v1 兼容读取、`TransactionalReconciler` 和金库补偿 |
| `crates/plugins/src/execution/` | `WasmPluginToolHost`、字节码缓存、热实例池及 `WasmModuleHost` |
| `crates/plugins/src/archive/` 与 `market/` | 确定性归档、`ed25519-dalek` 签名与验签、静态索引生成 |
| `crates/api/` 与 `crates/contracts/` | 受限事件流、组装 DTO 与 `SessionSnapshotDto.plugin_projections` |
| `apps/host/src/cli.rs` | 解析并分派第 5.3 节的 `plugin` 子命令 |
| `packages/plugin-contracts/` | `@agistack/plugin-contracts` 公共契约与类型导出 |
| `packages/plugin-sdk/` | `@agistack/plugin-sdk` 的 `definePlugin` |
| `packages/plugin-testkit/` | `@agistack/plugin-testkit` 的模拟宿主与测试辅助 |
| `packages/plugin-ui-sdk/` | `@agistack/plugin-ui-sdk` 的接口、Hooks 和插槽消费组件 |
| `packages/ui-primitives/` | `@agistack/ui-primitives` 的主题与通用组件 |
| `packages/plugin-bundler/` | `@agistack/plugin-bundler` 的构建预设、外部依赖和样式隔离 |
| `apps/web/src/host/` | 作用域 SDK 实现、`ClientBootGraph` 加载器、Import Map 与 `syncPluginUiSlots.tsx` |
| `apps/web/src/slots/` | `SlotRegistry.tsx` 的注册、分层查找、卸载和错误隔离 |

---

## 7. 代码结构重构与模块边界

### 7.1 目标工作区

`plugins/<id>/` 保存一个插件的源码，`crates/plugins/` 实现通用插件管理器。两者与运行时安装目录 `<data_dir>/profiles/<profile>/installed/<id>/` 分开。迁移源码不移动用户数据，启动时也不扫描开发仓库。

```text
agi-demos/
├── apps/
│   ├── host/                     # 启动、端口适配、工厂装配、CLI
│   ├── web/                      # SPA 壳、授权传输、UI 组装
│   ├── desktop/                  # Electron 启动与隔离，共用 Web 构建
│   ├── execd/                    # 沙箱执行守护进程
│   ├── browser-mcp/              # 浏览器 MCP 进程
│   └── cua-mcp/                  # Computer Use MCP 进程
├── crates/
│   ├── core/                     # 会话、循环、工具管线与投影原语
│   ├── runtime/                  # 微内核、作用域、事件和权限
│   ├── plugin-abi/               # 纯数据契约
│   ├── plugin-sdk/               # Rust Guest API
│   ├── plugin-sdk-macros/        # 编译期宏
│   ├── plugins/                  # 生命周期、装配、安装和发布
│   ├── contracts/                # 平台共享 HTTP、WS 与恢复契约
│   ├── api/                      # Axum 宿主传输层
│   ├── harness/                  # 通用 Agent 编排与端口
│   ├── bot-protocol/             # Bot 公共协议
│   ├── bot-runtime/              # Bot 任务运行时
│   ├── bot-bridge/               # 委派任务、审批和恢复
│   ├── workspace-policy/         # 目录授权、挂载校验与访问策略
│   └── …                         # 模型、存储、金库、沙箱与适配器
├── packages/
│   ├── plugin-contracts/         # 插件公共 TS 契约
│   ├── plugin-sdk/               # QuickJS Guest SDK
│   ├── plugin-testkit/           # 测试宿主
│   ├── plugin-ui-sdk/            # UI 接口、Hooks 和插槽组件
│   ├── ui-primitives/            # 通用 UI 组件与主题
│   ├── plugin-bundler/           # 构建工具
│   └── cua-repl/                 # 保留现有独立代码
├── plugins/                      # 目录名严格等于清单 id，以下为示例
│   ├── agistack.observability/
│   ├── agistack.plan-todo/
│   ├── agistack.deliverables/
│   ├── agistack.agent-runtime/
│   ├── agistack.bot/
│   ├── agistack.bot-agent-bridge/
│   ├── agistack.bot-acp/
│   └── …
├── profiles/                     # Profile、Bundle 与 Preset
├── schemas/                      # 平台 JSON Schema
└── tests/
    ├── snapshots/                # 跨插件录制场景
    ├── bench/                    # 编译后的延迟和内存基准
    ├── e2e/                      # 真实宿主与客户端场景
    └── …                         # 现有专项测试
```

**装配顺序**　构建时将原生工厂链接进 `agistack-host`，将 UI 公开入口编入 Web 的懒加载映射。启动时由 `PluginManager` 结合 Profile、补丁、已安装包、依赖和授权决定激活集。Web 只为服务端装配结果中的已激活插件挂载 Provider、视图和插槽。停用时撤销后端注册，取消 UI 订阅并卸载组件，保留用户持久化数据。

### 7.2 单插件模板与清单来源

```text
plugins/agistack.plan-todo/
├── agistack-plugin.toml          # 身份、依赖、权限、入口及贡献声明
├── backend/
│   ├── Cargo.toml
│   ├── src/
│   │   ├── lib.rs                # SDK 适配与生命周期
│   │   ├── service.rs            # 计划和待办业务逻辑
│   │   ├── routes.rs             # HTTP 入口
│   │   ├── events.rs             # 事件请求与订阅
│   │   ├── tools.rs              # submit_plan、todo_read、todo_write
│   │   └── policies.rs           # 计划模式工具策略
│   └── tests/                    # Rust 集成测试
├── contracts/
│   ├── Cargo.toml
│   └── src/lib.rs                # Rust DTO 和公开事件载荷
├── ui/
│   ├── package.json
│   ├── vite.config.ts
│   └── src/
│       ├── index.tsx             # 唯一公开 UI 入口
│       ├── components/           # 计划预览、审批、待办
│       ├── hooks/
│       ├── stores/
│       ├── services/
│       └── styles/
├── locale/                       # 插件翻译
├── tests/                        # 前后端联合场景和夹具
└── README.md
```

- **单一来源**　SDK 在编译期读取本插件 TOML 中的身份、依赖和授权声明。观测插件使用 `#[agistack_plugin]` 生成双目标入口，其余后端用 `plugin_manifest!()` 嵌入清单。构建器按目标解析入口、校验实现并生成规范化 JSON。原生工厂嵌入该结果，树外产物将对应版本写到包根。测试只比较同一目标的静态声明。Agent 预设、模型端点和沙箱默认值由宿主在装配时按 Schema 注入，再应用用户补丁并校验宿主策略。运行时配置和凭据不写入签名包。
- **按需建包**　纯后端可省略 `ui/`，纯 UI 或声明式插件可省略 `backend/`。MCP 包声明服务与资源入口，QuickJS 后端使用 `backend/package.json`。没有独立业务协议时省略 `contracts/`。SDK 支持两种目标，依赖原生服务的实现需先完成端口适配才能发布为 `wasm_module`。
- **保持身份**　目录名使用完整 `plugin_id`，Cargo 和 npm 包名独立于运行身份。移动代码不改插件 ID、路由、事件主题、视图 ID、权限字符串或存储键。多实例仅影响运行时行，不复制源码目录。

### 7.3 允许的依赖方向

实线从使用方指向依赖项，虚线表示仅在指定构建目标下启用或由工具生成的关系。图中省略通用基础库。

```mermaid
flowchart TB
  subgraph Rust["Rust 宿主与插件"]
    Host["apps/host"] --> Manager["crates/plugins"]
    Host --> Backend["插件 backend · 原生工厂"]
    Manager --> Runtime["crates/runtime"]
    Backend --> SDK["crates/plugin-sdk"]
    Backend --> Domain["插件 contracts"]
    SDK --> Macros["plugin-sdk-macros"]
    SDK -. in-host .-> Runtime
    Runtime --> ABI["plugin-abi"]
    SDK --> ABI
  end
  subgraph Web["Web 宿主与插件"]
    Shell["apps/web"] --> Entry["插件 ui 公开入口"]
    Shell --> UI["plugin-ui-sdk"]
    Entry --> UI
    Entry --> Base["ui-primitives"]
    Entry --> Types["插件业务 TS 类型"]
    UI --> Public["plugin-contracts"]
    JS["QuickJS plugin-sdk"] --> Public
  end
  Public -. ts-rs .-> ABI
  Types -. ts-rs .-> Domain
```

1. **Rust**　`PluginFactory` 由 `agistack_runtime` 提供。插件通过 SDK 与受限端口访问能力，不能依赖 `apps/host`、`PluginManager` 或兄弟插件的实现。管理器只认识工厂接口和清单，避免出现管理器与业务 crate 的循环依赖。
2. **业务契约**　只将对外载荷、事件常量和必要的纯数据类型放入提供方的 `contracts`。公共会话协议留在 `crates/contracts`。业务 DTO 的 `From` 实现随目标类型迁移，尤其是 Memory、Graph 和 Schedule，避免在旧 crate 中为两个外部类型实现外部 trait。Bot 继续复用 `bot-protocol` 与 `bot-runtime`。
3. **Web**　SDK 暴露类型、Hooks、只读作用域快照及导航、命令和插槽接口。Host 持有凭据、网络实现、注册表和 SDK 工厂，通过上下文注入。插件只能导入公开包和本插件源码，不能读取其他插件的 Store 或宿主私有的 `@/services`、`@/components` 和 `@/stores`。测试替身由 `plugin-testkit` 提供。
4. **跨插件调用**　类型依赖不授予调用权限。运行时按清单声明，经 `ScopedHostApi` 或 `PluginUiSdk` 调用。必需依赖缺失时拒绝激活，可选依赖停用时撤下对应操作并保留其他功能。Host 和 SDK 不根据业务名称推断权限。

### 7.4 内置插件的代码归属

[Rust 服务装配入口](../apps/host/src/plugins/mod.rs)注册 Guest 可调用的服务。实际激活集受 Profile、授权与依赖约束。[Web 装配入口](../apps/web/src/plugins/packages/index.tsx)注入共享服务与 Provider。[侧栏装配](../apps/web/src/host/rightbar/assembly.ts)根据已授权的清单选择布局和标签，布局插件通过 [SDK](../packages/plugin-ui-sdk/src/rightbar.ts) 获取挂载点并请求渲染标签。

每个目录都包含 `agistack-plugin.toml`，纯 UI 插件可省略 `backend/`。跨插件只依赖公开契约并通过已授权的服务通信。以下链接按功能分组。

| 插件目录 | 插件职责与宿主边界 |
| --- | --- |
| [rightbar](../plugins/agistack.rightbar/) | 提供右栏、底栏和浮窗，管理标签布局。文件、终端、变更和计划内容由各自业务插件通过 `rightbar.tab.body` 提供。 |
| [observability](../plugins/agistack.observability/)、[plan-todo](../plugins/agistack.plan-todo/)、[deliverables](../plugins/agistack.deliverables/) | 观测、计划与待办、交付物审阅分别维护自己的服务、视图和契约。会话所有权由 Agent 校验，回退文件须经工作区授权。 |
| [dev-workspace](../plugins/agistack.dev-workspace/)、[tools-workspace](../plugins/agistack.tools-workspace/) | 前者管理多目录、文件、Git 工作树、终端和工作台。后者提供工具与 Bot 文件操作。执行时校验挂载根目录及快照。 |
| [llm-router](../plugins/agistack.llm-router/) | 负责模型目录、网络策略、凭据访问、模型重绑定和 Bot 推理。启动与热切换共用模型解析器。 |
| [mcp](../plugins/agistack.mcp/)、[ptc-wasm](../plugins/agistack.ptc-wasm/) | MCP 管理连接、工具和 Bot 请求。PTC 注册程序化工具调用，复用平台的 Wasmtime 引擎。 |
| [skills-rules](../plugins/agistack.skills-rules/)、[workflows](../plugins/agistack.workflows/)、[memory-graph](../plugins/agistack.memory-graph/)、[orchestration](../plugins/agistack.orchestration/) | 分别维护技能与规则、工作流、记忆图谱、任务调度的服务与界面。宿主注入租户存储和执行端口。 |
| [lsp](../plugins/agistack.lsp/)、[browser](../plugins/agistack.browser/)、[cua](../plugins/agistack.cua/) | 独立声明与注册各自能力，复用平台适配器与 MCP 进程。 |
| [agent-runtime](../plugins/agistack.agent-runtime/)、[subagent-team](../plugins/agistack.subagent-team/) | Agent 管理会话、操作授权、投影和聊天界面。团队插件提供协作工具与团队看板。在线任务调用绑定租户和当前服务注册，重挂后旧句柄失效。 |
| [bot](../plugins/agistack.bot/)、[bot-agent-bridge](../plugins/agistack.bot-agent-bridge/)、[bot-acp](../plugins/agistack.bot-acp/) | Bot 通过公开端口委派。内部 Agent 与 ACP 分别实现传输，复用 [bot-bridge](../crates/bot-bridge/) 的任务、审批与恢复机制。 |
| [plugin-tools](../plugins/agistack.plugin-tools/) | 插件声明管理工具并发起授权请求。管理器处理受限事件。Cloud 不注册该工厂。 |

[生命周期回归](../apps/host/src/plugins/profile_snapshot_tests.rs)从运行时发现工厂，按依赖逆序停用，检查路由、事件与 UI 撤销，再从持久化配置重启并按依赖顺序启用。新增插件沿用同一测试，无须维护第二份工厂清单。

已有显式授权保持不变。Agent、工作区工具和 LSP 在旧授权缺少 `workspace.reload` 时跳过该订阅，继续使用已有的切换与快照权限。撤销必要授权仍会阻止激活。旧的团队任务句柄和并行只读工具句柄不能跨注册实例复用。

**三个试点的拆分顺序**

1. `observability` 先移出工厂和 `TelemetrySummaryDto`、`AuditEntryDto`。通过 `agent.telemetry.summary` 和 `agent.audit.list` 读取数据。UI 通过 SDK 获取当前会话，替换直接读取 `useSessionStore` 和调用跨插件 `pluginFetch` 的路径。记忆插件停用时，遥测与审计仍可用。
2. `plan-todo` 先抽出 `agent.command.authorize` 的公开请求契约和调用适配，所有权校验保留在 Agent 端。将 `state_ports.rs` 使用的数据类型与服务实现拆开，宿主把原有持久化端口适配为仅能操作当前作用域计划和待办的接口。先让 ACP 的事件调用及独立回退路径只依赖公开数据和独立的纯计划逻辑，再迁移 Harness 中的服务与工具策略。计划审批后通过现有事件请求继续会话。
3. `deliverables` 先将 `workspace_sync.rs` 的订阅契约与 `dev_workspace_registry.rs` 的目录校验分离。在版本化协议中，变更通知只用于使旧快照失效。消费者向 `agistack.dev-workspace` 定向请求 `workspace.snapshot`，通过受限端口读写。回退文件时重新验证活动目录、文件版本及权限，切换目录后拒绝旧请求。

### 7.5 宿主与平台的职责划分

| 现有位置 | 目标边界 |
| --- | --- |
| `apps/host/src/plugins/mod.rs`、`sandbox_adapter/` | `apps/host/src/adapters/` 实现金库、SQLite 和沙箱端口。`apps/host/src/plugins/` 保留工厂装配、按 Profile 注册与迁移调用，业务模块迁出 |
| `crates/plugins/src/manager*.rs`、`fiber_bridge.rs`、`config/commit.rs`、`compat.rs` | `lifecycle/` 负责启动、依赖解析、启停与安装切换，`config/` 负责补丁和金库提交，`execution/` 负责运行时适配，`ui/` 负责组装元数据。`PluginManager` 保留统一调用入口 |
| `crates/plugins/src/archive*.rs`、`market*.rs`、`builtin_catalog.rs` | `archive/` 负责有界解包、确定性封包与签名，`market/` 负责下载、解析、离线目录和索引。内置市场样例按磁盘包安装，保持与原生工厂的区别 |
| `apps/web/src/host/PluginUiSdk.ts`、`apps/web/src/plugins/packages/index.tsx` | 公开接口迁到 UI SDK，注册器只装配各插件的公开入口。业务包装组件、Provider、翻译、样式与单测随插件迁走 |
| `apps/web/src/components/`、`apps/web/src/slots/` | 通用组件进入 `ui-primitives`。插件管理、权限、设置组装、事件检查及插槽生命周期仍归 Host。保留 `UiAssemblySlotDto` 的 `renderer` 和 `action_view`，避免通过概览 DTO 丢失入口信息 |

宿主保留以下需要系统权限的适配工作。

- [工作区授权](../crates/workspace-policy/src/dev_workspace_auth.rs)在启动和工具执行时都要使用。将共享路径校验和目录授权留在宿主的受限端口，即使未激活 `dev-workspace`，Agent 和工具仍要校验目录权限。
- [旧凭据迁移](../apps/host/src/plugins/provider_migration.rs)中直接访问金库的逻辑留在宿主。启动适配器仅向模型解析器开放读取提供方密钥的接口。运行中的插件通过 `ScopedHostApi` 访问自己的凭据。

### 7.6 构建、生成与测试接入

- **Cargo**　根 `Cargo.toml` 纳入新增平台 crate 及 `plugins/*/backend`、`plugins/*/contracts` 中实际含 `Cargo.toml` 的成员。混合语言目录按真实清单列出，避免让 Cargo 读取纯 TS 后端。宿主显式链接原生工厂。独立构建用已发布的版本化 SDK，不能依赖仓外相对路径、主仓的 `workspace = true` 继承或宿主 feature 的隐式启用。
- **pnpm 与 Vite**　`pnpm-workspace.yaml` 保留 Web 和 Desktop，纳入 `packages/*`、`plugins/*/backend`、`plugins/*/ui` 及带 `package.json` 的 `plugins/*/contracts`。更新锁文件、TS 项目引用、Vite 与 Vitest 解析。宿主通过包的公开入口懒加载，`@/` 仅在 Web 内部解析。生产与开发共用 React、Zustand 和 UI SDK 单例，构建工具及 testkit 仅作开发依赖。
- **单向生成**　`make export-ts` 从 Rust 导出平台类型到 `packages/plugin-contracts/src/generated/`，业务类型到 `plugins/<id>/contracts/src/generated/`。Web 内部的 `@/generated/*` 直接解析到平台包。业务类型从各插件公开的 `@agistack/<name>-contracts/generated/*` 导入。`make check-export-ts` 检查导出是否可重复、文件是否过期。[E2E 静态检查](../tests/e2e/lib/static_audit.mjs)核对生成类型及重名冲突。
- **构建上下文**　同步更新 `Cargo.lock`、`pnpm-lock.yaml`、`Makefile`、`Dockerfile` 与 `.github/workflows/ci.yml`。Web 构建阶段先复制包清单与锁文件再安装依赖，并带入插件 UI 和生成类型。Rust 阶段复制所有工作区成员清单和所需源码。最终镜像只带生产二进制、Web 产物和运行所需资源。
- **测试归属**　单元测试与源码相邻，Rust 集成测试放 `backend/tests/`，UI 测试由对应包的 Vitest 发现。显式把插件根下的联合测试接入工作区测试命令。跨插件租户隔离、会话竞态、快照、编译基准和 E2E 留在平台测试集。目录移动后验证测试实际被发现和执行。

---

## 8. 分阶段迁移与验收

Phase 0 建立基线，Phase 1–5 逐步迁移。每次只切换一个插件的一种入口，保留可回退的旧装配版本。同一作用域的同一实例行只能绑定一个生效实现。每次切换先写回归用例，再迁移实现，最后验证停用和重启。

### Phase 0　建立工作区与行为基线

- **前提与交付**　以 `cloud`、`desktop`、`headless`、`acp` 的运行行为为起点，按第 7.6 节接入工作区、类型生成、容器构建和测试发现。先保留所有现有注册入口。
- **验收**　运行 `make export-ts` 和 `make test`，检查连续两次导出结果一致且未遗漏已跟踪或新增的 DTO。录制配置冲突与恢复、插件启停、跨租户拒绝、工作区切换及 Bot 委派场景。用 `cargo metadata` 和前端构建测试验证新增插件无法导入宿主私有模块或兄弟插件实现。
- **回滚**　恢复原工作区成员、锁文件与构建入口。此阶段不变更运行配置和存储。

### Phase 1　拆出契约、工厂与作用域

- **前提与交付**　基线测试能覆盖旧入口后，抽离 ABI、工厂和宿主端口适配。先保留旧导入路径，随后实现四级作用域、五种事件模式和第 3.2 节的补丁事务。
- **验收**　扩展 `make wasm` 覆盖 `core`、`runtime` 和 `plugin-abi`。测试会话遮蔽、跨租户拒绝、卸载清理、v1 无损读取，以及单插件和整份补丁各自的并发冲突。注入激活和写盘失败，重启后核对旧配置、金库和可调用实例。
- **回滚**　接口迁移可切回旧导出。首次写 v2 前保留 v1 原字节和对应金库恢复点。已有 v2 独有行或新写入时，用支持 v2 的版本恢复最近一致状态，禁止让旧加载器覆盖新数据。

### Phase 2　后端 SDK、执行引擎与三个试点

- **前提与交付**　工厂和契约可单独编译后，引入 Rust SDK、过程宏、QuickJS SDK 和 testkit。实现字节码缓存、常驻实例和 `WasmModuleHost`。依次迁移 `observability`、`plan-todo`、`deliverables` 的后端及契约，Web 暂用兼容导出。
- **验收**　分别编译 `in-host` 与无宿主依赖的 wasm32 Guest，以同一观测插件示例验证授权和审计，扩展 `make wasm` 检查默认 Guest SDK。测试计划审批、重启恢复、ACP 回退与过期文件版本拒绝。`make bench` 对同一工具与拦截器连续调用 1,000 次，报告两种 WASM 后端的 P95 和进程 VmRSS。QuickJS 热调用 P95 目标较逐次源码求值下降至少 80%，另测默认 16 MiB 线性内存上限和超限回收。
- **回滚**　逐个恢复旧工厂绑定，撤销新实例与注册项。保留原有路由、持久化键和调用契约，QuickJS 可退回源码执行。

### Phase 3　前端 SDK、实时通道与试点 UI

- **前提与交付**　三个试点可经公开接口访问后，拆出 UI SDK、通用组件与构建预设。加入受限事件流、流式路由、插件投影、`ClientBootGraph`、Import Map、资源票据和作用域插槽。迁移试点 UI，删除对应的宿主业务包装器。
- **验收**　用 Vitest 与真实客户端验证共享 React 单例、JWT 相对分块、样式隔离、插槽错误恢复和停用清理。覆盖越权订阅、流取消、投影重放及 Fork。Web 与桌面复用同一构建，`make ci` 按现有口径检查所有生产 JS 的 gzip 总量低于 `512000` 字节，首屏目标为 150 KB 以内。
- **回滚**　按插件恢复旧 UI 入口，取消新订阅并卸载插槽。旧客户端仍可按三帧协议读取会话，管理事件流的权限保持不变。

### Phase 4　独立构建与签名发布

- **前提与交付**　SDK 和试点可独立构建后，完成第 5.3 节的八个子命令、`.agipkg`、Ed25519 验签与 Git Releases、OCI、npm 的静态索引生成。
- **验收**　在主仓之外构建示例，同一输入连续两次 `plugin pack` 的字节和 SHA-256 必须一致。测试篡改、伪造签名、未受信任发布者和缺失依赖。安装失败时检查旧包、配置与运行实例可用。验证索引生成不执行插件，生产安装无需编译工具链。
- **回滚**　恢复上一版已验证制品和索引，沿用原信任策略。安全模式可跳过外部包激活，保留磁盘安装和用户补丁。

### Phase 5　其余插件与会话动态扩展

内置插件迁移已完成。以下交付与验收中的动态扩展部分单独实施，不能用现有工厂启停测试替代会话级验收。

- **前提与交付**　试点的安装、停用和回滚通过后，先迁移工作区、模型、工具与业务提供方，再迁移 Agent Runtime、Bot 和两个独立桥。保留 Bot 既有授权迁移、任务日志与会话所有权校验。按第 3.6 节接入 `client_slots`、会话级双端插件和受审计的推荐卡片。所有调用方已改用公开接口后，移除临时重导出和旧装配路径。
- **验收**　在 `tests/snapshots` 录制插槽查询、用户批准挂载、渲染异常回传、修订后恢复、推荐与用户批准启用、会话结束清理。覆盖拒绝与超时、私有委派、重启恢复和多目录权限变化。运行全部 Profile 回归、`make lint`、`make ci` 及容器构建，验证 Cloud 仍不注册管理工具插件。
- **回滚**　按依赖逆序撤销本批切换，先关闭动态挂载并释放会话资源，再恢复上一版客户端入口和后端工厂。保留会话日志、工作区授权、Bot 任务与审批记录。
