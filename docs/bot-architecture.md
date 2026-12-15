# AGI Stack Bot 架构优化方案

2026 年 12 月 15 日 · 实现与验证 · [Grok Bot 的 REA 分析](bot-architecture/grok.md) · [协作协议](bot-coordination.md) · [事务存储](bot-storage.md) · [复现实验](bot-architecture/replay.rs)

**重连后的终态漏读已经修复。** 95 项工作全部完成后，从入队游标读取的终态从 64 份恢复到 95 份。六种规模分别从入队游标和零开始回放，12 条路径均无遗漏。原始故障数据保留在第二节。

| 范围 | 实现 | 验证 |
|---|---|---|
| P0 · 重连 | 消息与终态共用日志页，保留首次快照窗口 | [SQLite 和 PostgreSQL 集合断言](../crates/bot-runtime/src/replay_tests.rs)及 Web 分页合并 |
| P0 · 追加 | 每条追加绑定执行实例，按持久化的收件事件推进要求版本 | [回执错序与恢复](../crates/bot-runtime/src/replies_tests/steer.rs)、真实 Harness 和插件重挂 |
| P0 · 启动 | 可信端口区分本地拦截与已派发但结果未知 | [端口测试](../apps/host/src/plugins/bot_ports/integration.rs)、真实 Docker 与 ACP 进程 |
| P1 · 文件与审批 | 支持逐次缩小外发范围、按目标审批、查看当前等待对象 | [Chromium 与 Electron](../tests/bot_acp_ui.cjs) 正常写入、冲突及 257 选 2 |
| P1 · 同步 | 账户内未读计数、按需等待、连续补页与历史分页 | [10,000 条通知](../crates/bot-runtime/src/sync_tests.rs)首次重建 40 页，之后三次状态查询合计 0 页通知 |
| P2 · 多实例 | 启动配额和终态缓存分离，PostgreSQL 记录桥接执行归属 | 513 个完成任务后仍可受理。[双运行时](../crates/bot-runtime/src/replies_tests/ownership.rs)覆盖异地取消、故障接管与旧结果拒收 |

**使用边界。** 选择文件仅缩小本次请求的范围，普通发送仍使用既有目录授权。当前每次委派可串行处理多次审批，无法确认的并行审批保留待核实状态。多 Host 共用 PostgreSQL 时应先停止所有旧调度器，再启动新版。未做生产发布。

## 一、保留现有分层

Grok 客户端把会话同步、进程管理和交互拆开了。[本次 REA 复核](bot-architecture/grok.md)追到了协调进程处理过期游标、发送器查询受理结果和本地执行进程判断所有权的分支。协议中的 `injection_id` 和 `expected_run_id` 提供了追加指令的关联思路。没有证据证明 Grok 服务端怎样保证去重或验收。下图是 **AGI Stack 的实现分层**。

```mermaid
flowchart TB
    Web["Web 与桌面共享 Bot 视图<br/>发件箱、任务、审批"]
    Scope["agistack.bot<br/>按调用主体绑定路由和能力"]
    Runtime["Bot Runtime<br/>收件、协调、要求版本、复核"]
    Read["读取消息与任务投影<br/>按页确认覆盖范围"]
    Journal[("ScopedJournal<br/>账户状态、消息、终态摘要、操作回执")]
    Model["模型插件<br/>结构化分工与证据适用性判断"]
    Internal["内置 Agent 桥<br/>私有会话与追加回执"]
    Workspace["工作区工具插件<br/>文件选择、版本校验、逐文件写入"]
    External["ACP 桥<br/>启动预留、会话、终态回执"]
    Web -->|"PluginUiSdk"| Scope
    Scope -->|"消息与控制"| Runtime
    Scope -->|"快照与增量"| Read
    Read --> Journal
    Runtime <-->|"带租约的条件提交"| Journal
    Runtime <-->|"受限端口"| Model
    Runtime <-->|"定向事件"| Internal
    Runtime <-->|"获准的工具调用"| Workspace
    Runtime <-->|"委派与核对"| External
    Workspace -.->|"经授权的文件副本由适配层转交"| External
```

