# DeepSeek Harness 全插件架构调研与 MemStack 架构改进建议

> 调研日期：2026-12-01
> DSH 证据基线：公开仓库 `deepseek-ai/deepseek-harness` `master` @ `841f76d3c5`（2026-11-28，v0.2.3-alpha.3 发布线）；本机安装包 `@deepseek-ai/dsh` `0.2.1-rc.3`，含 306 个 `@deepseek-ai/*` 运行时包。
> MemStack 证据基线：`main` @ `497386eb2`（2026-11-23，PR #50 合并点）；进行中的独立业务包分支 `codex/shared-plugin-runtimes` @ `7b041d825`（PR #51，2026-12-01，162 个提交、3,992 个文件变更、`+231,532 / -508,032`）。
> 方法：阅读 DSH 架构文档、包 README、Cordis 与关键包源码、示例 profile；阅读 MemStack V2 内核、Profile、契约、运行时源码与 PR #51 架构文档；对公开数字做本地复算。未调用模型 API，未运行 DSH 或 MemStack 的全量测试。DSH 为本地优先的 TypeScript 单进程产品，MemStack 为多租户云平台，两者的安全与部署前提不同，本文所有建议都按这个差异做了裁剪。

---

## 0. 执行摘要

1. **DSH 的“全插件”是运行时组合命题，不是分发与隔离命题。** 它把模型适配器、工具、会话日志、Agent 循环、甚至设置页都做成同位运行的 Cordis 插件，用 profile、bundle、patch 在启动时组合；插件通过 npm/pnpm 分发，宿主代码在进程内可信执行，没有签名、租户隔离或数据平面概念。它真正值得借鉴的是“组合边界清晰、扩展点可替换、开发反馈快”。
2. **MemStack 的“全插件”是两层命题。** 第一层是 V2 组合边界：391 个模块（其中 277 个 Python 模块）全部经 manifest、contract、digest、generation 进入运行时；第二层是 PR #51 的所有权与分发边界：六个签名业务包、最小宿主、页面 SDK、OCI/WASM/设备执行、项目级安装/升级/回退。两层都已成形，但**第二层尚未合并、尚未切流**。
3. **两者最本质的差距不在协议强度，而在“作者与运维体验”和“失败语义分级”。** 本机一个真实配置的 DSH web profile 只有 7 个 bundle + 1 个 patch 文件（shipped 模板更小），`dsh-base` 96 行、`dsh-web-app` 116 行配置；MemStack 的默认 profile 是 4,252 行、283 个条目，另有 295 个生产目标条目。DSH 允许可选插件启动失败后继续运行、配置热更新不回滚全树；MemStack 的候选代是全有或全无，缺一个 provider 就 NACK 整个目标。前者更适合插件市场与独立升级，后者更适合强一致发布。
4. **最值得 DSH 借鉴的五件事：** 组合源文件与编译产物分离；required/optional 分级失败与配置热更新；能力接缝（seam）清单与生成式开发目录；声明式 Agent preset 与类型化生命周期事件；包级版本兼容与豁免流程。它们都不要求放弃 MemStack 的签名、租户和代际内核。
5. **最不应该照搬的三件事：** “无特权内核”的安全模型；npm/in-process 的第三方插件分发；把 277 个模块拆成 277 个包。MemStack 的签名包、WASM/OCI/iframe 隔离、租户作用域、原子代际、发布回执和审计是差异化优势，不能为了“像 DSH”而削掉。
6. **对当前“277 个 Python 模块物理拆包”的直接建议：** 拆包单位应是“所有权与发布节奏”，不是文件数量。先把六个业务包和宿主内核的边界、公开服务/事件/工具/页面契约、导入禁区和验收标准定死，再逐包搬迁；“把文件搬出 `src/`”本身不会降低耦合，反而可能得到一个分布式单体。
7. **建议的优先级：** P0 做组合源文件/CLI、分级失败与配置热更、生成式开发者目录、拆包判据与导入门禁；P1 做 Agent 扩展面与声明式 preset、UI 双轨与类型化页面 SDK、类型化命令契约、版本兼容与豁免流程；P2 做应用 surface 组合与治理门禁体系。
8. **判断：** MemStack 不需要推翻现有 V2 架构。需要的是在 V2 之上补一层“像 DSH 一样好用”的组合与作者层，并把“全有或全无”收紧为“核心必达、可选可降级”的发布语义。

---

## 1. 调研范围、术语与口径

### 1.1 两个项目都在说“全插件”，但说的不是同一件事

| 维度 | DeepSeek Harness | MemStack 当前方案 |
| --- | --- | --- |
| 运行形态 | 本地优先、单用户、Node 单进程/多进程宿主 | 多租户云平台 + Web/Desktop/Rust/Sidecar |
| “插件”指什么 | 一个 Cordis 插件对象（`name`/`inject`/`Config`/`apply`） | 一个 V2 模块（manifest + contract + digest + apply） |
| 组合单位 | profile → bundle patch 层 → 用户 patch | bundle → profile → tenant → project → session 层 |
| 分发单位 | npm 包 / bundle 包 | 签名 `.mspkg`、OCI worker、WASM、页面资源 |
| 信任模型 | 进程内可信，安装需审批，无签名/租户隔离 | 内置/签名/租户批准/不可信四级，WASM/OCI/iframe 隔离 |
| 生命周期 | Cordis Fiber：等待依赖、热重载、逐插件 dispose | V2 Fiber/Generation：完整候选 staging、原子切换、代际租约 |
| 扩展面 | service + typed events + slots + tools registry | V2 services/events/routes + Agent hooks + renderer contributions |

**术语对齐（后文统一按此使用）：**

| DSH 术语 | 最接近的 MemStack 术语 | 差异 |
| --- | --- | --- |
| plugin（Cordis row） | module（V2 module） | DSH 的 plugin 是运行时装载单元；MemStack 的 module 是契约化装载单元 |
| bundle（patch layer） | package/bundle（签名发布单元）+ profile 层 | 同名不同义：DSH bundle 是配置层，MemStack bundle 是发布/安装单元 |
| profile | profile + target hosts | DSH profile 是 bundle 列表 + patch；MemStack profile 是展开后的条目快照 |
| service | service | 都是能力接口，但 DSH 靠 `inject` 等待，MemStack 靠预检 + 拓扑排序 |
| seam | contract + provider/consumer | DSH 显式区分三角色；MemStack 在契约里声明 provide/require |
| preset | 尚无等价物（builtin agent 为代码定义） | DSH 每会话可选声明式组合 |
| client plugin | renderer feature/contribution | DSH 是进程内 React 插件；MemStack 以签名 iframe 页面为主 |
| market index | marketplace catalog | DSH 只读索引 + 安装参数；MemStack 有签名、权限、回执、回退 |

### 1.2 调研边界

- DSH 的公开文档与源码是主要证据；本机安装包用于核对“真实发布物”而非只看文档。
- MemStack 的数字优先本地复算；少量来自上一轮插件化审计的数字会明确标注“上轮口径”。
- 本文不评价具体业务功能，不把 DSH 的产品取舍当作 MemStack 的产品需求。
- 本文的“建议”不是已实现事实；凡涉及新 API/新格式的地方都明确写为建议。

### 1.3 关键数字

**DSH（公开仓库 `master` @ `841f76d3c5`）：**

