# Bot 事务存储与权限迁移

## 升级部署

升级前先暂停旧版 Host 对同一数据库的写入并备份数据库。SQLite 可使用在线备份接口或在停止所有连接后进行一致性备份。PostgreSQL 按部署环境的既有备份流程操作。迁移成功后只能启动支持新版本的 Host。需要回滚时停掉新实例，恢复升级前的完整备份，再启动相应旧版。旧表不会跟随新数据更新，直接改回架构版本会丢失迁移后的写入。

| 数据库 | 事务日志迁移 | 会话归属迁移 | 工作区配置补偿迁移 | 外部审批到期索引修复 |
|---|---|---|---|---|
| SQLite | `user_version=6`，获取 `BEGIN IMMEDIATE` 写锁 | `user_version=7` | `user_version=8` | `user_version=9` |
| PostgreSQL | SQLx `0003_scoped_journal`，锁定本 schema 的旧表 | SQLx `0004_session_visibility` 和 `PgStore::migrate` 的归属核对 | 无 | SQLx `0005_peer_approval_due` |

桌面、Headless 与 ACP 使用 Host 已打开的 SQLite 适配器和 WAL 读写池。Cloud 只接受完成预检的存储计划。远程计划复用同一 PostgreSQL 连接池。仅显式选择本地回环配置时 Cloud 才使用 SQLite。连接或迁移出错会阻止启动。

1. 在同一事务中复制 `bot_accounts_v1` 和 `bot_journal_v2` 到 `plugin_journal_state` 和 `plugin_journal_entries`。分区增加 `plugin_id=agistack.bot`，保留原租户、用户、版本、到期时间、消息顺序、任务与审批正文。原表保留，并通过触发器拒绝旧进程继续增删改。写入失败或主键冲突会回滚该次迁移。
2. 迁移完成后记录版本。重启不会重复复制。旧版尚在账户正文中的事件，在首次读取时随条件提交迁入独立分页日志。会话归属核对使用已导入的历史委派记录，无法确认归属的 UUIDv5 候选和子会话保持隔离。
3. 旧版可能将等待内置 Agent 或 ACP 审批的账户保存为 `due=NULL`。修复迁移一次性将符合条件的到期索引设为 `0`，保留正文和版本号。调度器复核身份与授权后查询原委派状态，不重发委派或审批决定。已有到期时间、本地工具审批和文件差异审批保持原样。已完成旧表导入的库也会应用此修复，之后重启不会重复扫描。
4. 启动时将原先明确授予 `agistack.bot` 的 `storage:bot:self` 映射到 `storage:journal:self`。原先未授权的能力不会自动补齐。旧授权列表缺少生命周期事件订阅时，调度器仍可轮询发现已激活的提供者。

## 0.2.1 签名任务包与旧版 KV

升级 Host 后安装相同版本的签名包，审核各包新增的 `event:request:host.service.<包名>` 权限。若继续使用旧授权，Host 不会代替用户补齐委托权限。停用旧版调度进程后再启动新版本。签名 Wasm 包经过授权后调用 Host 中同版本的原生服务，独立替换 Wasm 代码无法更新原生服务实现。

旧 Wasm 包的 `bot_state:v1` 按租户写入，缺少用户归属。处理这些记录与上面的账户日志迁移是两条独立路径。升级后旧数据保留，登录不会自动获得旧 Bot。以下接口均使用当前已认证租户，地址前缀为 `/api/v1/p/agistack.bot`。

1. 平台管理员调用 `GET /legacy` 查看记录的 `id`、`name`、`digest` 和已有分配。`GET /legacy?export=1` 仅供平台管理员在当前租户核对原始数据。混合会话、房间、例行任务、资料和历史消息仅保留在旧数据中，不会复制到个人账户或重放。
2. 核对归属后，管理员向 `POST /legacy` 提交 `{"id":"旧记录 ID","digest":"列表中返回的摘要","assignee":"目标用户 ID"}`。同一记录不能再改派。无法确认归属时保留原记录。
3. 受让用户在自己的 `GET /legacy` 列表读取记录，向同一路径 POST 提交 `{"id":"旧记录 ID","digest":"列表中返回的摘要"}`。管理员分配给自己时第 2 步即完成导入。导入仅读取名称和系统提示，新 Bot 默认禁用，不继承授权。检查设置后按需启用。重复请求返回同一个 Bot，保留之后的修改。

