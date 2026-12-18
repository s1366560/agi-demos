# 阶段 4B Bot 与桥接持续运行

[迁移计划](migration.md) · [业务记录与调度](phase-4a.md) · [工作区与进程迁移](phase-3b.md) · [模型与执行迁移](phase-3a.md) · [计划审批迁移](phase-2.md) · [双版本试点](phase-1.md) · [目标架构](architecture.md) · [改造前审计](audit.md) · [交付验收](phase-5.md) · [持续运行](soak.md)

三个包从 0.3.0 起分别支持并行发布。先部署支持这一机制的 Host 和 Web。验证时固定平台、身份和模型服务，逐包更换签名制品。测试中的 0.3.1 由脚本临时构造，修改模型指令或桥接请求以区分实际执行版本。首次从旧委托协议迁入也做了单独验证。用[测试打包器](../../tests/e2e/lib/stream_upgrade.mjs)和当前 SDK 复建 Bot 0.2.3、Agent 桥与 ACP 桥 0.2.2。兼容宿主保留旧模型请求和已发起的委派，迁入 0.3.0 后能等到原回复，原审批也能送达。这个实验没有使用历史线上制品。旧协议没有并行槽和页面租约，完整的前后端双版本保证从两个支持并行的版本之间开始。

## 工作归属

| 升级对象 | 可独立更新的逻辑 | 需要持续保留的状态 |
| --- | --- | --- |
| `bot` | [收件与执行策略](../../plugins/agistack.bot/backend/src/policy.rs)解析个人和房间消息，按阶段生成[基础执行指令和结构化决策工具](../../plugins/agistack.bot/contracts/src/decisions.rs)，选择委派协议。语义判断仍由模型调用 `bot_decide` 完成 | [消息回执](../../crates/bot-runtime/src/inbox.rs)绑定用户、消息号和内容。一个执行轮次从领取到提交使用原调用链。下一轮可以由新调度者领取 |
| `bot-agent-bridge` | [Agent 桥](../../plugins/agistack.bot-agent-bridge/backend/src/policy.rs)生成私有会话请求，转换单次审批和回答，处理终止原因 | 同一委派的私有会话、指令、进度、审批和回复沿用原执行。发送请求和读取待审批状态可并行进行。缺少 Agent 或权限不足时不提供可选目标 |
| `bot-acp` | [ACP 策略](../../plugins/agistack.bot-acp/backend/src/policy.rs)构造提示、选择单次允许或拒绝、整理进度与结果 | 既有委派继续使用原进程、双向管道和原会话。凭据、可执行文件、工作区快照和管道句柄留在受限适配器中 |

Bot 页面和顶部按钮使用同一份[客户端模块](../../apps/web/src/plugins/packages/composition.ts)。首个点击可早于租约到达，[独立窗口](../../apps/web/src/host/HostAppShell.tsx)等待授权完成再读取快照，组件身份由租约确定。升级和回退保留已打开页面的输入草稿。新页面加载当前版本。页面版本不会决定下一条消息的领取者。

## 切换、续租与回退

1. 候选完成注册并发布后才启动工作循环。[发布修订](../../crates/runtime/src/journal/publication.rs)按插件命名空间存储。新领取在同一事务复核发布修订和工作记录，见 [SQLite](../../crates/storage-sqlite/src/journal.rs) 与 [PostgreSQL](../../crates/storage-pg/src/journal.rs)。回退也会推进修订。即使代码再次相同，最早的工作者也不能重新取得领取权。
2. [工作循环](../../crates/bot-runtime/src/worker.rs)在领取时绑定调用者和执行上下文。[模型与工具的提供者](../../plugins/agistack.bot/backend/src/plugin/bot_ports.rs)取自该执行中实际处理主题的插件。宿主核对声明的依赖、能力、处理权限和当前用户授权。工具目录中的来源字段不能指定任意收件人。
3. [续租](../../crates/bot-runtime/src/worker/lease.rs)复查原领取凭据、租约时限与当前授权。旧版停止领取时等待已接收的工作结束。过期写入不能覆盖新持有者。允许重领的模型推理保留原操作号并更换凭据。已可能产生外部效果的工作先核对回执。
4. 两种桥各用独立的[委派表](../../crates/bot-bridge/src/lifecycle.rs)。按租户、用户、任务和目标查找原通道。换版只改变新委派的入口。停用桥、撤销必要授权或失去成员身份会阻止继续派发。控制命令先查原回执，再核对待审批任务、修订、审批号和当前通道。
5. [ACP 持久回执](../../crates/bot-bridge/src/receipts.rs)记录启动请求摘要、会话摘要和派发阶段。写管道前记录发送意图，写完后再确认。进程失联或宿主重启时只恢复可以核对的结果。不能确认对端是否执行的任务显示 `unknown`，不自动重发决定或拉起替代进程。