- 419 个 `packages/<group>/<pkg>/package.json`，6 个 `apps/*`，8,486 个 TS/TSX 文件，2,746 个 `*.spec.ts`/`*.test.ts`，933 个 docs Markdown。
- 本机运行时安装 306 个 `@deepseek-ai/*` 包；`dsh-base` 组合补丁 96 个条目，`dsh-web-app` 组合补丁 116 个条目（其中 23 个显式 disabled），Web bundle 另附 4 个 preset 补丁文件。
- 公开仓库 289k stars、MIT；版本线已到 `0.2.3-alpha.3`，API 明确标注 pre-stable。

**MemStack（`main` @ `497386eb2`）：**

- 6 个 V2 manifest，共 391 个模块：Python 277、desktop-renderer 100、rust-server 5、desktop-sidecar 4、web 5。
- 默认 profile 283 个条目、4,252 行；生产目标 profile 295 个条目。
- 68 个 `builtin_*_http_routes.py` 路由模块，约 104 条 `RouteDefinitionV2`；启动时 71 个必需路由行 ID 缺失即失败。
- 核心 Agent `processor.py` 5,904 行；`react_agent.py` 764 行。
- PR #51：162 个提交、3,992 个文件、`+231,532 / -508,032`，六个业务包 + 适配器 + 最小宿主 `src/host`（上轮口径 68 个文件）。

---

## 2. DeepSeek Harness 架构解剖

### 2.1 一句话概括

DSH 是一个建立在 Cordis 插件框架上的 Agent harness：**没有需要打补丁的特权内核，所有产品能力都是挂在共享 Context 上的插件，通过 profile 在启动时组合**。模型适配器、工具注册表、会话日志、Agent 循环、设置页、Web 应用本身都是插件；新增能力的方式是“在别的插件旁边再挂一个插件”，而不是改主循环。

> 原文：`There is no privileged core to patch: you extend dsh by mounting a plugin beside the others, and registrations are effects that unwind when their plugin unloads.`（`docs/architecture.md`）

这个选择带来三个直接后果：

1. **组合是运行时的第一等公民。** 同一份代码可以在 `web`、`headless`、`sdk`、`acp` 等不同 profile 中以不同方式组合。
2. **扩展点是服务与事件，不是内部函数。** 新行为必须找到已文档化的扩展点；改 Agent 循环本身需要更新架构文档。
3. **生命周期必须可逆。** 每个注册都返回 disposer；卸载、重载、失败回滚都按注册的逆序释放。

### 2.2 组合模型：profile、bundle、patch

DSH 的启动组合非常轻：

- **profile** 是 `$DSH_HOME/profiles/<name>` 下的一个目录，核心只有 `package.json` 里的 `dsh.profile.bundles`（有序 bundle 列表）和 `cordis.patch.yml`（用户自己的 patch 层）。
- **bundle** 是一个 npm 包，`package.json` 里的 `dsh.bundle.patch` 指向一个或多个 YAML 补丁文件；补丁按顺序叠加。
- **patch** 是按 `id` 定位的配置覆盖、`insert` 新行、`disabled` 开关；一个 patch 命中已存在的行时，**整段替换该行的 `config`**，不做深合并（这是它明确记录的已知限制）。
- 层顺序：空根 → 按声明顺序的 bundle 补丁 → profile 自己的 patch → home 级 patch → 命令行 `--patch`。

实例（本机 `web` profile 的 `package.json`）：

```json
{
  "dsh": {
    "profile": {
      "bundles": [
        "@deepseek-ai/dsh-base",
        "@deepseek-ai/dsh-web-app",
        "...第三方插件..."
      ],
      "patchReload": "live"
    }
  }
}
```

对比 MemStack：默认 profile 是 283 个完整条目、4,252 行，每个条目都展开 `plugin_ref`、`module_ref`、`parent_entry_id`、`config`、`inject`、`isolate`、`scope`、`permissions`、`quotas`、`restart_policy`。它不是不能工作，而是**人很难把它当作“组合”来读**；任何组合变化都表现为大段 YAML 变更，作者需要理解生成器和 digest，而不是只写“我要这层能力”。

DSH 为这个组合层配了三个开发工具，值得直接对标：

- `dsh --dump-config`：打印实际生效的条目树，按来源文件分组，未命中的 patch 会报告。
- `dsh --dump-config-schema`：导入组合树中每个插件的 `Config` schema，生成 JSON Schema 2020-12，能看到可配置字段与默认值。
- HMR：`dsh-hmr` 监视 profile manifest 和 patch 文件，统一串行重载；基础 bundle 默认只开配置热更（`root: []`），模块源码热更需要显式开 `root: ["."]`。

### 2.3 运行时内核：Context、Service、Fiber、Effect

DSH 的运行时是 Cordis，关键概念只有五个：

- **Context**：服务的容器。一个服务声明稳定的 `ctx.<key>`，例如 `ctx.tools`、`ctx.llm`、`ctx.sessions`。
- **Service**：能力接口。插件通过 `inject` 声明依赖的服务名；依赖未就绪时，Fiber 停在 `PENDING`，服务出现后自动激活。**加载顺序由服务可用性表达，而不是手写启动序列。**
- **Fiber**：一个插件的一次运行实例，状态为 `PENDING → LOADING → ACTIVE → UNLOADING → DISPOSED`，失败进入 `FAILED`。
- **Effect**：所有注册都是可逆副作用。`ctx.effect()` 返回 disposer，`ctx.on()`、`ctx.provide()` 等自动注册 disposer；卸载时按逆序释放。
- **Isolate / Intercept**：`isolate` 给一组 provider 和 consumer 一个独立的服务选择域；`intercept` 允许在 Context 链上覆盖服务配置。Agent preset 用 `isolate` 把 plan mode 等能力限制在某个组合内。

这套机制与 MemStack V2 的 `_ProviderStore`、`_EventBusV2`、`_EffectStack`、`ContextV2.isolate()/intercept()` 非常接近——MemStack 事实上已经实现了一个 Python 版的 Cordis 语义。真正的差异在**失败策略和重载粒度**，而不是服务模型本身。

### 2.4 事件模型：五种分派模式 + 三类事件域

DSH 把事件分为三个域：

- **Session events**：持久化到会话日志的耐久事实，例如 `turn/start`、`tool/result`；必须可重放。
- **Agent events**（`agent/*`）：携带活 Agent 的运行时协调事件，例如 inbox、step、status、request、continuation；不需要持久化。
- **Capability events**：能力接缝上的策略与适配事件，例如 `fs/*`、`tools/*`、`telemetry/*`；让策略插件在不导入循环的情况下挂到接缝上。

事件分派模式是公开契约的一部分：

| 模式 | 是否 await | 顺序 | 返回值 | 典型用途 |
| --- | --- | --- | --- | --- |
| `emit` | 否 | 注册顺序 | 无 | 观察、广播 |
| `waterfall` | 否 | 注册顺序，`next()` 委托 | 有 | 中间件、请求改写、策略否决 |
| `parallel` | 是 | 并行 | 无 | 独立副作用 |
| `serial` | 是 | 注册顺序 | 有 | 有序终态检查 |
| `bail` | 否 | 注册顺序，首个 bail 停止 | 有 | 单决策短路 |

MemStack V2 的 `EventModeV2` 目前只有 `emit`、`serial`、`bail`、`waterfall`，缺 `parallel`；事件契约里已有 `mode` 与 payload/result schema，但缺一个像 DSH 这样的生成式 producer/consumer 矩阵，也没有把“事件分域 + 何时必须持久化”写成作者可查的文档。补 `parallel` 不是难事，难的是把分域和持久化纪律固化成契约。

DSH 还用生成式文档把事件矩阵固定下来：`docs/event-producer-consumer.md` 逐事件列出 mode、声明位置、dispatcher、listeners；`agent/pre-step` 一个瀑布就有约 20 个监听者。这种“事件矩阵”是防止插件系统退化成隐式调用网的关键治理工具。

