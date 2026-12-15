# AGI Stack Bot 工作区

启动 Web 或桌面客户端，在任意页面右上角点击 **Bot**。新建时只需输入名称，头像缩写和用途可选。创建后直接进入私人对话，默认使用系统模型，不绑定目录。通过「模板与高级设置」可配置技能、记忆和上下文窗口，也可以先写用途，让模型建议角色、技能与连接。高级设置中的首次介绍可选，建议不会自动授予执行权限。模型可以沿用已配置的默认模型，也可以针对单个 Bot 选择。推理服务必须支持结构化工具调用，离线回显模型只适合检查连接。

1. 先创建两位 Bot，例如「研究主持」与「数据分析」。为每位设置指令、记忆和技能。在技能编辑区可导入 Markdown 或纯文本资料。技能内容是带来源的参考，不能授予工具、连接或共享权限。用途与行为指令的区别见[上下文设计与实测](bot-context-comparison.md)。
2. 在管理页创建群组，选择主持和成员。群组允许成员在群内互相委派。私聊中能联系的其他 Bot 和 Agent 由每个 Bot 的协作目标单独决定。
3. 在消息中用 `@` 指定参与者。输入新问题可以并行处理，点回复或从任务详情补充要求可以明确关联原任务。右侧面板显示动态、父子任务、审批和历史交付物。
4. 在 **权限** 中选择工作区和审批方式。新建 Bot 默认不绑定目录，选中目录后默认在操作前询问。创建完成后，选择左侧的 **连接**，按需添加协作对象、MCP 工具、联网和公开链接。模型建议仅在当前工作区会话中标注，需手动启用。详见[工作区和审批](bot-tools.md#授权与审批)及[内置 Agent 与外部 ACP](bot-bridges.md)。
5. 在动态中创建[例行任务或主动汇报](bot-routines.md)，核对时区和下次执行时间。周报和日报默认关闭。
6. 点击聊天里的委派记录，查看独立的只读交流。有关何时显示进度、如何验收和确认取消，参见[回复与协作](bot-coordination.md)及[Grok Bot 实测](bot-grok-observations.md)。

## 以两位 Bot 复核代码

给主持和复核分别设置只读目录，在主持的「连接」中允许联系复核。发送“请复核先查第一份文件，收到结论后你再核对第二份文件。标出行号与缺少的证据”。如果只需单个 Bot 临时查阅文件，可在未绑定目录的私人对话中选择[仅本次只读](bot-tools.md#工作目录)。

- 点击发出记录查看委派原文，点击收到记录查看对应回复。用交流页的下拉框查看同一对参与者的其他委派。按 Esc、Alt + 左方向键或 Command + [ 返回对话。焦点在原入口时，Alt + 右方向键或 Command + ] 可重新打开交流。
- 在右侧任务详情展开读取记录，对照申请、工具返回、交给 Bot 和进入模型的行段。回答中的引用不能单独证明文件已读。
- Bot 追问时，在输入框直接回答即可。例如它问“只看第一份，还是按默认方案两份都看”，直接发“两份都看”。中途也可以插问其他问题。若回答可能对应多项工作，选择要补充的那一项。也可用原消息旁的回复图标明确指定。
- 右侧动态汇总需要你处理的事项，任务树可查看每项复核，资料库可按来源筛选。审批、上下文过长和未知结果有独立操作，聊天中的普通确认不会替代这些操作。
- 输入区的「安排例行任务」只预填草稿。先处理已有草稿，再编辑并发送安排。自动汇报须单独启用。

部署或升级前，请阅读[零特权架构与验证范围](bot-zero-priv.md)。

## 独立性和生命周期

`cloud` 和 `desktop` 配置默认加载 `agistack.bot`、`agistack.bot-agent-bridge` 和 `agistack.bot-acp`。各插件遵循 Schema v2，Bot 只使用模型、工具和通信协议。停用内置 Agent 后，对应目标从能力列表消失，独立 Bot 和其他适配器仍可工作。宿主保持运行时，退出 Bot 工作区不会停止后台任务。停止宿主会暂停调度，重新启动后从持久化队列恢复。

Host 按启动预检选择存储。桌面端与显式本地回环开发环境使用开启 WAL 的 SQLite `agistack.db`，云端复用 Host 已连接的 PostgreSQL 池。Bot 通过 `ScopedJournal` 读写按插件、租户和用户隔离的状态及分页日志。收件、消息、租约、审批、可选首次介绍和回执在同一事务中提交。跨进程竞争时按版本重新读取并更新，模型和工具调用期间不持有数据库事务。升级步骤及恢复语义见[事务存储与权限迁移](bot-storage.md)。

首次读取或更新旧版历史时，将事件、消息回执、已结束任务和交付物迁入分页日志，根据原审计记录识别追问、补充和取消。调度记录保留活动任务树、最近 64 个可归档任务及最近 96 条事件。长历史、旧回执、运行记录、资料正文和版本均可按作用域索引访问，历史回复可按任务 ID 重新关联。客户端通过最近快照恢复页面，断线后按游标分页补齐。

- 对话按 Bot 或群组隔离。每次请求保留创建时的配置快照，实际调用时重新核验用户、插件、目录和工具授权。
- 主持 Bot 按结构化决策分工，子任务只接收委派目标和自己的上下文。完成后由主持检查结果、继续分工或交付。单次最多委派 8 项，每个根请求最多 64 项，限制嵌套深度并阻止循环。
- 工作进程通过租约领取任务，只有当前持有者能提交结果。失去租约后可以重新领取模型推理，旧执行者的迟到回复会被丢弃。单个 Bot 任务没有累计 token、总时长和固定步数上限。模型服务商仍按实际使用计费，用户可以随时取消。执行结果不明的写入或外部操作进入待确认。核对实际结果后填写确认内容再继续，取消不会回滚已执行的操作。
- 权限收紧立即生效。扩大权限仅影响新任务，待审批的操作不会因此自动获批。工作区或工具提供方的绑定变化后，原有自动授权会失效。核对变更后可在「权限」中重新选择「自动执行」并保存。
- 卸载插件会终止调度、注销路由与界面入口。重新启用后保留历史和待处理工作。

## 资料和交付物

私聊资料库支持新建页面、导入 UTF-8 文本文件以及手动保存公开 HTTPS 引用。每份正文上限为 128 KiB。引用需为 Bot 单独打开 `allow_public_links` 权限，采用公开域名和标准 HTTPS 端口，禁止 URL 账号密码、内网、保留地址与跳转。避免使用含签名或访问凭证的链接。刷新时再次检查授权和版本，保留旧快照。列表只传标题、来源、时间、摘要、版本与摘要哈希等元数据，预览时按指定版本取正文。

Bot 可以在通过验收的私聊根任务中生成页面或文本文件，和最终回复一起提交。此操作只生成资料库记录，写入工作区仍遵循所选审批方式。该 Bot 的私聊主任务按受理时的资料版本和 ID 去重，每页最多 16 项。优先提供前几项摘录，再按需读取指定版本和字符位置，每段最多 1,536 个字符。资料内容始终标记为不可信参考数据。资料权限与终端网络授权分开。

群组可查看本会话交付物。群组与其他 Bot 委派的子任务不会自动加载私人资料摘录。撤销链接导入会阻止新抓取，保留已保存的版本。交付物只收录已验收的主任务结果。控制消息、子任务结果和初始化问候不会生成额外交付物。

## 客户端接口

所有下列路径均在 `/api/v1/p/agistack.bot` 下，使用现有宿主认证和 `agistack.bot:use` 权限。用户、租户和发送方来自已认证身份。客户端类型由 [Bot Protocol](../crates/bot-protocol/src/lib.rs) 通过 `make export-ts` 生成。

| 操作 | 用法 |
|---|---|
| `POST /bots`、`POST /rooms` | 创建时 ID 留空，更新携带当前版本，版本冲突返回 409 |
| `GET /capabilities`、`GET /directories?path=.` | 查询当前允许的工具、Agent、工作区和相对子目录 |
| `POST /messages` | 以稳定的 `message_id` 作为幂等键，持久化后返回 202、消息 ID、请求 ID 和任务 ID。相同键与不同正文冲突时返回 409 |
| `GET /snapshot`、`GET /events?after=N` | 首次获取近期快照，后续按 revision 合并。断线补读每页最多 256 条历史事件及结束任务记录，显式 after=0 从头补读。定义和群组为完整列表 |
| `POST /suggest` | 传入含 description 的 Bot 定义。返回可编辑草稿，不保存配置 |
| `GET /history?conversation_id=…`、`GET /exchange?task_id=…` | 每页最多 50 条，按序号正序呈现。可同时限定会话和任务 |
| `GET /deliveries?conversation_id=…`、`GET /materials?conversation_id=…` | 交付物或私人 Bot 资料元数据，每页最多 20 条，按序号倒序 |
| `POST /materials/save`、`GET /material?conversation_id=…&id=…&version=…` | 保存 page、file 或 link，传 refresh_id 手动刷新链接。查询不指定 version 时取最新正文 |
| `GET /routines`、`POST /routines/save`、`POST /routines/control`、`GET /runs?routine_id=…` | 管理计划及查询历史，详见[例行任务接口](bot-routines.md) |
| `GET /status` | 未读消息、待审批数和当前游标 |
| `POST /control` | 使用任务 ID 进行 approve、deny、cancel、retry、resolve 或 read。审批需要匹配当前 approval_id。失败任务从根请求明确重试 |

历史、交流、交付物、资料和运行记录都支持 `before`。将本页最小序号传入即可向前翻页。已读控制使用会话 ID 和实际展示到的 `through_seq`，仅向前推进。

一个群组请求的 JSON 示例

```json
{
  "message_id": "example-0001",
  "conversation_id": "room:example-room",
  "mentions": ["example-analyst"],
  "text": "@数据分析 请算出本周与上周的注册转化率，并说明计算过程。"
}
```

私聊使用 `bot:<id>`。新消息通过 `reply_to` 传入任务 ID 以指定补充对象。内部信封的 `reply_to` 指向上一条相关消息。身份、消息、任务和委派 ID 由宿主与运行时关联。`bot.v1.changed` 在后台交付提交后通知事件订阅者，只有版本和游标，漏收时可通过增量接口恢复。现有会话 WebSocket 帧保持不变。

## 外部模型与真实协作验证

参见[模型与网络配置](bot-tools.md)、[Cursor 配置](bot-bridges.md)和[真实联调结果与复测方法](bot-external.md)。

## 设计与验证

[Stitch 项目](https://stitch.google.com/projects/7020733713911377583) 中的[第二轮六组设计](bot-routines.md#第二轮-stitch-设计)覆盖引导、权限、动态、交流、周报和资料。首轮设计也保留在同一项目中。

- [顶栏入口](https://stitch.google.com/projects/7020733713911377583?node-id=fee5c3d83b454dbfaf63ec3380ebe1db) 和 [群组工作区](https://stitch.google.com/projects/7020733713911377583?node-id=01d29151327c4faf8a8fcaf7258462b6)
- [创建 Bot](https://stitch.google.com/projects/7020733713911377583?node-id=f1af63ca8d7b46afb9910f5cce7b78be) 和 [工具授权](https://stitch.google.com/projects/7020733713911377583?node-id=560ac27b0a4947e3a37ff3975d647f14)
- [任务和审批](https://stitch.google.com/projects/7020733713911377583?node-id=70162100d3b24bfa854eb02cf17f83a6) 和 [窄屏资料库](https://stitch.google.com/projects/7020733713911377583?node-id=d6b41674dc83406892670765682cbe7d)

运行核心验证

```sh
cargo test -p agistack-bot-protocol -p agistack-bot-runtime
cargo test -p agistack-host bot_
cargo build -p agistack-host
python3 -B tests/bot_http.py --host target/debug/agistack-host
python3 -B tests/bot_routine_restart.py
make ci
```

HTTP 测试使用脚本化 SSE 服务、真实 Host 和两个 ACP 子进程，默认保留一个 30 秒后台请求。设置指向一次性 PostgreSQL 实例的 `BOT_TEST_PG` 后，运行 `cargo test -p agistack-bot-runtime -- --include-ignored` 可额外验证 PostgreSQL 竞争与恢复。


可选的本机真实模型探测使用已安装的 Ollama 模型，默认 `qwen2.5:1.5b`。先启动本机 Ollama 服务，再运行 `python3 -B tests/bot_ollama.py --model qwen2.5:1.5b`。脚本会为本次测试单独启动桌面 Host，禁用 Agent，提交三条虚构算术问题并打印返回值。请分别检查调用状态、数值及语言。脚本退出仅表示探测结束。
