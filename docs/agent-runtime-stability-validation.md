# Agent 运行恢复验收记录

## 监督暂停与人工接管

本轮使用隔离的 macOS 工作区、临时签名密钥、客户端用户目录和独立数据库。原桌面会话只做只读核对。原日志只证明第 8 步触发进度检查且未收到有效裁决，两条待执行命令各有一条未派发记录。旧版没有记录故障子码，无法据此判断供应商具体返回了什么。

| 阶段 | 复现方法与判断依据 |
| --- | --- |
| 1　原因与回执 | [监督器](../crates/harness/src/supervisor.rs)检查零次、重复、错误工具和非法裁决。[宿主用例](../apps/host/src/plugins/agent_supervision_tests.rs)构造缺少失败细节、模型指纹及重试记录的旧事件，允许重评，禁止直接跳过。 |
| 2　有界重试 | [第 8 步样例](../crates/core/src/agent/loop_driver/supervision/retry_tests.rs)使用受控时钟和工具计数器核对首次加 5 次、总计 120 秒、退避取消、指导、迟到裁决和重启。重试只访问原评估目标。迟到的指导和子任务通知不能唤醒暂停的任务，指导在接管后生效一次，也不能重置已用的纠偏次数。 |
| 3　接管 | SQLite 重启后并发提交同一决定，核对唯一后继和丢回执恢复。PostgreSQL 两个独立宿主竞争结束和跳过，只有一个决定生效。旧版本、其他用户及未经确认的模型变更均不能越过核对。同一会话两名用户即使提供相同操作编号，服务端也只允许实际发起者接管。 |
| 4　原会话 | [签名客户端测试](../tests/e2e/plugin_supervision_ui.mjs)通过真实 Chrome 和 Electron 运行受控模型，检查重试时停止、补充指导、切换会话、刷新、键盘操作和接管。逐条比对派发事件、工具结果、原始目标、两次指导和实际文件内容。另测重评后要求人工指导、提交指导与直接结束任务。有效的暂停裁决没有跳过按钮。桌面批准新命令后写入一次，云端拒绝新命令后由获准的文件工具写入一次。 |
| 5　委派 | 子任务重启后按原父子绑定核对。真实 Wasmtime 测试覆盖父工具持有实例、子任务同时发现工具。签名包测试将裁决延迟至两次等待结束后，核对 `active`、`pending`、`awaiting_human` 指向同一任务且只有一条创建记录。Bot 和 ACP 无真实审批时保留待处理状态。设备丢回执、断开、错配和重连均按原任务查询，不切回本地执行。 |
| 6　后台 | [工作流联测](../apps/host/src/plugins/workflow_intervention_tests.rs)与[定时任务联测](../apps/host/src/plugins/shared_recovery_tests.rs)核对 SQLite 重启、双宿主交接和原触发编号。签名工作流在已批准的 Agent 步骤内退出，重启后重交原决定和主动核对均未增加模型请求，成功分支保持原值。另用隔离 PostgreSQL 延迟写入，观察同一次运行的回执版本由 3 变为 4。旧请求返回 409，核对后显式结束，原消息仍只有一条。 |
| 7　发行兼容 | 逐包比较 22 个 Wasm 产物，其中 8 个变化，另为 Browser 和 LSP 两个原生程序包更新版本。安装、升级和回退均使用临时签名包。未发布到插件市场，也未替换在用客户端。 |

### 本轮客户端验收结果

