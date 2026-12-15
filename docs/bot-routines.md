# Bot 例行任务和主动汇报

在 [Bot 工作区](bots.md) 选择私人 Bot 或群组，打开右侧 **动态 → 例行任务**。

私人聊天支持直接指定相对延迟和提醒原文，例如「允许使用提醒功能，十分钟后只在这里发一次『检查清单』」。若同时禁止工具，Bot 应先请求澄清。可用同一聊天中的新消息明确授权并重述提醒。只发送请求中已有的原文，延迟范围为 5 秒至 365 天。到期无需再调用模型，手动提前执行也会用完这一次。编辑不会把提醒转换成可执行工作流。已执行的记录保留供核对，可以移除。排期和消息送进聊天分别记录，送达不能证明用户已读。

- **新建例行任务** 可以填写具体指令，例如「核对本周注册数据并标出缺失项」。每次运行都遵守 Bot 当前的工作目录、工具、网络与审批授权。等待审批时可照常发送其他消息。
- **新建主动汇报** 可以选择每日或每周，按需补充汇报重点。Bot 根据本对话的任务记录汇总已完成工作、未完成事项、阻塞与需要用户决定的事项。汇报不调用工具、不进行委派，也不会改变其他任务。
- **保存后启用** 默认不勾选。可先用 **立即运行** 验证效果，然后恢复计划。手动运行不会打开定时开关，也不会改变原定的下一次触发时间。
- **暂停** 和 **移除** 仅影响以后的调度。已发起的任务保留在原对话中，需要停止时在任务详情取消。点击计划的 **运行历史** 查看状态、结果和审批。

## 执行与恢复

Web 客户端关闭后，只要当前 Host 还在运行，Bot 就会继续处理任务。桌面 Host 退出或 Bot 插件卸载后调度暂停。重启时，已启用计划错过的多次触发合并为一次。主动暂停后再恢复，则从恢复时刻计算下次触发。

同一个计划的两次运行不会重叠。若前一次仍等待用户、审批或结果核对，下一次触发会等到它结束。间隔计划以创建时刻为基准，不因延迟而持续漂移。群组更换主持或主持 Bot 在触发时不可用时，计划暂停并记录原因。更换主持后需要检查计划、重新保存并启用。

主动汇报默认回顾最近一天或一周。如果当前任务快照中有成功汇报，则从上一份成功汇报开始运行的时刻继续计算，并包含仍未完成的工作。Bot 从当前任务快照中提取最多 24 条明细，优先保留未完成事项，并受上下文预算限制。更早的归档任务可手动查看。进度追问和其他控制消息不作为独立工作汇总。

## 定时规则与接口

使用当前用户的宿主身份访问 `/api/v1/p/agistack.bot` 下的接口。使用 `GET /routines` 查询计划列表与当前版本，用 `POST /routines/save` 新建或编辑，用 `POST /routines/control` 管理已有计划。每个用户最多 128 个计划。

运行历史会合并 `/snapshot` 和 `/events` 中带 `routine_id` 的实时任务及 `GET /runs?routine_id=<id>` 返回的结束记录。历史接口按序号倒序每页返回最多 20 个 `{seq, task}`，下一页追加 `&before=<末条序号>`。客户端按任务 ID 去重，优先保留实时状态。点击更早的归档任务可展开只读结果。

创建每周一上午 9 点的停用汇报时提交以下内容，将 `bot:<id>` 替换成相应的 Bot 或 `room:<id>` 群组。

```json
{
  "conversation_id": "bot:<id>",
  "name": "每周数据核对",
  "report": true,
  "objective": "突出待验证结果和需要审批的工作",
  "enabled": false,
  "schedule": {
    "kind": "weekly",
    "weekdays": [1],
    "time": "09:00",
    "time_zone": "Asia/Shanghai"
  }
}
```

| schedule.kind | 字段与行为 |
|---|---|
| `once` | `date` 使用 YYYY-MM-DD，另填 `time` 和 `time_zone`，自动触发一次后标记 `exhausted` |
| `interval` | `minutes` 为正整数 |
| `daily` | `time` 和 `time_zone` |
| `weekly` | 增加 `weekdays`，1 为周一，7 为周日 |
| `monthly` | 增加 `day`，范围 1 到 31，当月缺少该日期时跳过 |
| `cron` | `expression` 是五段 Cron 表达式，另填 `time_zone` |

使用 IANA 时区名称和 24 小时制。重复计划遇夏令时缺失时刻跳过，遇重复时刻只执行较早的一次。修改已有计划需带上返回的 `id` 和 `version`。控制接口接受这两个字段以及 `action`，可选 `run`、`pause`、`resume`、`remove`。版本冲突时返回 409，先刷新列表核对运行记录，避免重复发起任务。

## 第二轮 Stitch 设计

沿用 [Quiet Studio 项目](https://stitch.google.com/projects/7020733713911377583)，仅使用虚构的转化率场景生成。六组屏幕直链如下。

| 设计 | 展示方式 |
|---|---|
| [创建与首次引导](https://stitch.google.com/projects/7020733713911377583?node-id=cccff14e624a472e99b812fbac461227) | 浅色桌面 |
| [用途和权限](https://stitch.google.com/projects/7020733713911377583?node-id=e481ad9d824248c9836751e1cf7abc16) | 深色桌面 |
| [动态与汇报](https://stitch.google.com/projects/7020733713911377583?node-id=6a7323298ce9434b97517d318a41ad29) | 浅色桌面 |
| [委派与只读交流](https://stitch.google.com/projects/7020733713911377583?node-id=f99bd83841fb40a6b1b4c9d1d424ca1f) | 深色桌面 |
| [例行任务与周报](https://stitch.google.com/projects/7020733713911377583?node-id=d646d80404c24e2da473eb0ba5484bb1) | 浅色桌面 |
| [资料库与来源](https://stitch.google.com/projects/7020733713911377583?node-id=af762d92446c4aeda2ef93349429a7f6) | 深色窄屏 |

## 自动化验收

```sh
cargo test -p agistack-bot-runtime --lib routines
cargo test -p agistack-bot-runtime --test routines
npm --prefix apps/web run test -- src/plugins/bot/Routines.test.tsx
```

可用 `BOT_TEST_PG` 指向专用临时 PostgreSQL，运行 `cargo test -p agistack-bot-runtime --test routines -- --include-ignored`。不要使用生产数据库。

重启验证使用独立临时 SQLite 目录。脚本创建一次性任务，在触发前关闭真实桌面 Host。跨过触发时间后第一次重启应自动补跑，第二次重启应保留同一任务、回执与归档序号，模型仅调用一次。

```sh
cargo build -p agistack-host
python3 -B tests/bot_routine_restart.py
```

真实客户端脚本使用隔离的临时 Host、浏览器配置、SQLite、内置 Agent 和两个 ACP 子进程。上述重启验证和客户端测试的模型响应均由 `tests/bot_http.py` 的本地 SSE 服务生成。先构建 Host、Web 和 Electron，并确保可从 Node 解析 Playwright 和配套 Chromium。可以用 `BOT_SCREENSHOTS` 指定截图输出目录。

```sh
npm --prefix apps/web run build
npm --prefix apps/desktop run build
pw=$(mktemp -d)
npm install --prefix "$pw" --no-save playwright@1.58.2
"$pw/node_modules/.bin/playwright" install chromium
NODE_PATH="$pw/node_modules" node tests/bot_ui.cjs both
```
