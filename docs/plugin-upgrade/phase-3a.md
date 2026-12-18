# 阶段 3A 模型请求与流式会话热升级

[分阶段迁移计划](migration.md) · [计划审批迁移](phase-2.md) · [双版本试点](phase-1.md) · [目标架构](architecture.md) · [改造前审计](audit.md) · [工作区与进程迁移](phase-3b.md) · [业务记录与调度迁移](phase-4a.md) · [Bot 与桥接迁移](phase-4b.md) · [交付验收](phase-5.md) · [持续运行](soak.md)

`agistack.llm-router` 和 `agistack.agent-runtime` 从 0.3.0 起支持独立发布。平台先部署一次，之后两个包可以分别升级和回退。同一窗口可以继续显示旧版控件，同时在下一个回合使用新版模型。已经发出的模型请求、工具执行和待审批动作继续使用原回合的绑定。

## 哪些行为随包变化

| 范围 | 签名包负责 | 平台与原生适配器负责 |
| --- | --- | --- |
| [模型协议](../../plugins/agistack.llm-router/backend/src/protocol.rs) | 通过[可移植编码器](../../crates/llm/src/wire.rs)组装 Chat Completions、Responses 和 Anthropic 请求，解释 SSE 事件、工具增量和结束信号 | [受限传输](../../crates/llm/src/policy.rs)决定获批目标和凭据使用，校验模型及流模式，解析本地图片引用，控制取消和超时。自动路由仍由 Agent 决策 |
| [会话策略](../../plugins/agistack.agent-runtime/backend/src/policy.rs) | 处理消息、引导、取消及审批输入，解析权限预设、筛选可用预设，按收件和日志事实恢复操作状态 | [命令适配器](../../plugins/agistack.agent-runtime/backend/src/plugin/policy.rs)验证请求主体、审批目标和授权上限。[收件端](../../plugins/agistack.agent-runtime/backend/src/plugin/operations.rs)按原始命令和操作号去重。Harness 持有会话日志、单写租约、工具管线和恢复原语 |
| [界面组合](../../apps/web/src/plugins/packages/composition.ts) | 模型选择器、聊天工作台、会话与恢复 Provider 的实际模块来自签名包 | Web 校验发布入口、管理页面租约、注入 SDK、维护身份和连接。Electron 保留原 IPC 安全边界 |

两个插件不再使用 `delegate_service!`。现有 `host.service.*` 声明仍授权相应的进程内适配器，历史委托包仍能加载。当前仍有 11 个包使用纯委托宏，13 个声明原服务权限。修改上述签名策略和兼容 UI 可以独立发包。变更原生传输、存储、生命周期、适配器契约或支持全新模型协议仍需更新平台。

## 切换时序

1. [候选准备](../../crates/runtime/src/scoped_api/service.rs)检查受信任服务契约、权限、依赖和接口。[Wasm 加载器](../../crates/ptc-wasm/src/wasm_module.rs)验证签名包中的清单和导出。准备期间只在私有注册表中登记处理器和候选模型。工作区订阅缺少必需授权会立即失败。共享状态更新和后台任务等待[发布完成](../../crates/runtime/src/host_api/lifecycle.rs)。
2. HTTP、[WebSocket 写命令](../../crates/api/src/ws/commands.rs)和会话执行在[同一个准入点](../../crates/runtime/src/event_bus/execution.rs)选择处理器和模型。一个长期连接可以提交多个回合。配置变更或下一次发布不会替换已接收回合的[模型、监督器、上下文上限和压缩策略](../../crates/harness/src/runtime/model.rs)。旧代仍须同时通过原授权和实时授权。
3. 一次模型调用分成一条请求及逐个处理的流事件。网络等待期间不占用 Wasm 执行槽。策略没有宿主调用权限，跨执行不复用含对话的线性内存。默认每次 Wasm 调用的内存上限为 16 MiB，燃料上限为一亿，墙钟上限为 5 秒，单帧上限为 4 MiB。这些限制独立于模型网络超时。
4. [单一事件分发器](../../plugins/agistack.agent-runtime/backend/src/plugin/wire.rs)为同一 Harness 维护一个订阅。旧执行和新执行通过同一出口送达各自的会话订阅者。分发超时或落后时按当前归属重建投影，连接重建后用 `after_seq` 回放持久事件。已丢失的临时文本增量不能从会话日志逐帧还原。
5. 每个文档分别持有模型和 Agent 页面租约。同页切换会话保留控件，刷新或另开页面取得当前版本。上传、导出和预览继续按当前主体校验。凭据不放进 URL。撤权或无法续约到期后卸载旧 Provider。页面租约只保持 UI 资源和接口可用，不能指定业务版本或越过会话授权。

## 运行和回退边界