### 2.5 能力接缝：Definition / Provider / Consumer

DSH 用 **capability seam** 描述一个可替换能力，并强制三角色：

- **Service Definition**：拥有 `ctx.<key>` 和词汇类型的服务定义（抽象类或具体 registry，不是 TypeScript interface）。
- **Service Provider**：实现定义，例如 `bash-local`、`bash-sandbox`、`subprocess-ssh`。
- **Consumer**：注入服务并使用它，例如 `tool-bash`、`tool-terminal`、`lsp-stdio`。

典型例子：`ctx.fs` 的定义在 `fs`，provider 有 `fs-local`/`fs-sandbox`/`fs-ssh`，consumer 是 `tool-fs`；把 provider 换成远端沙箱，Bash、PTY、LSP 会一起移动，不需要给每个 consumer 做分支。`ctx.subagents` 也一样，provider 可以是进程内子 Agent、ACP、Codex、Claude Code 或 DSH SDK。

DSH 的生成式 `docs/capability-seams.md` 列出 100 多个 `ctx.*` 服务、每个服务的 owner、已知实现、直接 consumer 和配套插件。这让“谁能替换谁、换 provider 会影响谁”成为可查询的事实，而不是架构师脑子里的图。

MemStack 的 V2 契约已经声明 `services.provides` / `services.requires`，也有生成的服务依赖图 `shared/graphs/plugin-service-dependencies.v2.json`，但缺少三样东西：

1. 人类可读的 seam 目录（definition / provider / consumer 三角色）；
2. “禁止跨模块直接 import，只能走 service/event”的导入门禁；
3. provider 替换矩阵与替换验收（换一个 provider 需要跑哪些 consumer 测试）。

### 2.6 Agent 运行时：循环是插件，扩展点是事件

DSH 的 Agent 运行时拆得很细：

- `dsh-agent`：Agent handle、live registry、`agent/*` 事件、process-local initiator scope。
- `dsh-agent-loop`：默认驱动，负责 turn/step、模型请求、流式响应、工具执行、持久化历史；它本身是插件，不是内核。
- `dsh-session`：append-only `SessionEvent` 日志；`deriveMessages()` 从日志投影模型历史。
- `dsh-system-prompt`：prompt section 与 tool schema 组装。
- `dsh-tools`：工具注册表 + 执行管线；`defineTool()` 声明类型、参数 schema、输出、并行安全、超时、UI 呈现。
- `dsh-session-projection`：注册 fold unit，从已提交事件折叠出客户端视图。
- `dsh-compaction`：压缩接缝，基础后端 + 工具结果裁剪 + 图片卸载。
- `dsh-subagent`：子 Agent 接缝，provider 可选进程内 spawn/fork、ACP、Codex、Claude Code、DSH SDK。
- `dsh-agent-preset-registry`：声明式 preset，每个 preset 是一行普通 Cordis YAML，`config.plugins` 里是子插件行；会话可以选择 preset，已有 Agent 保持创建时的组合。

DSH 对 Agent 扩展有一条硬规则：**“Plugins, not loop changes”**。新行为必须挂到已文档化的扩展点；改 `agent-loop` 本身需要更新 `docs/architecture.md`。这条规则配合“Model-visible ⟺ logged”（任何进入模型请求的内容必须能从会话日志重建），把 Agent 的可解释性和可重放性变成了架构约束，而不是事后补丁。

MemStack 的 Agent 能力已经插件化（53 个 `agent/*` V2 模块），但核心 `processor.py` 仍有 5,904 行，很多能力仍以“改 processor”的方式实现；内建 Agent（sisyphus、workspace-planner 等）是代码常量，不是声明式组合；外部 Hook 只有 `session_start`、`before_request`、`after_tool_execute` 三个点，缺少 `agent/pre-step`、`agent/request`、`tools/pre-execute`、`tools/post-execute`、`agent/turn-stopping` 这类细粒度契约。这是“拆包但没拆耦合”的典型风险。

### 2.7 UI 与 Host：进程内 React 插件 + 类型化 Remote

DSH 的 Web 客户端也是插件树：

- `packages/client/ui-*` 是普通 React 组件插件，声明 `dsh.client`，通过 Slot 或 Component Factory 注册。
- `dsh-client-ui-renderer` 在 client 插件 roster 稳定后挂载 React 根；业务插件只接收 typed props 和 observable sources，不在组件里自己接订阅。
- `dsh-client-modules` 扫描 `dsh.client` 生成 `__DSH_BOOT__` 入口图，按需加载插件 bundle；`dsh-client-hmr` 支持客户端热更新。
- Host 侧服务用 `@Remote` / `@RemoteScope` 声明可远程调用的方法，Typert 生成 Host 类型与 Client 声明；`api-gateway` 把生成的 Remote 描述符绑定到活的 Cordis service。
- 安全边界在 Host：浏览器只拿到生成的调用面，不直接拿 Node 能力。

MemStack 的 renderer 走的是另一条路：签名页面在 iframe 中运行，通过 `MessageChannel` 与宿主通信，宿主校验 nonce、来源窗口和操作 ID；`anchored_slots` 允许一个签名页面嵌入另一个签名页面。这条路在**第三方隔离**上更强，但开发体验更重：页面 SDK 需要处理构建、别名、能力通道、类型生成；PR #51 曾因 `@memstack/plugin-sdk/page` 解析问题导致 Web 检查失败，虽已修复，但这说明该链路的稳定性仍是作者体验的薄弱点。

可借鉴的不是“把 iframe 换成进程内”，而是 DSH 的**类型化 Slot/Factory 契约**和**本地开发反馈环**：可信内置页面可以走类型化进程内槽位；外部签名页面继续走 iframe。两层共用同一套 slot 名、命令 schema 和生成类型，而不是两套世界观。

### 2.8 分发、版本与治理

DSH 的分发是 npm/pnpm：

- `dsh plugin --profile <name> <pnpm args>` 把包操作转发到 profile 目录里的 pnpm。
- `plugin-manager` 提供启用/禁用 bundle、安装/卸载外部 bundle、列出当前 profile 的插件行；Web 侧边栏和 Agent 工具共用同一服务。
- 安装前检查 `engines.dsh` 或 DSH peer 依赖范围；不兼容的插件在 pnpm 执行前就被拒绝，或在启动时被 deny。
- 兼容性豁免写在 profile 自己的 `compatibility.json`：精确的 `package-name@version` 映射到精确的 DSH runtime 版本；需要 `acceptRisk: true` 的显式风险确认；插件升级或 DSH 升级不会继承豁免；可以撤销。
- `plugin-market` 读取用户配置的索引，给每个条目标注安装状态、DSH 兼容性、安装参数；安装仍走 `plugin-manager`。
- 文档治理：包 README 有统一 frontmatter、Model Experience、Known Limitations and Deferred Work；`doc-sync`、`verify-translation-pairing`、`verify-package-readme-*` 等门禁检查结构；`docs/config-catalog.md`、`capability-seams.md`、`event-producer-consumer.md`、`module-graph.md` 都是生成的。
- 工程规则：每条可脚本检查的规则都要配 gate；规则有稳定 ID；旧违规进 baseline，baseline 只能缩小。

MemStack 的分发与信任比 DSH 强得多（签名、权限、项目安装、回执、回退、审计、WASM/OCI/iframe 隔离），但**开发者体验与兼容性工作流**明显更重：