- **账户、会话与任务。** Host 在 [Bot 插件](../plugins/agistack.bot/backend/src/plugin.rs)绑定身份、权限与 UI。`ScopedJournal` 按插件、租户和用户隔离。会话标识决定展示范围，`request_id` 串联一次请求，`task_id` 定位具体执行。需要项目约束的 Agent 私有会话继续核对项目与来源。交互不接受正文自报的主体。
- **决策与执行。** [Runtime](../crates/bot-runtime/src/worker/dispatch.rs) 通过端口使用模型、工具和可选执行者。模型以结构化调用判断用户意图、是否要转交补充、旧证据是否仍适用，并留下审计。运行时只核对身份、权限、版本、状态转换、租约和回执。保留[必要复核及历史证据约束](../crates/bot-runtime/src/review.rs)。不向 Runtime 引入 Harness、数据库驱动或 Electron 依赖。
- **客户端边界。** 继续使用同一套 React 视图、Rust `ts-rs` 生成类型和插件作用域 HTTP。Electron 只转发通用命令，凭据仍归 Vault。保留三种标准 WebSocket 帧及终止错误。内置 Agent 或 ACP 被停用时，独立 Bot 对话仍能运行。
- **上下文。** 已有[上下文与记忆改造](bot-context-comparison.md)、[任务级读取记录](bots.md)和[一次性工作区](../crates/bot-runtime/src/permissions/once.rs)。继续区分“工具已返回”“已送入模型”“主持已验收”。群组与被委派者不自动取得私人资料。无需为这轮优化扩大模型窗口或重写提示词。

## 二、P0 · 让相同任务从任意有效游标恢复到相同结果

### 改造前的现象与根因

[`Account::collect_entries`](../crates/bot-runtime/src/store.rs) 在同一事务写入消息 `event` 和终态 `summary`。热数据保留最近 96 条事件、64 个可淘汰终态，活动树另行保留。[`Runtime::project`](../crates/bot-runtime/src/lib.rs) 只检查最早的热事件来决定是否读日志。事件还在，任务摘要却可能已经移出热数据。[`combine`](../plugins/agistack.bot/ui/src/client.ts) 按任务 ID 合并，增量没带回的旧任务继续保留。此时客户端游标已经越过该任务，后续空轮询无法自愈。

实验在启动 worker 前受理 N 条独立消息，记录所有任务为 `Accepted` 的快照游标 R。脚本模型逐个直接回答。确认 SQLite 中 N 个不同任务的摘要都存在，重开 Runtime 后分别从 R 和 0 逐页读 `changes`，直到游标不动。下表统计按任务 ID 合并后的 **完成任务数**。两条路径的结果消息数始终等于 N。

| N | 入队后游标 R | 从 R 增量读取 | 从 0 完整回放 | 容易漏测之处 |
|---:|---:|---:|---:|---|
| 64 | 193 | 64 | 64 | 两个窗口都覆盖 |
| 65 | 196 | **64** | 65 | 首个被淘汰的任务 |
| 95 | 286 | **64** | 95 | 31 个旧状态未更新 |
| 96 | 289 | 96 | 96 | 此样本已走日志，更多任务反而恢复正常 |
| 97 | 292 | 97 | **95** | 从零回放第二页切回热数据 |
| 200 | 601 | **192** | 200 | 从 R 读完第一页后还剩 72 个终态 |

以 97 项从零回放为例，第一页的 256 行包括 194 条入队阶段事件、31 条结果、31 条摘要。游标推进后还剩 66 条结果和 66 份摘要。此时 96 条热事件足够覆盖结果，64 份热终态却少两份。故障发生在**第二页选择数据源时**。扩大缓存只能改变触发位置。

另一次测试将 65 项样本的真实 Rust 快照和增量序列化后交给现有 Web `combine` 函数。合并得到 65 条结果、64 项完成和 1 项仍为 `accepted`。剩余那项能按同一 `task_id` 找到结果消息。这里验证了客户端状态，未操作实际浏览器窗口。

