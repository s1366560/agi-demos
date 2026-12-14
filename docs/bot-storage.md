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

## 权限与事务边界

业务代码只处理 Bot 状态、去重、任务和日志分类。插件端拿到的 `ScopedJournal` 由宿主绑定插件 ID。普通路由通过 `routes_register_journal` 在回调前绑定认证主体。未绑定的调度器不能直接读写某个账户。只有存储中已经到期的记录能产生后台工作凭据。凭据按插件实例、租户和用户隔离，不能再次绑定。租户与用户不会从消息正文中提取。

后台以 `(due, tenant, owner)` 游标每次扫描最多 128 项。身份端口复核当前成员与角色，再检查插件及用户权限。失效账户不推进例行计划，其他有效账户可继续领取。授权恢复后，错过的多个时点按原日程合并补执行一次。新启用的提供者可唤醒积压工作，缺少所需能力时采用 200 毫秒到 2 秒的有界轮询。启动时给可选工具目录 5 秒准备时间，此后单纯对话可继续进行，每次实际调用工具仍需通过授权和可用性检查。

`compare_and_append` 在事务里检查账户版本，更新状态并追加日志。工作进程还要匹配任务的租约标识与到期时间，原生适配器在提交前再次核验权限和数据库时间。读取、模型调用、外部委派以及用户审批期间不持有事务。失租后可重新领取只读推理。已发出的委派优先查询原结果。未知结果的写操作保留待核实状态，避免重复写入。插件卸载后旧的路由和工作凭据失效。

## 回归测试

```sh
cargo test -p agistack-storage-sqlite --test scoped_journal
cargo test -p agistack-bot-runtime
cargo test -p agistack-storage-pg --test scoped_journal -- --ignored
cargo test -p agistack-bot-runtime -- --ignored
```

后两条分别使用 `TEST_DATABASE_URL` 和 `BOT_TEST_PG`，应指向专用的临时 PostgreSQL 数据库。前者在独立 schema 测试旧表迁移、私有会话与分页过滤。后者会在指定数据库中运行迁移及并发、例行任务和历史查询测试。