- 没有 `--dump-config` 等价物，没有“这个条目来自哪一层、被哪层覆盖”的一键解释；
- 没有 config-only 热更新，任何配置变化都走完整候选代；
- 没有精确版本豁免与撤销流程（只有包级 ABI 范围与发布者撤销）；
- 没有面向作者的生成式目录（服务、事件、配置 schema、目标、信任、ABI 的人类可读版本）；
- 包 README 没有统一的“已知限制/未完成项”契约。

### 2.9 DSH 的边界与代价

必须明确 DSH 不适合直接照搬的地方：

- **进程内可信执行**：第三方 Host 插件在进程内运行，文档明确说兼容性检查“不是对恶意包代码的沙箱”。MemStack 的多租户云不能采用这个模型。
- **npm/pnpm 分发**：没有签名、没有项目级安装审批、没有数据平面回执、没有租户隔离；MemStack 的 `.mspkg`/OCI/WASM 是必要的。
- **本地优先/单用户**：没有 tenant/project/session 作用域树、没有跨副本发布、没有 per-target ACK/NACK。
- **pre-stable**：公开 API 明确可能变化；不能把 DSH 的当前接口当作长期标准。
- **Node 内部依赖**：profile 的 runtime resolution 依赖 Node ESM/CommonJS 解析器内部行为；MemStack 的 Python/Rust 多目标不能照抄。
- **包数量与启动复杂度**：419 个包、306 个运行时包、复杂 required 列表；MemStack 不应该复制这种碎片度。

---

## 3. MemStack 当前全插件方案

### 3.1 两层结构

MemStack 现在的“全插件”要分两层看，进展不在同一阶段：

| 层次 | 含义 | 当前状态 |
| --- | --- | --- |
| 组合边界插件化 | 所有业务能力经 V2 manifest/contract/digest/generation 进入运行时；V1 生产路径退役 | `main` 已完成，生产可用 |
| 所有权/分发插件化 | 业务代码进入独立签名包，按项目安装、独立升级/回退，宿主只留最小内核 | PR #51 主体完成，未合并、未切流 |

这个两层判断与 PR #51 的架构文档一致：`main` 的 277 个 Python 模块仍在 `src/` 内以 builtin 模块身份进入 V2 图；第二阶段才把业务代码、页面、命令、迁移、测试一起搬进独立发布单元。

### 3.2 V2 内核的关键机制

**契约与生成物：**

- `config/plugin-manifests-v2/*.v2.json` 声明模块、entrypoint、artifact digest、targets、contract（provide/require services、emits/handles events、config schema、contract_digest）。
- `config/plugin-profiles/memstack-default.v2.yaml` 是默认有序组合；`shared/catalogs/plugin-module-catalog.v2.json`、`shared/graphs/plugin-service-dependencies.v2.json`、`shared/graphs/plugin-events.v2.json` 是生成物。
- `scripts/generate_plugin_protocol_v2.py` 生成 Python/Rust/TS 协议面；`make plugin-v2-contract-gate` 检查缺声明、陈旧生成物、digest 漂移、未声明服务/事件、目标目录缺口。

**加载与代际：**

- `LoaderV2.stage()` 先对目标条目做 `preflight_entries_v2()`（config schema、inject 别名、provider 冲突），再 `entry_order_v2()` 做依赖拓扑排序，最后逐个 `FiberV2.start()`。
- 任何 enabled 条目失败、任何 required service 缺失（`missing_inject_provider` / `service_version_mismatch`）、任何 provider 冲突，都会让整个候选代失败；`reconciler` 保留 last-good，NACK 整个目标。
- `process-boundary` 条目变化时拒绝热更新；HTTP/Agent turn/WebSocket/后台 operation 持有不可变代际租约，一个 operation 不跨代。
- 发布回执分 `reconciling / ready / degraded`，各目标独立 ACK/NACK；控制面不会静默全局回滚。

**作用域与组合：**

- `root → tenant → project → session` 持久作用域树；`OperationContextV2` 在边界上固定代际。
- `layer_composer` 按 `Bundle → Profile → tenant → project → session` 叠加；重复条目必须显式 `replace`/`disable`。
- `ContextV2` 提供 provide/require、event bus、effect stack、isolate/intercept，并在非 privileged 模式下强制“未声明的 provide 不允许”。

**Agent 与 UI：**

- 53 个 `agent/*` 模块覆盖循环、prompt、工具、Skill、SubAgent、Hook、会话、恢复、记忆生命周期等；Agent hook 分发已经走到 pinned generation 的 dispatcher。
- Web/Desktop renderer 的 `App.tsx` 只保留认证/错误/代际宿主骨架；业务路由、导航、设置页来自 renderer contributions。
- 生产目标 profile 295 个条目；Web 60 个、Desktop 100 个 renderer feature 实例（上轮口径）。

### 3.3 第二阶段的独立包

PR #51 已经落地的东西（按分支文档与文件核对）：

- 六个业务包：`memstack-agent`、`memstack-knowledge`、`memstack-workspace`、`memstack-automation`、`memstack-environments`、`memstack-billing`；适配器包括 channels/feishu、models/openai|deepseek|cohere。
- 最小宿主 `src/host`：identity / packages / runtime / operations / transport；`Dockerfile.kernel` 不复制业务包源码。
- 签名清单成为准入单元：`contributions.schema.json` 声明工具/命令/页面/Skill/SubAgent/事件/scope/config，命令带 `kind`、`scope`、输入输出 schema、`host_capabilities`。
- 页面 SDK：`@memstack/plugin-sdk/page`，iframe 中运行，`connect-src 'none'`，通过 MessagePort 调宿主。
- 云端复杂业务走签名 `mcp.stdio` OCI worker（只读根、非 root、无外网、资源上限）；设备侧走签名 WASM/设备工具 + 逐次在线授权。
- 独立数据库模式、CLI（`memstack packages`/`memstack plugin`）、OCI 发布、npm 分发、Host ABI `2.1.0`、16 并发页面/guest 命令、64 KiB 负载上限。
- 单包升级/回退已有可执行验证（Agent、Automation、Environments、Knowledge、Workspace、Billing 各有集成测试）。

当前未完成/未验证（分支文档自述）：

- Agent 的聊天传输、模型连接、内建工具、既有 SubAgent 模板、会话注册表、并发控制、调度仍由完整运行时装配；
- Knowledge 的图存储、索引更新、检索管线；Workspace Core 的事务/成员权限；Automation 的外部事件、Webhook、幂等/重放；Environments 的基础设施权限；
- 旧全量部署与 Rust Gateway 仍保留部分业务端点；生产切流未执行；Windows/Linux 原生验收未完成；
- PR #51 未合并，检查仍有未完成项；3,992 文件的 review/回归范围本身是风险。

### 3.4 MemStack 相对 DSH 的强项

这些不是“也要补”的项，而是应该保留并作为架构约束的差异化能力：

1. **签名与信任分级**：`.mspkg` Ed25519、OCI 摘要、WASM 沙箱、iframe 源窗口校验、设备授权代次；DSH 没有等价物。
2. **多租户作用域**：root/tenant/project/session 与非特权的 `ContextV2` 声明校验；DSH 是单用户本地。
3. **跨语言目标平面**：Python / Rust server / desktop-sidecar / web / desktop-renderer 五个目标，各自有 catalog 与 NACK 语义；DSH 基本是 Node 单语言。
4. **原子代际与回执**：完整候选 staging、last-good、按目标 ACK/NACK、`reconciling/ready/degraded`；DSH 是逐插件 Fiber 重载，没有跨目标发布语义。
5. **审计与精确模型输入**：append-only 审计、`model_request_prepared/settled` 快照、可回读的模型输入；DSH 的“model-visible ⟺ logged”是同类思想，但 MemStack 的 provider 请求快照更细。
6. **发布市场与生命周期**：签名 V2 + Codex 风格包共存、OAuth/PKCE、Hooks、MCP App、缓存回收、安装任务、失败保留、回退；DSH 的 market 只是索引 + 安装参数。