### 增量读取规则

1. 保留首次 `/snapshot` 的小窗口。对明确要求增量的 `/events?after=R`，只要 `R < a.seq`，就调用现有 [`Store::catch_up`](../crates/bot-runtime/src/store.rs)。保留 `after=0` 的完整回放语义。没有变化时跳过日志查询。若服务端修订号回退，继续让客户端重取快照。
2. 查询上界固定为本次读到账户的 `a.seq`，按同一序列分页读 `event` 与 `summary`。满 256 行只推进到该页最后的序号。按现有逻辑合入页内的热任务，禁止把晚于本页的状态混入较早的页。保留账户条件写入与任务租约。数据库访问失败时保留旧游标。
3. 客户端只在整页成功合并后推进游标。按 `message_id` 去重、按 `task_id` 更新，比较 `BotTask.revision` 防止旧数据覆盖。不从聊天文本或单条 `task.result` 猜测任务终态。若旧游标已越过漏项，重新取快照可重置当前视图。打开「任务历史」可通过 [`/history?kind=tasks`](../crates/bot-runtime/src/library.rs) 按会话只读查询已归档的终态，每页最多 20 项。
4. 后续若读放大明显，可分别记录“已淘汰事件的最大序号”和“已淘汰终态的最大序号”。只有游标已覆盖两者才可跳过日志。旧账户缺少该信息时继续读日志。先测实际开销，再决定是否增加这些字段。

**验收。** [Rust 投影测试](../crates/bot-runtime/src/replay_tests.rs)覆盖两条会话和不同起点，逐项核对结果和终态集合。[客户端测试](../plugins/agistack.bot/ui/src/client.test.ts)和[同步测试](../plugins/agistack.bot/ui/src/sync.test.ts)覆盖分页合并、重复页、晚到响应和活动树保留。第七节给出实际重启后从 R 和 0 补读的结果。

## 三、P0 · 让每条追加指令有自己的回执

**改造前的链路。** [主持](../crates/bot-runtime/src/coordination.rs)产生带要求版本的补充。旧桥将指令送进进程内队列后就返回当前进度，实际投递在之后进行。派发端把普通 `running` 当成收件确认，可能提前清空队首并推进子任务的要求版本。现在由[内置 Agent 桥](../plugins/agistack.bot-agent-bridge/backend/src/plugin/steer.rs)核对私有会话的收件事件，[运行时](../crates/bot-runtime/src/steering.rs)逐条匹配回执。主持依然独立复核结果。

```mermaid
sequenceDiagram
    participant B as Bot Runtime
    participant J as 作用域日志
    participant G as 内置 Agent 桥
    participant A as 私有 Agent 会话
    B->>J: 保存补充 ID、执行实例和要求版本
    B->>G: 提交带 ID 的追加
    G-->>B: queued，仅本地排队
    G->>A: 按私有会话和执行实例校验后投递
    alt 有匹配的持久受理凭据
        A-->>G: accepted，返回补充 ID
        G-->>B: 查询返回已受理
        B->>J: 条件提交，推进该子任务的转交版本
    else 明确拒收或回执丢失
        G-->>B: rejected 或 unknown
        B->>J: 保留原要求版本与处置原因
    end
```

**已实现的协议。** 沿用 `bot.agent.v1` 已有任务状态，增加可选的逐条回执，避免扩大 `BotState` 的含义。发送前为每条补充保存稳定的 `steer_id`，关联任务、目标、私有会话、执行实例、要求版本与内容摘要。任务租约只是本次领取的标识，重新领取时补充 ID 保持不变。同号异内容拒绝，同号同内容查原记录。多条补充按队列顺序确认，迟到的旧执行实例只能补记历史。