旧 `schedules:v1` 中的 `default` 无法证明会话归属。平台管理员可通过 `GET /api/v1/p/agistack.orchestration/legacy` 查看旧调度，在同一路径 POST 提交 `{"id":"旧调度 ID","created_at_ms":100,"session_id":"目标会话 ID","activate":true}`。使用原记录的创建时间，显式确认激活。旧记录已指定会话时必须与目标一致，Host 会重新检查目标会话和租户。相对时间从确认时开始计算，重复请求返回已生成的调度。旧格式无法解析、已禁用或权限不明时保留原记录，不执行。

### 调度领取与故障核对

SQLite 调度器在领取前保存一条仅含 `schedule_id`、目标 `session_id` 和 `due_ms` 的核对记录。写入失败时不领取。领取通过 `active` 与预期到期时刻条件更新，并发竞争者只能有一个成功。成功者直接请求 Agent，之后再发布带 `confirmed` 字段的调度事件。只有 Agent 回执包含匹配的会话、数字回合与 `completed` 时才确认消息完成。没有消息的纯通知调度不需要 Agent 回执。

平台管理员通过 `GET /api/v1/p/agistack.orchestration/schedules?unconfirmed=1` 查询当前租户待核对的记录。检查目标会话的用户消息标记 `[Occurrence 调度ID@到期毫秒数]` 及后续回合与工具结果。未收到回执、进程中断、仍在执行或清理记录失败都可能留下记录。记录本身不能证明任务未生效。先确认原执行进程已退出或任务已结束，检查当前到期时间是否仍在等待领取，再核对外部操作结果。若存在未确认的副作用，禁止盲目重发。只有确认未执行且原调度已推进后，才考虑单独补发一次。

当前保证每个到期时刻至多由一个调度器发起请求。领取成功后、Agent 落盘前崩溃可能丢失该次执行。Agent 的公开会话发送协议缺少与消息持久化同事务的幂等键，因此未确认记录不会自动重放。若要安全自动恢复，需要接收方在同一事务中按租户、目标会话、调度 ID 和到期时刻去重并返回已持久化回执。

### 计划与工作流兼容性

旧 KV 只读导出需要当前租户的平台管理员权限。会话数据还要求会话存在且所属租户匹配。接口只返回对应业务数据，无法通过参数读取任意键或已挂载目录。导出不会覆盖现有状态、继续旧审批或执行工作流。核对内容后，用当前插件的正常入口重建需要保留的任务。

| 旧记录 | GET 路径 |
|---|---|
| 计划与执行模式 | `/api/v1/p/agistack.plan-todo/sessions/{id}/plan?legacy=1` |
| 待办 | `/api/v1/p/agistack.plan-todo/sessions/{id}/todos?legacy=1` |
| 会话目标 | `/api/v1/p/agistack.orchestration/goals/{id}?legacy=1` |
| 已注册的工作流定义 | `/api/v1/p/agistack.workflows/workflows?legacy=1` |

- `POST /api/v1/p/agistack.plan-todo/sessions/{id}/plan/approve` 需要显式 `approve` 布尔值和当前计划 `version`。字段缺失或类型不符返回 400，过期或重复决定返回 409。待审计划保持只读。
- 工作流进入 `awaiting_approval` 后，调用方保存 `run_id`、`session_id` 及各审批步骤 `output` 中的 `approval_call_id`。在 `POST /api/v1/p/agistack.workflows/workflows/{id}/run` 中提交 `{"session_id":"原会话","decision":{"run_id":"原运行 ID","approval_call_id":"待审步骤 ID","approve":true}}`。拒绝使用 `false`。主体、会话、工作区或定义变化后，原决定不能继续执行。多个并行审批均通过后才继续下一步。重启时仅加载最近 50 次运行，旧版未保存断点的运行无法续跑。
- [实包回归](../tests/e2e/plugin_tasks.mjs) 使用临时密钥签名，覆盖同租户不同用户、旧状态重复认领、资料分页、调度重启、计划拒绝、嵌套审批和两条委托通道。内部 Agent 和 Bot 使用本地模拟模型，外部 ACP 启动独立 Host 进程。