### 3.5 MemStack 相对 DSH 的主要差距

按影响排序：

1. **组合作者体验**：4,252 行 profile、283 个条目、展开的 inject/isolate/scope/permissions；没有 dump/diff/plan/schema 工具；新增能力需要同时改 manifest、profile、生成物、测试。
2. **失败语义**：全有或全无；一个可选插件配置错误可以让整个目标 NACK；没有 required core + optional entry 的分级。
3. **配置热更新**：任何配置变化都走完整候选代；没有 config-only 快速路径；运维改一个开关的成本过高。
4. **能力接缝纪律**：有 service 依赖图，但没有 definition/provider/consumer 目录、没有导入门禁、没有 provider 替换矩阵。
5. **Agent 扩展面**：processor 5,904 行；内建 Agent 是代码常量；内部事件/hook 点少；业务模块容易再次 import processor 内部。
6. **UI 插件体验**：iframe 隔离强但 SDK 重；页面 SDK 构建/别名解析曾失败，稳定性仍是风险；缺少进程内可信槽位的类型化替代。
7. **版本兼容工作流**：只有 ABI 范围 + 发布者撤销；没有精确版本豁免、风险确认、撤销、市场兼容性标注。
8. **生成式开发者目录**：有协议 JSON 图，但没有人类可读的模块/服务/事件/配置目录与作者指南；包 README 没有统一契约。
9. **包粒度**：277 个 Python 模块如果一对一拆包，会得到 277 个发布单元；DSH 的 419 个包是长期演进 + 大量 util/experimental 的结果，不是拆包目标。

---

## 4. 对比矩阵

| 维度 | DeepSeek Harness | MemStack 当前 | 判断 |
| --- | --- | --- | --- |
| 组合单位 | profile + bundle patch + 用户 patch | bundle → profile → tenant/project/session | MemStack 层更丰富，DSH 更易读 |
| 运行时装载 | Cordis Fiber，`inject` 等待服务 | V2 Fiber，预检 + 拓扑排序 + 原子代 | DSH 更动态，MemStack 更确定 |
| 依赖缺失 | PENDING 等待；required 才失败 | 缺失 provider 直接失败整个候选代 | DSH 的分级值得借鉴 |
| 失败策略 | optional 警告继续；required 停止；HMR 保留兄弟 | 任一 enabled 失败 NACK 整个目标 | MemStack 需要 required/optional |
| 热更新 | 配置热更默认；模块热更 opt-in | 完整候选代；process-boundary 拒绝热更 | MemStack 缺 config-only 快路径 |
| 服务模型 | service + inject + isolate/intercept | ContextV2 + provide/require + isolate/intercept | 语义接近，MemStack 缺目录/门禁 |
| 事件 | 5 种模式，session/agent/capability 三域 | 4 种模式，契约含 payload/result schema | 接近；补 parallel 与分域纪律 |
| Agent 扩展 | 插件 + 事件瀑布；循环是插件 | 53 个 agent 模块，但 processor 仍大 | 需要“plugins not loop changes” |
| Agent 组合 | 声明式 preset，行级可 patch | builtin agent 代码常量；session overlay | 需要声明式 preset |
| UI 扩展 | 进程内 React slot/factory + typed props | 签名 iframe 页面 + anchored slots | 各有优劣；建议双轨 |
| 信任/隔离 | 进程内可信；无签名/租户 | 签名/WASM/OCI/iframe/租户 | MemStack 明显更强，保留 |
| 分发 | npm/pnpm + market index | `.mspkg`/OCI/npm + marketplace v3 | MemStack 更强，保留 |
| 版本兼容 | engines/peer + 精确豁免/撤销 | ABI 范围 + 回退/发布者撤销 | 需要补豁免与市场标注 |
| 文档/治理 | 生成式目录 + 规则门禁 + README 契约 | 协议生成物 + contract gate + 16 CI 分片 | 需要作者向目录与门禁 |
| 多目标 | Node 为主 | 5 个数据平面 + 独立 ACK | MemStack 更强，保留 |
| 运行时语言 | TypeScript/Node | Python/Rust/TS | 不可直接移植，移植模式 |

---

## 5. 架构改进建议

### 5.0 五条设计原则

1. **两个边界继续分开。** 组合边界（V2 module/contract/generation）与所有权边界（签名包/安装/升级/回退）不要合并成一个“插件”概念；DSH 的教训正是“运行时插件”不等于“可信分发单元”。
2. **内核保持小而硬。** 认证、租户/项目授权、Alembic、vault、沙箱/进程边界、Loader/代际租约、发布回执、审计留在内核；DSH 的“无特权内核”只适用于本地可信场景。
3. **seam 优先于文件搬迁。** 拆包前先定义公开服务/事件/工具/命令/页面契约；跨包只允许走契约，不允许 `src.*` 深导入。
4. **作者体验是产品能力。** 组合源文件、dump/diff/plan、schema、模板、生成目录、错误诊断，和协议本身一样重要；否则“全插件”只有架构师能维护。
5. **生成物优先。** 协议、目录、图、文档、类型都尽量从声明生成；手写清单只作为输入，不作为事实源。

### 5.1 P0：先做四件事（0–6 周，可与物理拆包并行）

#### P0-1 组合源文件与编译产物分离

**问题**：283 个条目、4,252 行的 `memstack-default.v2.yaml` 是“编译后的组合”，不是“人写的组合”。任何新增能力都要同时改 manifest、profile、生成物；review 看到的是大段 YAML。

**借鉴 DSH**：profile 只写有序 bundle 列表 + 按 id 的 patch；`--dump-config` / `--dump-config-schema` 让人看到生效结果。

**建议**：

- 新增 `config/plugin-sources/`：每个 bundle 一个短 YAML，条目只写 `id`、`module`、`config`、`inject`、`isolate`、`scope`、`permissions`、`restart_policy` 和可选的 `replace/disable`；默认值由模块契约提供，不重复展开。
- 写一个编译器（可复用 `compose_profile_v2`）把“bundle 源 + profile 源 + tenant/project/session overlay”编译成现有 `ProfileSnapshotV2`、bootstrap JSON 和 target profile；现有 4,252 行 YAML 降级为生成产物，不再手改。
- 增加 CLI：`memstack plugins plan`（会生成哪些条目、来自哪层、digest 变化）、`diff`（相对当前生效代）、`dump-config`（按来源分组）、`dump-config-schema`（配置 JSON Schema + 默认值）、`validate`（preflight 无副作用）。
- 保留 `--check` 幂等门禁，生成物与源不一致即失败。

**验收**：

- 新增一个模块只需改一个 <20 行的源文件 + manifest；生成物由命令产生，`--check` 通过。
- 任意组合变化都能用 `plan/diff` 解释“改了哪个条目、来自哪层、影响哪个 target”。
- 现有 profile 的 digest/行为不变；切换期间双读校验。

**风险**：生成器复杂度、digest 兼容；先用“源 → 现有快照”的单向编译，不做双向编辑。

#### P0-2 required/optional 分级失败 + config-only 热更新

**问题**：`preflight_entries_v2` + `entry_dependencies_v2` 对缺失 provider 直接硬失败；任何 enabled 条目失败都 NACK 整个目标；配置变化也走完整代。对独立包市场来说，一个可选插件不应拖垮整个宿主。