- 同一 Profile 内可从 `llm-router 0.2.4` 和 `agent-runtime 0.2.5` 对应的委托协议过渡。兼容旧代的在途执行在内存中完成。首次过渡没有旧版并行槽，也不补发旧页面租约。完整的前后端双版本保证从两个支持并行的版本之间开始。
- 通过 `GET /api/v1/plugins/{id}/release` 获取当前修订和上一个可用制品，再提交 `POST /api/v1/plugins/{id}/rollback/{revision}`。回退只改变后续准入，当前配置继续生效。已占用的旧槽不能被第三个不同制品覆盖。应用更新时检查任务状态和 `needs_restart`。
- [模型配置写入](../../plugins/agistack.llm-router/backend/src/plugin/binding.rs)和候选读取跨代串行。原绑定恢复失败则拒绝候选。已退役写入者返回冲突。存储失败保留原绑定。KV 与凭据库使用失败补偿，进程恰好在两次写入之间退出时无法保证跨存储原子性。
- 关闭可选模型插件会让新请求收到 `MODEL_UNAVAILABLE`。此时尚未写入用户消息。原操作号继续返回原失败回执，恢复配置后用新操作号提交。工作区和工具缺失反映在 `unavailable_optional`，显式选择不可用的工作区返回 503。
- 本阶段验证同一运行中 Host 的热切换。宿主进程退出后恢复持久化配置、收件记录和日志。外部模型 TCP 流无法跨进程续接。未知外部副作用继续走既有对账和恢复流程。

## 复验

在已初始化的工作树安装 wasm32 目标并构建 Host、生产版 Web 和桌面壳。实际的[打包脚本](../../tests/e2e/lib/stream_upgrade.mjs)只在临时目录修改第二版源码。两版均经过严格检查、编译、签名和校验。模型使用回环 SSE 服务，测试不需要商业模型密钥。

| 入口 | 主要断言 |
| --- | --- |
| [签名包全链路](../../tests/e2e/plugin_stream_upgrade.mjs) | 复建旧委托 ABI，在首段文本后切换。再让 V1 同时停在首段文本、实际 shell 工具和等待审批处。先单升模型再升 Agent，校验请求体、配置、真实工具结果、原操作号重试、回放序号、投影、回退与独立取消 |
| [模型故障](../../apps/host/src/plugins/llm_catalog_routes_tests/upgrade.rs)与[网络超时](../../apps/host/src/plugins/llm_catalog_routes_tests/stream_timeout.rs) | 阻塞配置写入与候选读取，检查发布和撤回。用真实 Wasm 处理流，一路在首包后等待超时，另一路独立完成。卸载后旧句柄停止服务 |
| [双连接](../../apps/host/src/plugins/agent_runtime_ws_tests.rs)与[权限回归](../../apps/host/src/plugins/profile_snapshot_tests/workspace_grants.rs) | 阻塞订阅者，撤销候选再正式切换，核对单份事件、序号和原授权。可选重载订阅保持历史选择，必需工作区订阅被撤销时拒绝发布 |
| [客户端实验](../../tests/e2e/plugin_stream_upgrade_ui.mjs) | Chrome 在两个页面并行加载不同版本，回退后只取消其中一路。Electron 保持旧流并在重载后接收新版本。核对 DOM、原连接、草稿、受保护导出、图片、模型请求和最终日志 |

```sh
cargo test --locked -p agistack-host --bin agistack-host llm_catalog_routes_tests -- --include-ignored
cargo test --locked -p agistack-host --bin agistack-host agent_runtime_ws_tests
node --test tests/e2e/plugin_stream_upgrade.mjs
node --test --test-concurrency=1 tests/e2e/plugin_stream_upgrade_ui.mjs
```

测试版模型为 Chat Completions 请求增加 `store=false`。测试版 Agent 在非空用户消息前加入 `[V2] `。这两个变化只用于区分签名包内的真实执行路径。只升级模型时应只看见前者。切换之前已经发起的工具与审批在续写时应继续使用原模型。回退只还原执行逻辑，保留成功写入的模型配置。

完整入口为 `make test-plugin-packages` 与 `make test-plugin-clients`。平台回归、Wasm 构建、编译基准及生产包大小由 `make ci` 检查。

## 本次验证结果

- 签名包全链路、Chrome 和 Electron 实验均通过。V1 工具与待审批回合在双包切换后仍向原模型续写，V2 回退后已有流完整结束，取消另一路只产生一次中止记录。首次委托协议过渡使用当前 SDK 复建的委托包，未使用历史线上制品。
- SQLite 和独立 PostgreSQL、MinIO 环境均通过 Cloud 会话恢复、计划审批及回执回归。双端计划卡片、四种运行配置、首次启动、子 Agent、任务调度和 Bot 回执专项通过。
- `make ci` 通过。Rust 工作区默认运行通过 1,966 项，默认忽略 40 项。单独执行了模型超时、PostgreSQL 存储及审批等默认忽略的专项。Web 通过 626 项。生产 JavaScript 合计 gzip 后为 434,610 字节。
- [发布基准](../../tests/bench/tests/parallel_release.rs)在本机 release 构建下各采样 1,000 次。保持 64 个旧执行时，模型准入与查找合计 P95 为 1.50 微秒，原模型查找 P95 为 0.33 微秒。独立的事件处理器发布基准在 64 个旧执行时，提交 P95 为 44.04 微秒。计时不含签名校验、编译、网络和页面加载，不能据此推算端到端升级耗时。