| 哪一步 | 允许更新什么 | 禁止推断什么 |
|---|---|---|
| `queued`，桥已入队 | 显示“等待执行者确认”，后续只按 ID 查询 | 普通 `running` 不能清队列或推进要求版本 |
| `accepted`，目标会话有可核对的收件记录 | 只确认匹配队首，原子移除该条并推进转交版本 | 未证明本轮模型已看到或采纳该要求 |
| `rejected`，执行者明确拒收 | 保留未满足原因，主持重新判断证据适用性或请求用户决定 | 拒收补充不等于原任务失败 |
| `unknown`，失联或无法还原 | 先核对原操作。无凭据时保留待核实状态 | 禁止重新发送原任务或把未知视作拒收 |

复用 [Agent 私有会话鉴权](../plugins/agistack.agent-runtime/backend/src/plugin/events.rs)和 [Harness 收件箱](../crates/harness/src/runtime/live_input.rs)的稳定消息 ID。仅授权桥可以使用私有受理与查询能力。带 `operation_id` 的[通用命令入口](../plugins/agistack.agent-runtime/backend/src/plugin/operations/endpoints.rs)仍限定 `host.ws`。旧桥没有逐条回执时不推断成功。ACP 维持[不支持回合中追加](../crates/bot-runtime/src/coordination.rs)的语义，主持在验收时处理补充。