**借鉴 DSH**：

- 启动矩阵：optional 条目失败警告并继续；required 条目失败停止启动；配置 HMR 保留成功兄弟，不回滚全树。
- `dsh-hmr` 默认只做配置热更；模块源码热更 opt-in。
- 全局 required 列表只覆盖核心（agent-loop、webserver、web-runtime、modules、connection 等）。

**建议**：

- 给 `ProfileEntryV2` 增加 `failure_policy: required | optional`（默认 `required`，保持现有语义），给每个 target 增加 `required_entry_ids` 核心 roster。
- 可选条目失败时，候选代可以发布为 `degraded`：记录失败条目、原因、最后一次成功版本；required 失败仍整体 NACK。`degraded` 必须出现在 readiness/审计/UI，不允许静默。
- 给配置 schema 增加 `volatile: true` 字段（或 `x-memstack-volatile`）：这类字段变更走 config-only apply，在代际锁内校验并更新当前代的配置快照，不重启 Fiber；在途请求继续使用旧快照，新边界使用新快照。
- 代码/制品/服务图变化仍走完整代；config-only 与 generation-swap 两条路径在 API 和审计上明确区分。

**验收**：

- 一个 optional 第三方包配置错误时，宿主仍 `ready/degraded`，核心路由/Agent 可用；required 缺失仍原子 NACK。
- 开关一个 `volatile` 配置项 p95 < 2s，且在途 turn 不中断、不混用配置。
- `degraded` 状态可查询、可审计、可一键回到 last-good。

**风险**：多租户下“degraded”可能掩盖安全问题；建议默认 `required`，只对显式声明的业务可选条目开放，信任敏感条目永远 required。

#### P0-3 生成式开发者目录 + 包 README 契约

**问题**：有 `shared/graphs/*.json`，但没有人类可读的模块/服务/事件/配置目录；作者要读生成器和 68 个路由模块才知道怎么接；包 README 没有统一“已知限制/未完成项”。

**借鉴 DSH**：

- `docs/capability-seams.md`、`docs/event-producer-consumer.md`、`docs/config-catalog.md`、`docs/module-graph.md` 全部生成。
- 包 README 统一 frontmatter、Model Experience、Known Limitations and Deferred Work；有结构门禁。
- `cookbook/adding-a-package.md` 给出从建包到验证的完整步骤。

**建议**：

- 从 V2 生成物生成 `docs/plugins/catalog.md`（模块、target、trust、ABI、config schema、provide/require、events、routes、tools、pages）、`docs/plugins/events.md`（producer/consumer/mode）、`docs/plugins/services.md`（definition/provider/consumer）、`docs/plugins/dependencies.md`（包/模块依赖图）。
- 增加 `memstack-plugin-template` 与 `docs/plugins/authoring.md`：从模板到本地签名安装的最小路径；包含 Python、WASM/OCI、页面三种形态。
- 规定每个发布包 README 必须包含：用途、公开契约、配置、模型可见行为、已知限制、升级/回退/迁移边界；CI 做结构检查。
- `make plugin-docs` 生成 + 幂等检查；目录与生成物不一致即失败。
- 这些目录是作者文档，不是新的验收证据清单；门禁只检查“生成物是否与声明一致”，不要求人工维护对照表，也不替代可执行测试。

**验收**：

- 新作者按模板在 30 分钟内完成“建包 → 本地签名 → 项目安装 → 页面/工具调用”的 dry run。
- 目录与 `shared/` 生成物 100% 一致；新增模块不需要手写目录。
- 每个发布包 README 有已知限制与回退说明。

#### P0-4 物理拆包判据与导入门禁

**问题**：277 个 Python 模块仍在 `src/`，但“拆包”如果只是移动文件，会让 `processor.py` 这样的耦合跟着搬家；跨包深导入会让签名边界形同虚设。

**借鉴 DSH**：

- 能力接缝三角色；包入口只导出 Loader 所需的四个符号；包 surface 规则由 scan/gate 检查。
- “Plugins, not loop changes”；新行为挂扩展点，改循环要更新架构文档。
- `sdk-minimal` 的例子说明：一个 bundle 可以拥有完整显式树，不必为了“插件化”把每个工具拆成包。

**建议**：

- 冻结发布单元清单：六个业务包 + 适配器包 + 宿主内核；不把 277 个模块一对一映射成 277 个包。
- 定义“升级为包”的判据（满足任意两条即可评估）：独立 owner/release cadence；独立信任边界；独立数据所有权/迁移；独立 target artifact；独立升级/回退需求。否则留在包内做 module。
- 每个包先写公开契约（services/events/tools/commands/pages/config），再搬代码；跨包只允许契约调用，禁止 `from src...` 深导入。
- 增加导入边界门禁：从 V2 service graph + 静态 import scan 生成允许矩阵；新违规进 baseline，baseline 只能缩小。
- 搬包时一起搬测试、迁移、README、验收脚本；保留 builtin 适配层直到新包在真实项目完成安装/升级/回退验收。

**验收**：

- 每个包可独立构建、签名、安装、升级、回退；`Dockerfile.kernel` 不 import 业务包。
- 跨包 import 违规为 0（baseline 外）；服务依赖图无环。
- 至少一个业务包（建议 Billing，Agent 放后）完成“删除 builtin 装配、只走签名包”的端到端切换。

**风险**：机械搬迁量很大；按包分批，不要一次性重排 3,992 个文件。

### 5.2 P1：让扩展面真正可插（1–2 个月）

#### P1-1 Agent 扩展面收敛 + 声明式 preset

**借鉴 DSH**：Agent 循环是插件；`agent/pre-step`、`agent/request`、`tools/pre-execute`、`tools/post-execute`、`agent/turn-stopping` 是公开事件；preset 是普通 YAML 行，每会话可选。

**建议**：

- 定义 MemStack 的稳定 Agent 扩展事件（建议至少：pre-step、request、tool-pre-execute、tool-post-execute、turn-stopping、request-error），每个事件声明 mode、payload/result schema、是否耐久；补 `parallel` 模式。
- 把内建 Agent（sisyphus、workspace-planner、verifier 等）从代码常量迁到声明式 preset 行；保留运行时选择、租户参数继承和既有 ID 兼容。
- 业务模块不得 import `processor.py` 内部；新增能力优先注册 tool/service/event；改 processor 需要 ADR + 架构文档更新。
- 把 compaction、subagent provider、prompt section 做成显式接缝；为每个接缝写替换矩阵。

**验收**：

- 新增一个 Agent 能力（例如一个工具或一个请求改写）不需要改 processor；只用公开事件/注册。
- preset 变更只影响新会话；已有会话保持创建时组合；replay 可重建。
- 至少一个内建 Agent 由 preset 驱动，行为与现网一致。

#### P1-2 UI 双轨与类型化页面 SDK

**借鉴 DSH**：进程内 React slot/factory + typed props；client HMR；Remote 生成类型。

**建议**：

- 双轨：内置/可信 bundle 用进程内类型化 slot（React 组件 + typed props + 统一 observable 绑定）；外部/租户包继续 iframe + MessageChannel + 签名校验。
- 从 `contributions.schema.json` 的 command/tool/page schema 生成页面 SDK 类型与运行时校验；页面不再手写 `invoke` 字符串和 fetch 路径。
- 稳定 page SDK：消除 `@memstack/plugin-sdk/page` 的构建/别名解析脆弱点（PR #51 曾因此失败）；提供本地 dev harness（mock host、HMR、slot playground）。
- 给 slot/命令契约加版本，兼容性在 preflight 检查。

**验收**：