- 取旧会话的两份隔离快照，用受控模型验证。首次暂停时，确认全局模型后重评两次只产生一次续跑。后续已有独立输入和工具超时记录时，旧重评返回 409，最新操作可核实结果，独立新消息能正常完成。两条路径均未重放旧命令。
- 补充并发回归，覆盖同一会话中两位用户从同一日志位置提交同名操作、旧格式 SQLite 重启、结束或停止时的迟到指导、子任务通知与独立输入的归属。结束后的旧指导在重新打开会话后也不会出现在新任务中。
- `make build` 和 `make ci` 通过。严格 Clippy、TypeScript、8 项架构检查、348 个生成类型、Wasm、QuickJS 和编译基准均通过。Web 共 753 项通过，另跑 Agent Runtime UI 共 64 项通过。生产 JavaScript 压缩后为 279,767 字节，200 轮 SQLite 回放中位耗时为 1.36 毫秒。
- `make test-plugin-sessions` 最后一轮 8/8，含真实 PostgreSQL、MinIO 和 SQLite。早先一次 PostgreSQL 计划升级用例在查询安装版本时收到版本冲突，独立空库全套复跑通过。自动化早先一次 ACP 控制请求遇到旧版本拒绝，单独复跑和整组复跑均通过。两种冲突的保护逻辑均保留。
- 真实 Chrome 和 macOS Electron 分别验证已加载 LLM Router 0.3.3、Agent Runtime 0.3.4 和 Tools Workspace 0.3.1。两端均从第 8 步开始，重试期间停止时没有新一轮生成，耗尽后可跳过一次。另一路径重评收到有效暂停，填写指导后继续。直接结束并重新加载后，仍显示「任务已结束」。
- `make test-plugin-clients` 首轮通过 28/30，首次安装和多面板升级在类型尚未同步时编译失败。完成导出后，分别复跑 `plugin_first_boot_ui.mjs` 和 `plugin_records_upgrade_ui.mjs`，均通过。这里是分次验收结果。
- `make test-plugin-automation` 最后一轮 8/8。覆盖 ACP 同一审批重复提交、Bot 与委派、定时任务、子任务和工作流。定时任务的旧版接口仍限制管理员，本人核对入口只显示获授权的运行。SQLite 与 PostgreSQL 各重复核对了 20 次定时任务接管。

### 复跑与边界

- 运行 `make build`、`make ci`、`make test-plugin-clients`、`make test-plugin-sessions`、`make test-plugin-automation`。只复跑截图路径可用 `node --test --test-concurrency=1 tests/e2e/plugin_supervision_ui.mjs`。
- 宿主数据库联测使用独立空库 `AGISTACK_AGENT_TEST_DATABASE_URL`，运行 `cargo test --locked -p agistack-host --bin agistack-host -- --ignored --test-threads=1 postgres_receipts_survive_host_restart shared_recovery_tests postgres_supervision_contention`。本轮真实 PostgreSQL 16 共 7 项通过。对另一空库设置 `TEST_DATABASE_URL`，运行 `cargo test --locked -p agistack-storage-pg --test scoped_journal --test pg_contract_parity -- --ignored --test-threads=1`，共 13 项通过。Cloud Edge 使用独立 `AGISTACK_EDGE_TEST_DATABASE_URL`，含 PostgreSQL 的 12 项通过。
- 真实供应商验证独立于客户端故障注入。用 `live_supervisor_structured_synthetic_verdict` 向 `deepseek/deepseek-flash` 发送合成的 8 步记录，首次即收到合法结构化裁决，输出 200 tokens。该测试没有发送原用户会话，单次成功也不能说明旧请求失败的具体原因。

长历史测试 `supervision_reads_only_the_owned_tail_of_long_history` 在 20,004 条事件中读取末尾停点 1,000 次，调试构建一次实测用时约 14 毫秒。此数据只包含已载入日志的停点识别，不含磁盘、网络或完整接口耗时。

### 安装与回退