## 重启与多进程

单机 Desktop 和本地 Cloud 使用 SQLite。若安装记录已换版、调度记录尚未更新就退出，[恢复逻辑](../../crates/bot-runtime/tests/publication/recovery.rs)会核实当前挂载的签名摘要、本机运行模式和旧记录修订，在事务中补完发布。两种模式共用一个数据库时，同码可加入，冷启动不能覆盖另一种模式已经标记的异码发布。

共享 PostgreSQL 的冷启动节点只能加入匹配的发布。首次加入未完成时，Bot 写请求返回 503 和 `BOT_WORKER_UNAVAILABLE`，可继续读取回执。如果所有进程在发布中途退出，先启动与数据库发布记录匹配的可信版本，再从该节点发起换版。仅持有旧安装目录的节点不能反向覆盖整组工作者。

若另一进程接管新工作，原进程仍使用[通道归属](../../crates/bot-runtime/src/worker/ownership.rs)领取原有委派的轮询、补充、审批和取消。该路径不能启动新委派或触发例行任务。[派发前](../../crates/bot-runtime/src/worker/dispatch.rs)再次读取任务，拒绝策略执行期间已取消、过期或撤权的命令。失联超过 8 秒且工作租约过期后，新进程只能查询原结果。旧进程重新读到归属已变时会尝试关闭自己的遗留通道，不写入接管后的任务。数据库短暂不可读不构成接管证明。

## 复验

| 用例 | 观测点 |
| --- | --- |
| [Bot 最小安装](../../tests/e2e/plugin_bot_upgrade.mjs) | 只装模型路由和 Bot。阻塞旧调用，升级后并行提交，再阻塞新版调用并回退。两次都越过原租约期限，凭据不变。复查丢失回执、同参重试、冲突、重启和两代同时撤权 |
| [Agent 私有会话](../../tests/e2e/plugin_bot_agent_upgrade.mjs) | 同时挂起不同代的审批，拒绝串用审批号，同一操作并发提交只回答一次。另在审批期间单独升级和回退 Bot 核心，核对原会话与回复 |
| [ACP 子进程](../../tests/e2e/plugin_bot_acp_upgrade.mjs) | 多个真实 Node 子进程复用相同 RPC 编号。检查各自收到的提示和单次决定、回退、断连、强制终止宿主、重启和撤权 |
| [双窗口](../../tests/e2e/plugin_bot_upgrade_ui.mjs) | Chrome 延迟第一个页面租约，核对首个请求。并存页面逐次核对模型版本、草稿、任务与回复，切换过程中不刷新页面 |
| [Electron 主窗口](../../tests/e2e/plugin_bot_desktop_upgrade.mjs) | 使用隔离配置与真实桌面宿主，核对在途请求、未发送草稿与新版策略。主动重载后检查新版界面在回退时仍能发消息 |
| [SQLite 双执行者](../../crates/bot-runtime/tests/publication.rs)和[写入撤权](../../crates/bot-runtime/tests/publication/uncertain.rs) | 旧请求未完成时由新版清理积压，拦截过期提交，已经执行但未确认的写入不重复 |
| [PostgreSQL 双进程](../../crates/bot-runtime/tests/publication/postgres.rs) | 两个独立进程连接同一临时数据库，验证积压、回执重试、回退、杀进程后租约到期与重领。旧进程存活时也无法重新领取 |
| [跨进程审批与取消](../../crates/bot-runtime/tests/publication/postgres_pending.rs) | A 的两个委派等待审批时，B 发布新版并处理新任务。超过接管宽限期后 A 仍能续租，重复提交审批和取消，各只传给 A 一次 |
| [编译基准](../../tests/bench/tests/bot.rs) | 48 次 SQLite 收件确认跨两代工作者，模型阻塞期间检查延迟和最终任务集合 |

`make ci` 包含常规单测、Wasm、快照、生产前端构建和基准。签名包用例接入 `make test-plugin-packages`，窗口用例接入 `make test-plugin-clients`。将 `BOT_TEST_PG` 指向独立的临时 PostgreSQL 后运行 `cargo test -p agistack-bot-runtime --test publication -- --include-ignored --test-threads=1`。签名包测试使用真实 Host、本地受控模型和脚本化 ACP 对端。双进程验证在同一台机器完成，未覆盖跨机断网或外部模型服务故障。

三个包都已取消整包委派。当前仍有 13 个包声明宿主服务，另有计划审批的原生兼容路径。签名策略可以分别升级，原生权限、持久化、传输和兼容适配仍需随平台交付。阶段 5 继续处理这些接线。
