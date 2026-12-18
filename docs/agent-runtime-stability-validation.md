# Agent 运行恢复验收记录

基线为 `8eb3f5a9a`，包括 #204 和 #205。执行环境是隔离的 Linux Cloud 工作区，客户端使用临时配置，模型由测试脚本控制。协议和操作方法见[会话恢复](recovery.md)。下列验证不能替代原生 macOS 或外部服务验收。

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

本次不新增 SQLite 迁移，保留 v11、WAL 和 `workflow_decision_receipts`。回退前在写入停止后制作一致性备份。保留 Vault、数据库和授权，不能用删除 WAL 或清空日志来恢复。旧版本可能忽略新增事件，已有未决任务不要交给旧版本自动重放。

## 覆盖边界

- 联合用例使用两个并发宿主路由调用和受控模型、工具。热替换走宿主原生插件路径。真实签名 Wasm 和客户端测试分开运行。没有用两个真实浏览器、生产推理服务和在线市场组成同一条链路。
- 已有明确模型失败和完整事件证据的轮次可以继续。中途硬退出、缺少终止证据和效果未知的外部调用不能靠重试次数或人工备注认定为安全。没有通用外部效果查询器。重启不会自动重启原有生成计时器。
- PostgreSQL 共享调度验证针对经 HTTP 新建的计划。历史 SQLite 计划和会话工具创建的计划仍依赖本地数据。工作流只从有明确安全证据的步骤恢复。远端派发的本地去重记录不能替代跨设备的共享回执。
- 升级自动继续依赖存活的宿主及已确认的切换结果。升级期间宿主崩溃后的自动接续、跨实体机器接手、真实外部 Bot、ACP 和 cloud-edge 均未验证。

## 实测记录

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

使用与打包器一致的 release、wasm32、禁用默认功能及 SDK 路径重映射，对比基线与分支的 21 个 Wasm 文件。18 个逐字节相同。变动的 3 个分别是 Agent Runtime 0.2.7、Orchestration 0.2.3、Workflows 0.2.3。此检查不等于线上已发布档案的完整载荷比对。没有发布市场包。

### Cloud 复现条件

- 构建前运行 `df -h .` 和 `make disk-usage`。关闭增量和测试调试信息。容器 PID 1 不回收孤儿进程，裸跑会把已退出的僵尸进程判成存活。最终 CI 用 Linux 子进程回收器包装 make，通过 CPU 亲和性将签名编译与 CI 分开，Rust 测试串行。保留进程退出检查与 300 ms 突发输入断言。36 次模拟调用的 Bot 大用例单独使用 60 秒总等待。
- 使用一次性签名密钥、隔离工作目录和本地模拟模型。包套件的 `AGISTACK_E2E_TIMEOUT_MS` 与 `AGISTACK_E2E_HOST_TIMEOUT_MS` 分别为 480000 和 360000。客户端套件对应值为 300000 和 240000。它们控制测试等待，生产协议及桌面握手时限不变。
- 浏览器使用 Linux Chromium 和 Xvfb 上的 Electron。首次启动读取预装 WOFF2 字体后进程崩溃，复验通过 `FONTCONFIG_FILE` 将字体目录限定为系统 TrueType 与 OpenType。通过 `AGISTACK_HOST_BIN` 指向本分支构建的宿主，使用开发配置并对 Wasmtime、Cranelift、wasmparser、regalloc2 等依赖设置 opt-level 1。未修改生产启动参数。