## 权限与事务边界

业务代码只处理 Bot 状态、去重、任务和日志分类。插件端拿到的 `ScopedJournal` 由宿主绑定插件 ID。普通路由通过 `routes_register_journal` 在回调前绑定认证主体。未绑定的调度器不能直接读写某个账户。只有存储中已经到期的记录能产生后台工作凭据。凭据按插件实例、租户和用户隔离，不能再次绑定。租户与用户不会从消息正文中提取。

后台以 `(due, tenant, owner)` 游标每次扫描最多 128 项。身份端口复核当前成员与角色，再检查插件及用户权限。失效账户不推进例行计划，其他有效账户可继续领取。授权恢复后，错过的多个时点按原日程合并补执行一次。新启用的提供者可唤醒积压工作，缺少所需能力时采用 200 毫秒到 2 秒的有界轮询。启动时给可选工具目录 5 秒准备时间，此后单纯对话可继续进行，每次实际调用工具仍需通过授权和可用性检查。

`compare_and_append` 在事务里检查账户版本，更新状态并追加日志。工作进程还要匹配任务的租约标识与到期时间，原生适配器在提交前再次核验权限和数据库时间。读取、模型调用、外部委派以及用户审批期间不持有事务。失租后可重新领取只读推理。已发出的委派优先查询原结果。未知结果的写操作保留待核实状态，避免重复写入。插件卸载后旧的路由和工作凭据失效。

## 未读计数的迁移与开销

[未读投影](../crates/bot-runtime/src/unread.rs)存放在 `plugin_journal_state.body` 的 `unread` 字段。每个会话保存最新通知序号，并按通知产生时的来源 Bot 分开计数。SQLite 和 PostgreSQL 沿用现有表和索引，无需为该字段升级数据库版本。

- 新账户从空计数开始。旧账户缺少字段时，首次读取或更新按每页 256 条扫描该账户的 `notice`，只统计高于各会话已读游标的记录。尚未独立入库的旧事件随迁移一并计数。写入前按账户版本复核，遇到并发写入就重新读取。重建在请求内完成，首个请求要承担扫描成本。中途中断可从原有日志重建。
- 新通知、计数、已读游标和已读通知清理在[同一次条件提交](../crates/bot-runtime/src/store.rs)内生效。部分已读只查本会话从旧游标之后到新游标为止的通知。读到该会话最新通知可直接清空计数。旧标签页回写更小的游标不会重复扣减。静音只改变查询时的汇总，解除静音可恢复尚未读到的通知。
- [SQLite 回归用例](../crates/bot-runtime/src/sync_tests.rs)把 10,000 条旧通知交错分到三个会话和两个来源。首次重建实际读取了 40 页通知，接着三次 `/status` 对应的 Runtime 调用合计读取 0 页通知。两次部分已读分别读取 2 页和 12 页，旧游标回写和整会话已读均为 0 页。这里统计日志分页调用。每次状态查询仍需加载账户正文、检查等待审批的任务并按静音设置汇总，耗时取决于账户规模。

## PostgreSQL 上的委派归属

当 [PgJournal](../crates/storage-pg/src/journal.rs) 标记同一个数据库可由多个调度器使用时，每个运行中的 Bot 调度器分配独立实例 ID。[执行归属](../crates/bot-runtime/src/worker/ownership.rs)存入账户内的任务记录 `bridge_owner`，含实例、代次和心跳。现有数据库结构无需修改。SQLite 的单机调度不启用该等待窗口。

- 任务因并发限制排队时仍可交给其他实例。首次实际领取桥接工作时才登记归属。每次领取和提交更新心跳。普通轮询间隔为 500 毫秒，对端审批期间为 2 秒。
- 在 B 上提交的取消、审批和追加先写入共享日志。持有执行句柄的 A 领取下一步控制工作。B 能读取任务进度，不能在 A 的心跳有效期内向自己的空桥发送轮询或控制。普通 Bot 推理与审批后的本地文件写回仍按工作租约调度。
- 工作已到期且心跳至少 8 秒未刷新时，其他调度器可递增代次并按原执行键查询。尚未到期的桥接工作租约有效期为 16 秒。旧代次或失效租约的完成回调无法提交。接管不重发启动和审批，不能核实的结果进入待核实状态。