先部署兼容旧回执的宿主，再成套更新前端与签名插件。Agent Runtime、Orchestration、Subagent Team、Workflows、Browser、LSP 为 0.3.4，LLM Router 为 0.3.3，Bot ACP、Bot Agent Bridge 为 0.3.2，Cloud Edge 为 0.2.3。确认加载版本后，在原会话核对回执并按[恢复说明](recovery.md#监督评估和人工接管)操作。没有可验证的任务归属或旧宿主没有授权动作时，只能核对。

回退时停止新增接管，等执行者退出或释放租约，先核对在途写入。成套恢复能够读取现有数据的宿主、前端和插件，保留 SQLite v12、工作流决定回执、会话日志、安装账本、Vault 和升级凭据。旧版本不认识的暂停继续保留为待核实，不自动重发。

## 混跑与安装提交中断

- [旧协议并发写入](../crates/storage-pg/tests/pg_contract_parity/mixed_workflow.rs)用独立 PostgreSQL 连接池发送缺少准入字段的请求，检查首次写入与淘汰只能有一个成功，失败不推进归属版本。另测无项目记录、其他项目隔离、迟到的旧安装和原发布者断开连接。
- [签名安装故障注入](../crates/plugins/src/lifecycle/install/intent/tests/policy_crash.rs)使用临时密钥、两个本地目录及真实 PostgreSQL。安装、淘汰旧版和卸载分别在共享策略预提交、写入补丁、替换账本、共享策略结算后让测试子进程直接退出。12 种组合均检查另一实例能否认领，随后重建管理器两次，核对版本、授权补丁修订号及策略状态。另测账本字节不匹配时保留凭据并拒绝新写入。
- 复跑时为每组测试指定独立空库 `TEST_DATABASE_URL`。分别运行 `cargo test --workspace --test pg_contract_parity -- --ignored` 和 `cargo test --workspace --lib postgres_policy_publication_recovers_on_restart -- --ignored`。不得指向业务库。

## 同步 #210 后的合并前复核

基线为 `f85a11b93`。以下记录使用隔离数据和受控模型，历史轮次的测试结果保留在下方。最新提交的 GitHub 检查和联合验收见 [PR #209](https://github.com/s1366560/agi-demos/pull/209)。

| 阶段 | 核对内容 |
| --- | --- |
| 01 | 强制交错父操作终态和后继预约。先完成的预约保留原编号，父回执先更新时拒绝旧版本的新预约。丢失响应后的重取仍核对身份和原会话。 |
| 02 | 同一步调用编号重复时整批拒绝，旧日志按调用顺序恢复结果。只有宿主可证明只读的工具可并发。派发意图或结果落盘失败时不再启动下一笔写入。 |
| 03 | 用模拟时钟让预约持久化耗尽首个窗口。过期请求不访问提供方，失败事件仍然保留，后续尝试受原共享时间和次数约束。 |
| 04 | 核对监督纠正次数、取消和未派发调用的结算。保留 #210 的按显示轮次取消和服务端轮次核验。 |
| 05 | 临时 PostgreSQL 逐项新库 32/32。首次工作流认领与淘汰使用同一策略记录互斥，另跑 10 轮事务竞争。签名生命周期测试用可控存储端口模拟预检查后才出现的远端断点。 |
| 06 | 升级重启每次扫描最多并发恢复 8 个任务，执行前重查恢复凭据。单核与 3 个竞争进程下，两个独立会话的重启测试通过 20/20，Bot 调度公平性通过 10/10。该测试不代表模型吞吐量。 |
| 07 | 分别从干净的构建目录对比 21 个 Wasm 产物。14 个相同，变更包为 Agent Runtime 0.3.3、Cloud Edge 0.2.2、LLM Router、Orchestration、PTC Wasm、Subagent Team 和 Workflows 0.3.2。仅对比本地构建，未发布。 |

回退前停止所有共享写入者，保留原会话、安装账本、升级凭据和日志。迁移 0009 和 0010 在共享库拦截旧格式写入与未决策略覆盖。混跑测试使用独立连接池和旧格式请求，不包含完整旧版二进制。数据库提交和安装目录切换之间退出的处理见[共享工作流与签名版本](recovery.md#共享工作流与签名版本)。外部执行缺少独立回执时仍须核实，不因升级或回退而放行重放。

## 历史验收

基线为 `37f3b0c8f`（#208）。执行环境是隔离的 Linux Cloud 工作区，客户端使用临时配置，模型由测试脚本控制。协议和操作方法见[会话恢复](recovery.md)。下列验证不能替代原生 macOS 或外部服务验收。

## 同步 #206 至 #208 后的复核

- **01–02** 保留会话和操作归属、断点版本、后继预约及工具派发证据。HTTP 消息受理后继续持有原执行权限，客户端断开不会取消已受理操作。过期断点不能清除另一份待审批记录。共享数据库取得锁后再按数据库时钟检查租约。
- **03–04** 检查模型尝试总预算、部分响应、撤权及取消回归。生成尝试与监督调整分别记录。监督不可用时保留进度。同步 #207 的流式文本分片修复。
- **05** 按项目使用共享调度记录。未决派发只阻止同一计划重复启动。工作流区分原始输入与恢复编号。远端确认接单后只按原任务核实终态，原设备无法证明结果时保持待核实。远端回执不包含正文镜像。
- **06** 支持并行的签名插件由旧租约执行在途请求，发布后新请求使用新版本。串行版本在持久化的安全点暂停，宿主重启按安装凭据核对。旧版契约只保留原权限。覆盖 #208 的 Agent 0.3.1 和 #206 的 0.3.0，两者都没有继续路由。只授权 UI 迁移不能为工作流追加日志权限。
- **07** 同一组双客户端测试分别覆盖串行和并行升级。两个独立 Electron 进程使用临时配置和同一宿主。模型由本机脚本控制，工作区写入、系统编译、杀进程、重新启动、界面点击和签名安装均真实执行。升级崩溃测试中的目标版已发布窗口借助暂存和恢复原凭据构造。

按相同 SDK 路径重映射和 release 配置与 #208 对比，21 个 Wasm 中 14 个逐字节一致。发生变化的包为 Orchestration、Workflows、Subagent Team、PTC Wasm（均为 0.3.1）、Agent Runtime 和 LLM Router（均为 0.3.2） 和 Cloud Edge 0.2.2。未访问线上包做等价性认证，未发布。

### 最新基线实测

| 范围 | 实测结果 |
| --- | --- |
| 完整 CI | 在代码提交 `30b87d2c6` 上执行 `make ci`，退出码 0。严格 Clippy、类型、架构 8 项、Wasm32、工作区测试、release 基准和生产构建通过。JS gzip 合计 278,483 字节，上限 512,000 字节 |
| 基准 | 200 轮 SQLite 回放中位数 1.89 ms，零拷贝分叉 0.16 ms，回放基准进程 VmRSS 5.79 MiB。64 个请求在途时，1000 次并行版本发布的 P95 为 223.99 µs。仅代表本次云端测试环境 |
| Rust 与 Web | 宿主主测试集 193 项通过、13 项默认忽略。Web 127 个文件 692 项全部通过，QuickJS 通过。另用本地稳定工具链编译 LLM Router Wasm，显式运行回环 SSE 空闲超时测试通过。13 项中的 8 项数据库测试见 PostgreSQL 行，余下 SDK 独立构建、源码清单和两个 Docker 场景本次未复跑 |
| 接口 | `make export-ts` 和 CI 的重复导出校验覆盖 18 个 crate 的 341 个 DTO。无手改生成文件 |
| PostgreSQL | 临时回环实例，每项使用独立数据库。显式运行 30 项，全部通过。作用域日志 1 项、契约和租约 6 项、插件与会话文档 4 项、宿主 8 项、cloud-edge 2 项、Bot 9 项。包括过期写入者拒写、两台不同数据目录的宿主抢占及接手 |
| 客户端 | `node --test tests/e2e/plugin_ui_upgrade.mjs` 通过 6 个子场景及 1 个父测试。临时密钥、独立源码 A/B、Linux Chromium 及 Xvfb 上的 Electron。串行与并行各一次双客户端竞争，核实不同请求编号、同一后继、单次写入、复用原编译产物、一份报告，两端均收到完成文本 |
| 签名插件 | `plugin_schedule_upgrade.mjs`、`plugin_workflow_upgrade.mjs`、`plugin_subagents.mjs` 均通过。额外覆盖预约前存储故障、已执行后回执丢失、回滚时仍有在途任务、审批分支恢复、私有输入隔离及子任务取消。子任务测试在同步 #208 前执行 |
| 界面 | BotWorkspace 与 ComposerStartup 定向测试 34 项通过。桌面单元 19 项和 Agent 界面 61 项通过。全量 Web 测试也覆盖工作流界面 5 项。历史的完整 CLI、包和客户端套件结果见下文，不并入当前计数 |

首次签名测试暴露 Tokio 栈溢出，已将嵌套的长任务放入堆上，按默认线程栈重跑。签名调度测试两次卡在回滚时的旧任务，修复后停止接单的旧代会等待已取得执行权的任务完成，撤权与关闭仍可中止。旧版工作流 UI 迁移不能授予新增日志权限，使用旧权限和新配置分别验证。

在并行构建、签名打包和多个测试进程争用 CPU 时，Bot 满载公平性、送达核实按钮、首次启动市场搜索框先后出现过等待超时。公平性测试保留原来的 8 秒上限和 80 个独立归属检查，单独连续运行 10 次通过。最终复跑使用单个 Vitest 工作进程，未放宽产品时限或测试断言。高竞争环境仍有计时波动风险。

## 分阶段验证和回退

| 阶段 | 本分支的实现与验证 | 回退时的处理 |
| --- | --- | --- |
| 01 继续 | [后继预约](../plugins/agistack.agent-runtime/backend/src/plugin/operations/resume.rs)按原操作和版本去重。宿主测试覆盖丢失回执、进程重启、并发继续、单条用户输入及会话隔离。 | 停止接受新的继续请求，等当前轮次结束。保留父子回执和会话事件，先查后继再决定下一步。 |
| 02 执行权 | [派发故障测试](../crates/core/tests/dispatch_fence.rs)核对写入次数。Harness 测试核对文件版本、租约释放、子任务回执和取消。PostgreSQL 契约测试覆盖过期写入者和并发接手。 | 先停止写入者，等租约释放。保留派发证据，核实未决外部写入后再开放操作。 |
| 03 模型 | [模拟时间测试](../crates/core/tests/model_retry.rs)覆盖首发和后续尝试总时限、取消以及部分响应。流处理另测缺少终止帧和不完整参数。 | 停止重试等待，保留原始尝试记录。旧版本不能重建新版本的重试预算，切勿批量重新提交。 |
| 04 监督 | [监督逻辑](../crates/core/src/agent/loop_driver/supervision.rs)记录结构化判断和一次调整。受控测试覆盖监督暂停、重启后的原因和取消清理。 | 保留监督事件和工具结果。暂停项等用户补充指令，不能从旧记录推断审批。 |
| 05 入口 | [多宿主测试](../apps/host/src/plugins/shared_recovery_tests.rs)使用不同数据目录、同一临时 PostgreSQL 与工作区，覆盖共享调度、工作流接手和竞争。另测 SQLite 定时任务、工作流、子任务、Bot 和远端派发的部分路径。 | 停止调度器及委派，按原运行编号、触发时间和步骤核对结果。不要把共享记录重新导入本地队列派发。 |
| 06 升级 | [临时签名测试](../tests/e2e/lib/agent_upgrade.mjs)真实构建独立源目录的 Wasm，验证在途替换、激活失败后回滚、撤权和旧回调。另测旧桌面授权及路由权限隔离。 | 回到上一个已验证的签名包及配套宿主。核对授权、工作区和契约，无法确认回滚结果时保持暂停。 |
| 07 联合 | [端到端宿主测试](../apps/host/src/plugins/agent_resume_integration.rs)实际写文件、调用 rustc、启动编译结果、重启进程并竞争恢复。断言写入、编译和报告各一次。 | 停止测试宿主，保留验收记录。生产回退应成套切换 Host、Web 与插件，禁止两个版本同时写同一数据目录。 |

沿用 #206 的 SQLite v12 迁移链，保留 WAL 及 v11 的 `workflow_decision_receipts`。回退前在写入停止后制作一致性备份。成套恢复兼容 v12 的宿主、插件、安装账本和升级凭据。若必须退回 v11，使用升级前快照，并先核对快照后的外部写入。保留 Vault、数据库和授权，不能用删除 WAL 或清空日志来恢复。旧版本可能忽略新增事件，已有未决任务不要交给旧版本自动重放。

## 历史补充验收（`0627925d8`，基线 `8eb3f5a9a`）

- [两个独立客户端](../tests/e2e/lib/resume_clients.mjs)使用 Xvfb、两个 Electron 进程、独立浏览器配置、实际 Web 应用和签名 Agent 插件。测试启动器把同一个桌面宿主交给两个窗口，沿用生产请求校验和主进程 IPC 头注入。受控模型要求工作区工具写入 C 源码，随后由临时 MCP 工具调用系统 `cc`。报告步骤连续六次断连，强杀宿主后重用相同数据目录。
- 两个客户端分别点击同一断点的“继续”。测试在模型首响应前等待另一请求取得同一预约，核对两个请求编号不同、版本相同。安装签名 B，确认先暂停再继续。两端均显示最终文本，历史中只有一次用户输入、两个轮次、一份写入准备记录。源文件的 inode、时间戳和内容保持不变，编译输出未被替换，编译和运行报告各追加一次。单独的宿主回归还在模型栅栏处丢弃 HTTP future，验证已受理的操作仍可完成。
- [升级期间退出](../tests/e2e/lib/upgrade_restart.mjs)在一个操作已保存暂停断点、另一个操作仍等待模型时对宿主发送 SIGKILL。重启检查已安装的签名 A，只接续前者一次。再次安装 B 并重启不会再生成。另测安全模式清除恢复凭据，回正常模式不续跑。目标 B 已安装的时序通过暂移原升级凭据、真实安装 B、再交付原凭据模拟，未修改安装账本。另有安装目录、授权、依赖图和账本核对测试。
- [共享计划](../apps/host/src/plugins/shared_recovery_tests.rs)在隔离的 PostgreSQL 上使用不同本地目录，覆盖 HTTP、Agent 工具、新旧计划和工作流。丢失应答采用预置未决日志模拟。原用户在旧目录查看列表时可接管有原操作和工具证据的旧计划。缺少归属证据的旧记录保持隔离。
- [设备回执](../plugins/agistack.cloud-edge/backend/src/dispatch_recovery_tests.rs)覆盖共享派发、接单、终态及跨宿主路由。设备测试在内存双向通道中用受控命令真实写临时文件。旧设备丢失结果且没有可查回执时继续保留待核实。
- 额外运行默认忽略的 Docker ACP、终端、工作区源码清单和独立 SDK 重复构建。Docker 使用本地引擎与 `python:3.12-alpine`。终端首次因宿主 umask 0077 拒绝容器用户写入。复测仅在私有临时父目录内为该用例开放子目录写权限。

### 同步 #206 前的复测结果

| 检查 | 结果 |
| --- | --- |
| 全仓 | `make ci` 退出码 0。严格 Clippy、架构 8 项、Wasm32、Rust 工作区、115 个 Web 文件的 617 项测试、QuickJS 和基准通过。DTO 一致性检查覆盖 18 个 crate 的 331 个类型，Web JavaScript gzip 合计 438,553 字节 |
| 性能 | 本次 CI 中 200 轮 SQLite 回放中位数 4.15 ms、601 事件投影 0.01 ms、零拷贝分叉 0.15 ms，基准进程 VmRSS 5.75 MiB。云端共用 CPU 的测量仅用于本次预算检查 |
| 原生文件写入 | 4 项通过。WAL SQLite 和子进程覆盖原子替换后崩溃、存储冲突、并发修改、回包丢失、伪造回执、相同字节替换、撤权及远端模式 |
| 继续与升级 | 3 项宿主联合回归通过。丢弃响应的回归在修复前超时。新宿主上两个 Electron 进程的联合场景连续 3 轮通过，随后完整客户端套件以重新打包的签名插件再次验证 |
| PostgreSQL | 单一临时回环实例使用隔离数据库，显式运行 21 项通过。作用域日志 1 项、租约与契约 5 项、宿主重启与项目隔离 1 项、计划与工作流 3 项、远端路由及派发 2 项、Bot 9 项。cloud-edge 全部 10 项含上述 2 项 PostgreSQL，另覆盖回环 HTTP 丢包及取消 |
| Bot 与 Docker | 30 秒控制测试、ACP 断连及卸载、终端隔离与超时、两项双向通道回收和快照测试通过。满载公平性测试原先只占 72 个槽位，8 次中有 1 次失败。按当前 64 个执行槽和 16 个交互槽建立 80 个阻塞调用，增加唯一归属校验后连续 20 轮通过。生产容量未变 |
| CLI 与客户端 | `make test-plugin-cli` 通过 3 项 Rust 和 9 项 Node 测试。`make test-plugin-clients` 通过 18 项，桌面单元 19 项、Agent UI 59 项均通过。第一次 CLI 编译发现撤权回调未随执行令牌封装更新，修正调用后复跑成功 |
| 签名包 | `make test-plugin-packages` 完整复跑 25 项通过，另跑 T2-CORE-07 通过。第一次工作区场景因复制出的宿主旁缺失 MCP 程序而连接失败。将同一构建的 browser、cua、lsp 配套程序放到宿主旁，先单测再全量复跑。环境缺少 clangd，未执行条件性的实际定义跳转。24 个包离线启动并重启，阻塞模型期间 24 次读取 P95 为 27.8 ms |
| 包版本 | 对比基线的 21 个 release Wasm 产物，16 个字节一致。Agent Runtime 0.2.7、Orchestration 0.2.3、Workflows 0.2.3、cloud-edge 0.2.1、Subagent Team 0.2.5 的版本已提升。使用原 cloud-edge 0.2.0 清单验证旧版可启动且无新增权限。没有发布或覆盖线上档案 |

## 覆盖边界

- 两个客户端均运行在同一台 Linux 云主机上。使用测试启动器共享宿主，生产桌面壳仍然限制主窗口。没有在两台物理设备、原生 macOS、真实用户账号、生产模型、外部 Bot 或在线市场上验证。ACP 使用 Docker 测试程序。cloud-edge 没有连接真实外部设备。
- 文件提交核实针对 Unix 本地工作区原子替换。外部 MCP、远端文件系统和未知写入没有通用可信查询接口。只有工具自报、人工备注或相同内容时不重放。启动时无法核实原安装目录、账本、身份或授权的操作不会自动续跑。失去全部本机历史的旧设备无法从新目录推导原结果。
- 回退前保留宿主配置目录、升级凭据、设备回执及共享数据库。先停用新旧调度器和远端派发，核对原操作与触发时间，避免让旧版同时处理 SQLite 副本。不要把未知结果当作未执行。

- 额外尝试的 MinIO 重复写入测试未运行。容器镜像源拒绝访问，官方二进制下载链接返回 HTTP 410。独立浏览器适配器的可选原生测试依赖仓库中缺失的 `packages/cua-repl/tests/chromium-bridge.mjs` 或签名 Chrome / Edge 和扩展环境，不计作已通过。客户端验收实际使用系统 Chromium 和 Linux Electron。

## 上一轮实测记录（`ba7563363`）


| 检查 | 结果 |
| --- | --- |
| `make export-ts` | 导出 18 个 crate 的 331 个 DTO，CI 一致性检查通过 |
| `make ci` | 退出码 0。严格 Clippy、8 项架构检查、Wasm32、Rust 工作区、Web 115 个文件的 617 项测试、QuickJS 和基准均通过。Web JavaScript 的 gzip 总量为 438,553 字节 |
| `make test-plugin-cli` | 3 项 Rust 和 9 项 Node 测试通过 |
| `make test-plugin-packages` | 25 项通过，另跑的 T2-CORE-07 通过。离线市场启动并重启 24 个临时签名包。受控模型阻塞期间，24 次读取的 P95 为 62.7 ms |
| `make test-plugin-clients` | 完整复跑 16 项通过，覆盖 Chrome、Electron、签名升级、失败回滚、草稿隔离、面板卸载、PTY 和首启重试。修正了原测试缺少 cloud-sandbox 和 cloud-edge 两个默认包的问题 |
| `pnpm --filter @agistack/desktop test` | 19 项通过 |
| `pnpm --filter @agistack/agent-runtime-ui test` | 59 项通过 |
| PostgreSQL | 独立临时实例上显式运行 `scoped_journal` 1 项、`pg_contract_parity` 5 项、宿主重启与项目隔离 1 项、跨数据目录工作流及计划接手 1 项。其余默认忽略项不计入通过 |
| 宿主与回放 | Harness 串行 131 项通过。联合测试实际退出子进程，重新打开 SQLite，并模拟后继预约回执丢失。录制快照和 SQLite v11 迁移回归通过 |
| 性能 | 本次 CI 的 200 轮 SQLite 回放中位数 2.92 ms，零拷贝分叉中位数 0.17 ms，基准进程 VmRSS 5.68 MiB。601 事件投影低于显示精度。这些数字只代表该基准进程 |

上一轮使用与打包器一致的 release、wasm32、禁用默认功能及 SDK 路径重映射，对比基线与分支的 21 个 Wasm 文件。18 个逐字节相同。变动的 3 个分别是 Agent Runtime 0.2.7、Orchestration 0.2.3、Workflows 0.2.3。此检查不等于线上已发布档案的完整载荷比对。没有发布市场包。

### Cloud 复现条件

- 构建前运行 `df -h .` 和 `make disk-usage`。关闭增量和测试调试信息。容器 PID 1 不回收孤儿进程，裸跑会把已退出的僵尸进程判成存活。最终 CI 用 Linux 子进程回收器包装 make，通过 CPU 亲和性将签名编译与 CI 分开，Rust 测试串行。保留进程退出检查与 300 ms 突发输入断言。36 次模拟调用的 Bot 大用例单独使用 60 秒总等待。
- 使用一次性签名密钥、隔离工作目录和本地模拟模型。包套件的 `AGISTACK_E2E_TIMEOUT_MS` 与 `AGISTACK_E2E_HOST_TIMEOUT_MS` 分别为 480000 和 360000。客户端套件对应值为 300000 和 240000。它们控制测试等待，生产协议及桌面握手时限不变。
- 浏览器使用 Linux Chromium 和 Xvfb 上的 Electron。首次启动读取预装 WOFF2 字体后进程崩溃，复验通过 `FONTCONFIG_FILE` 将字体目录限定为系统 TrueType 与 OpenType。通过 `AGISTACK_HOST_BIN` 指向本分支构建的宿主，使用开发配置并对 Wasmtime、Cranelift、wasmparser、regalloc2 等依赖设置 opt-level 1。未修改生产启动参数。