- 页面 SDK 构建/测试稳定通过；新页面用生成类型，命令参数错误在开发期暴露。
- 可信内置页面不经过 iframe；外部页面仍不能直接访问宿主对象。
- 至少一个业务页面从 iframe 迁到进程内 slot 的 PoC（不要求全量切换）。

#### P1-3 类型化命令/RPC 契约

**借鉴 DSH**：`@Remote`/`@RemoteScope` + Typert 生成 Host/Client 类型；api-gateway 绑定生成描述符。

**建议**：

- 以签名贡献里的 command 声明为源，生成服务端参数/结果校验器 + TS/Python 客户端类型；页面 SDK 与 CLI 共用同一份契约。
- 统一 route contribution 与 command 的调用面：内部走 service，外部走生成命令；避免每个页面手写 HTTP 路径。
- 生成物与签名 digest 绑定；命令变更必须走版本/兼容检查。

**验收**：

- 一个 schema 同时生成服务端校验、TS 客户端、Python 客户端；三者不一致时构建失败。
- 页面/CLI 不出现手写业务 URL；命令级权限与 scope 在生成层声明。

#### P1-4 版本兼容与豁免工作流

**问题**：签名包已有 ABI 闭开区间与回退，但宿主只能拒绝不兼容版本，不能表达“已知不兼容但业务必须继续”的精确例外；市场卡片也不展示兼容性事实。DSH 的 `engines.dsh`/peer 范围 + 精确 `package@version × runtime` 豁免 + 风险确认 + 撤销，是更完整的产品化流程。

**借鉴 DSH**：安装前检查 `engines.dsh`/peer range；profile 的 `compatibility.json` 保存精确豁免；需要 `acceptRisk`；插件/宿主升级不继承；可撤销；市场条目标注兼容性与安装参数。

**建议**：

- 在 preflight 输出结构化兼容性记录：宿主 ABI 范围、目标、服务版本、config schema、页面/命令 ABI、拒绝原因码；安装前拒绝不兼容归档。
- 增加精确豁免：`package@version × host ABI/target`，需要管理员显式风险确认，写入 scoped 审计；只影响精确组合，不随升级继承，可撤销。
- 市场/CLI 展示兼容性与豁免状态；默认拒绝，豁免只作为受控逃生门。
- 兼容性检查与签名验签、权限批准、回执放在同一条 preflight 记录中，避免“先装后炸”。

**验收**：

- 不兼容包在 prepare 前被拒绝，并给出原因码/要求。
- 豁免不跨版本/宿主升级继承；撤销后未来准入失败。
- 市场卡片与 CLI 显示同一份兼容性事实；无凭据/租户数据泄露。

**风险**：豁免会削弱信任边界；只允许管理员、精确版本对、带到期/审计，并默认关闭。

### 5.3 P2：组合面与治理（一个季度内）

#### P2-1 应用 surface 组合

**借鉴 DSH**：web/headless/sdk/acp 都是 profile，共享 `dsh-base`。

**建议**：把 API、Web、Desktop、Sidecar 之外的 Headless/CLI/SDK/ACP 入口也定义成“surface profile”，复用同一批业务包；surface 只决定装载哪些包、暴露哪些命令/页面/目标，不复制业务实现。

**验收**：一个业务包无需 fork 即可在 Web 与 Headless 两个 surface 工作；surface 差异有契约测试。

#### P2-2 治理门禁体系

**借鉴 DSH**：每条可脚本检查的规则配 gate；规则有 ID；baseline 只能缩小；生成式目录做 freshness 检查。

**建议**：

- 新增门禁：导入边界、profile 源/生成物一致性、包 README 结构、兼容性 preflight、文档 freshness、surface 契约。
- 每个新架构规则配一个可执行检查或明确“仅 review”；把现有违规记录为 baseline，禁止扩大。
- 把关键架构决策写成 ADR（至少：required/optional、config-only 热更、UI 双轨、包粒度判据）。

**验收**：新规则不再只靠 reviewer 记忆；baseline 条目逐季下降；`make plugin-v2-contract-gate` 之外有作者向门禁。

### 5.4 不建议照搬的清单

| DSH 做法 | 为什么不适用于 MemStack |
| --- | --- |
| “无特权内核”，认证/沙箱也可替换 | 多租户云需要不可替换的认证、授权、vault、沙箱、代际内核 |
| 第三方 Host 插件进程内运行 | 无法满足租户隔离与不可信代码约束；继续 WASM/OCI/iframe |
| npm/pnpm 作为云分发 | 没有签名、项目审批、回执、回退、审计；继续 `.mspkg`/OCI |
| 逐插件模块热重载 | 会产生混合版本与在途状态；生产只做 config-only，代码走代际 |
| 419 个包 / 每工具一包 | 包数量不是成熟度；按所有权/发布/信任拆，不按文件拆 |
| patch 整段替换 config | MemStack 有签名与 digest，必须保留合并/校验语义，不能无校验覆盖 |
| 全局 required 列表 | 多目标/多租户的 required 集合应按 target/scope 定义，不能一个全局列表 |
| “API pre-stable” 心态 | MemStack 的签名 ABI 与已发布包需要稳定兼容承诺 |

### 5.5 路线图与验收指标

| 阶段 | 建议 | 关键产物 | 验收指标 |
| --- | --- | --- | --- |
| P0（0–6 周） | 组合源文件/CLI | `config/plugin-sources/`、`memstack plugins plan/diff/dump` | 新增模块源文件 <20 行；生成物幂等 |
| P0 | 分级失败 + config-only | `failure_policy`、`required_entry_ids`、`volatile` 配置 | optional 失败宿主 degraded 可用；配置热更 p95 <2s |
| P0 | 生成式目录 + 作者模板 | `docs/plugins/*`、template、README 契约 | 30 分钟新作者 dry run；目录与生成物一致 |
| P0 | 拆包判据 + 导入门禁 | 包清单、契约、import gate | 跨包违规 0；一个包完成 builtin 切换 |
| P1（1–2 月） | Agent 扩展面 + preset | 稳定事件表、preset 行、替换矩阵 | 新能力不改 processor；preset 只影响新会话 |
| P1 | UI 双轨 + 类型化 SDK | 进程内 slot、生成页面 SDK | 页面 SDK 构建稳定通过；一个页面 PoC |
| P1 | 类型化命令 | schema → 服务端校验 + 客户端类型 | 三端不一致构建失败；无手写业务 URL |
| P1 | 版本兼容与豁免 | preflight 兼容性记录、精确豁免/撤销、市场标注 | 不兼容包 prepare 前拒绝；豁免不继承 |
| P2（季度） | surface 组合 | Headless/CLI/SDK surface | 一个包跨 surface；契约测试 |
| P2 | 治理门禁 | 导入/文档/兼容/README gate | 规则有 gate；baseline 下降 |

### 5.6 风险与开放问题

- **一致性风险**：config-only 热更与代际租约的组合需要严格定义“在途请求用哪个配置快照”；建议沿用“新边界用新快照、在途用旧快照”，不允许跨边界混用。
- **安全风险**：optional/degraded 不能用于信任敏感条目；签名包失败应默认 fail closed，只有显式标记的业务可选条目允许降级。
- **拆包风险**：3,992 文件的 PR 已经在 review；再叠加大规模移动会放大冲突。建议按包分批，先 Billing 这类边界清晰的包；Agent 先拆扩展面再搬。
- **UI 风险**：进程内 slot 会削弱隔离；必须按信任层级限定，不能给租户包开放。
- **DSH 依赖风险**：DSH API 明确 pre-stable，不能把其接口当作长期标准；只借鉴机制，不复制实现。
- **文档漂移**：生成式目录必须配 freshness gate，否则比手写更快腐烂。