**部署时请先停止所有旧版调度器，再启动新版。** 共用同一数据库的调度器必须同时支持此字段。旧进程可能忽略或在回写时丢弃执行归属、未读投影或委派范围。旧客户端可继续使用原有快照，服务端混合版本不具备上述保证。各 Host 应保持时钟同步，过长的调度暂停可能触发提前核对。远端无法接管另一个进程的活句柄。

[双运行时测试](../crates/bot-runtime/src/replies_tests/ownership.rs)使用两个独立的 PostgreSQL 连接池、调度器及脚本桥。覆盖在 B 取消、A 执行，停止 A 并模拟心跳到期后 B 只发出一次查询，以及旧完成回调失效。

## 增量同步与旧客户端

[插件路由](../plugins/agistack.bot/backend/src/plugin.rs)以 `/api/v1/p/agistack.bot` 为前缀，要求当前主体具有 `agistack.bot:use`。首次 `GET /snapshot` 读取最近 96 条事件、最近 64 个可淘汰终态和活动任务树。恢复增量时，`event` 和 `summary` 共用一条按序分页的查询，每页最多 256 行。页满时只推进到该页最后一行，热任务也只合入该页覆盖的版本。

| 请求 | 返回与处理 |
|---|---|
| `GET /events?after=R` | 兼容旧版 `BotSnapshot`，保留定义和群组，省略 `has_more`。`after=0` 从日志开头补读 |
| `GET /events?after=R&page=1&wait_ms=1500` | 显式启用分页提示。修订号相同且等待结束仍无变化时返回原修订号、四个空数组和 `has_more=false`，客户端保留原配置。修订号变小时重新获取快照 |
| `GET /history?conversation_id=C&before=S` | 取序号小于 S 的最近 50 条消息，按时间正序返回。省略 S 时从最新一页开始 |
| `GET /history?kind=tasks&conversation_id=C&before=S` | 取序号小于 S 的最多 20 条终态摘要，按时间倒序返回。下页传本页最后一条的 `seq`。历史详情只读，控制消息在任务列表中过滤 |

短时等待仅在修订号相同时生效。省略 `wait_ms` 则立即返回，最大等待 5 秒。[进程内唤醒](../crates/bot-runtime/src/wakeups.rs)按租户和用户隔离，发生在提交成功后。等待时不占用数据库事务。超时或收到信号后重新读取受权日志，路由返回前复核身份与授权。其他 Host 的提交依靠超时补读。客户端无需全局事件查看权限。

[共享客户端](../plugins/agistack.bot/ui/src/client.ts)每批连续合并最多四页，有后续页时让出一次事件循环再读。可见页面自动核对时，执行中请求等待 1.5 秒，空闲等待 5 秒。旧 Host 未提供分页标志时沿用定时轮询。断线重试沿用已成功合并的游标，切换账号和撤权会清空旧视图。

客户端保留活动树、待核实任务和相应待办消息，另外缓存最近 256 个终态和 512 条事件。这些上限按条数计算，活动树和消息正文大小仍影响内存。[对话与协作记录](../plugins/agistack.bot/ui/src/timeline.ts)各保留最多 300 条。持续更新可能挤出阅读位置时，界面保留当前窗口，点击「跳到最新消息」重新取最新页。查看旧任务可打开「任务历史」。加载历史本身不会提交已读，只有实际显示在前台对话视口内的消息才能推进已读游标。

## 回归测试

```sh
cargo test -p agistack-storage-sqlite --test scoped_journal
cargo test -p agistack-bot-runtime
pnpm --dir apps/web exec vitest run src/plugins/bot
cargo build -p agistack-host
python3 -B tests/bot_http.py --host target/debug/agistack-host
cargo test -p agistack-storage-pg --test scoped_journal -- --ignored
cargo test -p agistack-bot-runtime -- --ignored
```

后两条分别使用 `TEST_DATABASE_URL` 和 `BOT_TEST_PG`，应指向专用的临时 PostgreSQL 数据库。前者在独立 schema 测试旧表迁移、私有会话与分页过滤。后者会在指定数据库中运行迁移及并发、例行任务和历史查询测试。