**执行实例检查。** 私有入口 `agent.command.steer_private` 按 `submit` 和 `query` 两种模式处理，核对会话创建时间与当前执行 ID。只有活跃回合可以接收消息。[私有收件箱](../crates/harness/src/runtime/live_input.rs)不启动空闲会话。明确保存的 `InboxSpliced` 序号必须单调递增，详情见[追加与恢复](bot-coordination.md#追加取消与恢复)。

**例子。** “百分比改成两位小数”和“把分子从 128 改为 126”都产生新要求版本。前者可能沿用原始核算，后者可能要重新计算。由主持根据原始证据通过 `review_applicability` 作结构化判断。运行时检查任务归属、每项必要回执和版本。即使全部追加已受理，缺失的必要复核也不能变成成功。

**验收。** 在桥入队后暂停 Agent 回调。分别模拟拒收、确认前崩溃、确认后丢包、重复补充、旧实例晚到、审批和取消抢先到达。每个 ID 最多推进一次。旧执行者返回的结果不能覆盖新版本，也不能触发一次新的昂贵执行。

## 四、P0 · 区分“尚未启动”和“结果未知”

[`dispatch_acp`](../plugins/agistack.bot/backend/src/plugin/bot_ports/changes.rs) 先发现端点、检查授权、收集快照，最后才向 ACP 桥提交 `start`。改造前，这些步骤的部分错误在 [Bot 端口](../plugins/agistack.bot/backend/src/plugin.rs) 被合并成提供方不可用，[worker](../crates/bot-runtime/src/worker.rs) 对外部任务保守地标为 `Unknown`。这会让用户去核实一个在本地就已停止的请求。

| 证据来自哪里 | 实际处理 |
|---|---|
| 本次首次启动在调用桥前被工作区提供方拒绝，且没有先前不确定的尝试 | 由可信端口返回 `not_started`、稳定原因码和可调整项。投影为失败或待用户调整。说明“未启动执行者”，保留原请求。权限不足不披露未授权路径 |
| 已持久化启动预留，尚无终态，或派发后断线 | 保留原执行键，先查 [ACP 回执](../crates/bot-bridge/src/receipts.rs) 或 [Agent 私有事件](../plugins/agistack.bot-agent-bridge/backend/src/plugin/internal.rs)。无法核实时维持 `Unknown`。租约到期、超时和取消通知都不能证明没有执行 |
| 收到与执行键匹配的终态 | 保存真实结果。文件更改仍为提案，写入、主持验收和交付分别留下结果 |

`not_started` 只能由掌握派发边界的适配层给出。禁止按错误文案、模型声明或第三方正文推断。[桥](../crates/bot-bridge/src/lib.rs)在预留前取得执行名额。调用桥之后的错误仍不能证明从未启动，第三方返回的启动阶段和错误码会被剔除。保留 `reserved → session → finished` 的现有记录，重启时优先对账。旧客户端通过已有 `BotTask.failure` 与安全提示理解原因。

**验收。** 快照超限时，端点发现可以发生，`start` 次数必须为 0。模拟预留后中断、进程启动后断线、取消与完成竞态、重复提交和重启，原执行实例最多启动一次。未能对账的工作始终保留核实入口。

## 五、P1 · 减少文件外发、审批歧义和重复读取

### 1. 将目录访问与单次外发分开

[普通 Docker ACP 快照](../plugins/agistack.tools-workspace/backend/src/plugin/bot_ports/changes.rs) 在 `read` 或 `changes` 授权下遍历非隐藏目录，限制为 4,096 个访问条目、256 个文件、每个 256 KiB、总计 2 MiB，并要求 UTF-8 文本。对改动前的工作树做只读统计，排除点路径和符号链接后，Git 跟踪的普通文件已有 **1,247 个、17,137,540 字节，其中 9 个超过单文件限制**。只计算这些文件就已超限。这里没有向 Docker 或外部 Agent 实际发送仓库。

已授权 Docker 的私聊可选择“绑定工作区 → 为本次委派选文件 → 预览接收者、路径、大小和网络权限 → 确认后创建有界副本”。保持原有资源限制。

1. 用[工作区提供方的元数据遍历](../plugins/agistack.tools-workspace/backend/src/plugin/bot_ports/inventory.rs)辅助选择，解释被排除的文件类型和目录。本轮提供目录候选与手动输入。实际外发集合由授权范围与用户选择共同决定。一次性只读授权继续禁止委派、网络、写入和 ACP。
2. [选择与预览](../plugins/agistack.tools-workspace/backend/src/plugin/bot_ports/selection.rs)绑定主体、执行目标、工具和端点、工作区根、相对路径及文件版本。预览只向客户端返回相对路径、大小和版本等元数据。派发前重新解析路径并复核授权和版本，校验失败时停止派发，用户需重新选择和预览。写回期间账户日志可保存工作区基线和文件差异，供逐项审批和冲突检查。
3. 在 `changes` 模式下把“允许修改的原文件”和“允许新建的路径”分开。**缩小快照后，未选择的文件不能被当作不存在。** [`propose_changes`](../crates/bot-runtime/src/changes.rs)先检查候选路径范围，获准的路径再走逐文件审批与 [`FsWriteIntent` 版本校验](../plugins/agistack.tools-workspace/backend/src/plugin/bot_ports/providers.rs)。用户没有允许新建时默认拒绝。

验收使用一个含 257 个小文件的工作区。只选两份时，实际副本和端点输入只含这两份。第三份文件即使被声明为新建也不得写回。另测选择后变更、符号链接替换、授权撤回、端点替换、拒绝第二份变更、默认断网和重启后重核。旧桥无法表达选择范围时阻止这次委派，不退回整目录快照。

### 2. 让审批卡片表达操作类型和作用对象

[Bot Protocol](../crates/bot-protocol/src/lib.rs) 为任务提供可选的 `approval`、`activity`、`progress_code` 和 `steer_receipts`。[卡片](../plugins/agistack.bot/ui/src/ActionCard.tsx)根据受限类型展示用户问题、工具调用、文件差异或对端权限。旧记录没有结构化审批时仍能显示。新卡片无法识别类型或目标不一致时只能查看或拒绝。[控制端](../crates/bot-runtime/src/recovery.rs)再次检查目标、类型、输入、原授权、审批编号与任务修订。新客户端提交操作 ID，聊天和详情沿用同一提交锁。

[工作区](../plugins/agistack.bot/ui/src/BotWorkspace.tsx)按具体待批任务计数，同时显示受影响的根请求数。点击可逐项打开。详情用当前运行阶段区分等待工具、模型或执行者，等待用户输入和审批沿用已有任务状态。ACP 追加限制根据事件上的 `acp_steer_unsupported` 展示。快速入口沿用 `open-bot`，仅在没有其他控件获得焦点时聚焦草稿。

扩展协议的实时审批和旧版暂停审批分别验证。授权动作的返回值不能替代原任务的最终结果。详见[审批与答复](bot-bridges.md#审批与答复)。

### 3. 降低同步成本

首次读取没有 `unread` 的旧账户时，在当前请求中分页重建计数，按账户修订号有条件地提交。首次读取仍需扫描旧通知，后续按会话增量维护。静音只影响聚合。部分已读仅查询跨过的范围，整会话已读可清空计数。

新客户端协商 `page=1` 和 `wait_ms`，无变化时省略配置内容。执行时可等待 1.5 秒，空闲时最多 5 秒。提交信号只唤醒同一账户，跨进程或错过唤醒后仍会超时重查。每批补读最多四页，再让出事件循环。任务树、待办、旧消息和历史终态的保留规则见[同步说明](bot-storage.md#增量同步与旧客户端)。

## 六、P2 · 将执行归属与调度租约分开

[桥接准入](../crates/bot-bridge/src/admission.rs)在端点发现和启动预留前取得名额。每桥最多 512 个活跃任务，租户和租户内单用户分别最多 256 和 128 个。取消、审批及查询不占新名额。终态单独缓存，最多 512 条、300 秒。若取消先于启动抵达，按执行键拦截迟到的启动，不推断外部执行结果。

PostgreSQL 后端声明支持共享调度。A 持有执行句柄时，B 将控制意图写入同一账户。A 在领取时读取该意图，执行前和提交时继续复核权限与租约。心跳过期且工作到期后，接管者只能核对原执行键。SQLite 不启用跨实例等待。详细超时、部署约束与故障语义见[执行归属](bot-storage.md#postgresql-上的委派归属)。

## 七、实际验证与复现

[重连测量](bot-architecture/replay.rs)使用本地 SQLite、脚本模型和真实 Rust 调度器。先完成全部入队，执行期间不取增量，再重开存储回放。每格给出未压缩 JSON 字节数和耗时（毫秒）。快照计时从重开后的首次读取开始，包含序列化。补读的字节数只累计有进展的页，耗时包含合并和最后一次空读。

| 任务数 | 首次快照（B / ms） | 从 R 补读（B / ms） | 从 0 回放（B / ms） |
|---:|---:|---:|---:|
| 64 | 117,381 / 6.93 | 99,029 / 12.51 | 172,335 / 14.86 |
| 65 | 117,446 / 7.23 | 100,568 / 12.48 | 175,564 / 20.79 |
| 95 | 118,940 / 7.11 | 146,738 / 20.39 | 256,144 / 24.62 |
| 96 | 118,975 / 6.94 | 148,277 / 14.65 | 258,830 / 27.82 |
| 97 | 118,975 / 6.92 | 149,816 / 14.52 | 261,516 / 22.75 |
| 200 | 119,169 / 7.79 | 309,112 / 49.57 | 539,798 / 58.39 |

12 次补读的结果消息和完成任务集合都与入队集合一致。200 项时，从 R 补读用了 2 页，从 0 回放用了 4 页。单 Bot 账户无变化时，协商分页后的响应从 545 B 降至 79 B，200 项样本从 546 B 降至 80 B。快照仅覆盖热窗口，不能代替完整回放。以上为本机单次测试，未计 HTTP 传输，不能据此推算生产延迟。

本次 `make ci` 通过了格式、严格 Clippy、类型检查、Wasm 构建、工作区测试、编译基准和前端构建。Rust 工作区默认测试通过 1,471 项、跳过 27 项，Web 通过 319 项，生产 JS 压缩后共 379,681 B。另跑了包含默认跳过用例的 Host 桥接与端口测试（51 项）、Bot Runtime 默认跳过的 10 项和 PostgreSQL 日志迁移测试。

[离线 HTTP](../tests/bot_http.py)和[真实客户端](../tests/bot_ui.cjs)还覆盖停用 Agent、断线、丢失确认、重复提交、审批、取消、重启与原生桌面入口。Docker 测试检查容器实际收到的文件和写回后的磁盘内容。PostgreSQL 验证使用独立连接池和两个运行时，桥由脚本替代。未使用生产数据或模拟跨机器网络分区。

### 真实付费模型与 Electron

2026 年 12 月 15 日使用 `make dev-desktop` 启动当前工作树的 Electron 和 Rust Host。验证使用独立的客户端配置、SQLite、临时工作区和虚构输入。模型为 `deepseek/deepseek-flash`。本机使用合成 DNS，测试进程仅对 `api.deepseek.com` 使用[精确域名配置](bot-tools.md#模型)。日常客户端沿用原配置。

| 场景 | 实际结果 |
|---|---|
| 停用内置 Agent 后独立对话 | 84/600 和 128/800 对应 14% 和 16%，相差 2 个百分点，相对增长 14.29%。入库至完成 2.873 秒，只有一条结果。首次测试发现部分 LaTeX 标记直接显示，后续已修复并复测 |
| 补充缺失数字后刷新 | 等待输入时回复乙组完成 28 人，沿用同一任务，要求版本从 0 变为 1。从游标 13 读至 18，只有一条补充和一条结果。任务历史显示 30%、35%、相差 5 个百分点及相对增长 16.67% |
| 审批期间重启客户端和 Host | 重启后审批编号、目标、文件参数不变，批准前目录为空。点击「仅批准本次」后只有指定子目录的 `receipt.txt` 写入 13 字节。再次重启后仍只有一条任务结果 |
| 内置 Agent 执行中更正数据 | 在同一委派内将 C 组从 28/80 改为 32/80。复测中只委派一次，追加由 `queued` 转为 `accepted`，对应私有会话第 9 号 `InboxSpliced` 事件。复核员和主持均给出 113/400、加权 28.25%、简单平均 28.80%。一项必要复核满足，20.623 秒时完成唯一交付 |

首次委派中，主持选择了 `steer`，原文校验拒绝了转交。旧数据的复核未通过验收，任务进入等待输入，随后取消。审计未保存被拒绝的模型原文。[回归测试](../crates/bot-runtime/src/replies_tests/review/routing.rs)复现了一种会触发该错误的情况，模型照抄展示给它的整条要求时会带上日志前缀。[修复](../crates/bot-runtime/src/context.rs)让观察阶段看到可直接摘录的用户原文，保留版本、来源和逐字校验。上表最后一行来自修复后用相同输入在新会话中的复测。

两轮委派及其他桌面场景合计记录 48,069 个输入与输出 token，包含已取消的首次测试。Bot 任务记录为 31,716，内置 Agent 的会话用量为 16,353。实际计费以服务商账单为准。上述场景未覆盖 PostgreSQL 多实例。另见[外部 Cursor ACP 与公式渲染联调](bot-external.md)，其三轮模型用量单独统计。

### 复现方式

在仓库根目录执行。下列命令把[诊断代码](bot-architecture/replay.rs)临时作为集成测试运行，退出后清理该测试目录。测试检查样本已全部落库、全部结果事件可以读到，并输出每页的累计数据。脚本断言所有任务的结果和完成状态集合都与入队时一致，并检查无变化短响应小于旧响应。 `pages` 中三个数字依次为当前游标、累计结果数和已合并的完成任务数。不同调度顺序下页尾序号可能有差异。

```sh
python3 - <<'PY'
from pathlib import Path
from tempfile import TemporaryDirectory
import shutil, subprocess
with TemporaryDirectory(prefix="replay_", dir="crates/bot-runtime/tests") as tmp:
    shutil.copyfile("docs/bot-architecture/replay.rs", Path(tmp) / "main.rs")
    subprocess.run(["cargo", "test", "--locked", "-p", "agistack-bot-runtime",
                    "--test", Path(tmp).name, "--", "--nocapture"], check=True)
PY
```

其余检查可按改动范围分别运行。

```sh
cargo test --locked -p agistack-bot-runtime
cargo test --locked -p agistack-host --bin agistack-host -- bot_bridges bot_ports
cargo test --locked -p agistack-bench --test bot -- --nocapture
pnpm --dir apps/web exec vitest run src/plugins/bot
```

数据库与容器场景使用项目已有的[专用测试库说明](bot-storage.md#回归测试)和[容器用例](bot-bridges.md#真实容器测试)。