---

## 6. 对“277 个 Python 模块物理拆包”的直接建议

### 6.1 拆包的正确单位

建议把“物理拆包”定义为：

> 把**同一所有权、同一发布节奏、同一信任/迁移边界**的模块、页面、命令、测试和迁移，搬进一个可独立签名、安装、升级、回退的发布单元；包内仍允许细粒度 module。

不是：

> 把 277 个 Python 文件分别搬进 277 个包。

判据（满足任意两条才评估升级为包）：

1. 有独立 owner 或独立 release cadence；
2. 有独立信任边界（第三方/不同发布者/不同权限集）；
3. 拥有独立数据模型与迁移；
4. 需要独立 target artifact（WASM/OCI/Sidecar/页面）；
5. 有独立升级/回退需求，且失败不应影响其他业务。

### 6.2 建议顺序

1. **先定宿主内核边界**：`src/host` 只保留 identity/packages/runtime/operations/transport；业务包不得 import 宿主内部，宿主不得 import 业务包。
2. **再定六个业务包的公开契约**：每个包列出 services/events/tools/commands/pages/config，形成 seam 目录；这一步与 P0-3/P0-4 合并做。
3. **按包搬迁**：Billing（数据/迁移边界清晰，先做样板）→ Workspace → Knowledge → Automation → Environments → Agent（先完成 P1-1 扩展面收敛，最后迁移）；每包完成“构建/签名/安装/升级/回退/真实调用”验收后再删 builtin 装配。
4. **保留双跑期**：旧 builtin 与新签名包并行，按项目/租户灰度；用代际和 feature flag 控制，不做一次性大爆炸。
5. **最后删旧装配**：只有所有承接流量的副本都能验证/运行所选包，且单包升级/失败保留/回退在目标环境通过，才移除对应 builtin 装配。

### 6.3 每个包的 DoD

- 有独立 `package.json`、签名构建、版本/ABI、README（含已知限制与回退）。
- 公开契约稳定；跨包只走 service/event/command；导入门禁通过。
- 测试随包走：单元 + 与真实宿主的集成 + 升级/回退 + 在途调用保留。
- 数据迁移归包所有；共享库迁移有明确归属。
- 真实项目完成安装、启用、升级、回退、卸载；失败保留 last-good。
- 宿主镜像不包含该包源码；删除 builtin 装配后功能等价。

### 6.4 不要做的事

- 不要为了“看起来插件化”把每个工具/路由拆成包。
- 不要把 5,904 行的 processor 原样搬进 Agent 包就算完成；先拆扩展面。
- 不要让包之间通过 `src.*` 深导入；这会让签名边界失去意义。
- 不要在没有 config-only/optional 语义前，把可选业务全部推到独立包；否则一个包失败会 NACK 整个宿主。
- 不要在 PR #51 尚未合并/切流时叠加不可回退的大规模移动；按包分批，保留旧路径。

---

## 7. 结论

1. **DSH 证明了“全插件”在单进程、本地优先、可信插件的前提下可以做得非常彻底**：组合层极薄，服务/事件接缝极清晰，开发反馈极快，文档与目录全部生成。这套经验对 MemStack 的组合层与作者层有直接价值。
2. **MemStack 的 V2 内核在协议强度、信任、多租户、跨语言、代际一致性上已经超过 DSH**；不需要推翻。真正缺的是“像 DSH 一样好用”的组合/作者层，以及“核心必达、可选可降级”的发布语义。
3. **建议按 P0 → P1 → P2 推进**：先做组合源文件/CLI、分级失败与 config-only、生成式目录、拆包判据与导入门禁；再做 Agent 扩展面/preset、UI 双轨/类型化 SDK、类型化命令、版本兼容与豁免；最后做 surface 组合与治理门禁。
4. **对物理拆包，最重要的不是“搬多少文件”，而是“先定契约与边界，再按所有权分批搬”**；否则会把单体耦合搬成分布式单体。先做 Billing 这类边界清晰的包，Agent 先拆扩展面再搬；保留双跑与回退，最后删 builtin。

---

## 8. 证据索引

### DSH

- 仓库：<https://github.com/deepseek-ai/deepseek-harness>（`master` @ `841f76d3c5`）
- 架构：`docs/architecture.md`、`docs/capability-seams.md`、`docs/agent-lifecycle.md`、`docs/cordis-primer.md`
- 组合与 HMR：`packages/boot/app-boot/README.md`、`packages/boot/hmr/README.md`、`packages/boot/plugin-manager/README.md`
- 兼容性：`packages/boot/plugin-manager/README.md#version-compatibility-and-exemptions`、`packages/util/package-manifest/README.md`
- Agent 与工具：`packages/core/agent-loop/README.md`、`packages/core/tools/README.md`、`packages/preset/agent-preset-registry/README.md`
- UI：`packages/client/ui-renderer/README.md`、`docs/defensive-patterns/package-surface.md`
- 治理：`AGENTS.md`、`docs/core-guidelines/general.md`、`docs/core-guidelines/backend.md`、`docs/cookbook/adding-a-package.md`
- 生成目录：`docs/config-catalog.md`、`docs/event-producer-consumer.md`、`docs/module-graph.md`
- 本机发布物：`@deepseek-ai/dsh@0.2.1-rc.3`，306 个 `@deepseek-ai/*` 包；`dsh-base/cordis.patch.yml` 96 行、`dsh-web-app/cordis.patch.yml` 116 行。

### MemStack

- 内核：`docs/architecture/platform-plugin-kernel.md`、`docs/architecture/plugin-capability-inventory.md`、`docs/architecture/plugin-capability-matrix.md`
- 运行时：`src/infrastructure/plugins/v2/runtime.py`、`runtime_context.py`、`runtime_contracts.py`、`reconciler.py`、`boundary.py`
- 组合：`config/plugin-profiles/memstack-default.v2.yaml`、`config/plugin-profiles/memstack-production-target-hosts.v2.yaml`、`src/infrastructure/plugins/v2/layer_composer.py`
- 第二阶段：PR #51 `codex/shared-plugin-runtimes` @ `7b041d825`；`docs/architecture/independent-business-packages.md`、`plugins/README.md`（均在 PR #51 分支）
- 市场与信任：`docs/plugin-marketplace.md`、`docs/local-signed-wasm-plugins-v2.md`、`docs/plugin-instance-management-v2.md`
- 规模复算：`config/plugin-manifests-v2/*.v2.json` 共 6 个 manifest、391 个模块（Python 277 / desktop-renderer 100 / rust-server 5 / desktop-sidecar 4 / web 5）；`memstack-default.v2.yaml` 283 个条目、4,252 行；`memstack-production-target-hosts.v2.yaml` 295 个条目；`builtin_*_http_routes.py` 68 个路由模块；`processor.py` 5,904 行。

### 口径说明

- DSH 的包数量、文件数量来自公开仓库 `master` 的 tree；`306` 是本机安装的 `@deepseek-ai/*` 运行时包数量，不等于仓库包总数。
- MemStack 的 `391` 来自 manifest 的 `modules` 求和；`283` 来自默认 profile 的 `^    - entry_id:` 计数；`295` 来自目标 profile 的同口径计数。
- “上轮口径”指 2026-12-01 本仓库上一轮插件化审计中已记录的数字；本文未重复验证的部分不写成绝对事实。
- 本文不包含任何凭据、租户数据或私有会话内容；DSH 与 MemStack 的证据均来自公开仓库、本机安装包或本仓库源码。
