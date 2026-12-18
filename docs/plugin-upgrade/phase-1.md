# 阶段 1 双版本热升级试点

[迁移计划](migration.md) · [目标架构](architecture.md) · [改造前审计](audit.md) · [计划审批迁移](phase-2.md) · [模型与执行迁移](phase-3a.md) · [工作区与进程迁移](phase-3b.md) · [业务记录与调度迁移](phase-4a.md) · [Bot 与桥接迁移](phase-4b.md) · [交付验收](phase-5.md) · [持续运行](soak.md)

本阶段在同一运行中的 Host 内切换插件。后端试点用 `agistack.plugin-tools` 的两个独立编译的 Wasm 制品，界面试点用 `agistack.rightbar` 和带延迟分块的签名标签页。试验固定平台程序，升级过程中仅提交目标包。重启验证单独进行。

**试点结果。** V1 的工具调用仍在等待时，V2 已完成计算并返回数量。放行 V1 后，它返回原列表。切回 V1 后，已绑定 V2 的调用继续返回数量。浏览器同时运行两版布局和同名样式，两个页面分别续约，超过 120 秒后才首次加载旧分块。Electron 整体退出、重启后仍能打开原来的两版面板。SQLite 和 PostgreSQL 16 配合 MinIO 的单机测试均验证了重启、原引用恢复和按修订回退。

本轮重新打包对比发现，共享 ABI 变更影响了 18 个 Wasm 制品，另有 1 个侧栏 UI 制品改变。对应的 19 份清单递增补丁版本。3 个 MCP 插件沿用原版。22 个包通过本地签名市场安装和重启测试，只有 `plugin-tools` 和 `rightbar` 声明并行能力。测试使用临时密钥和隔离的 Profile，未向线上市场发布。

## 发布与回退

[清单](../../crates/plugin-abi/src/manifest.rs)使用 Schema 2.1 的显式声明。当前支持声明式 UI 和不委托业务服务的 Wasm。包必须由受信发布者签名。不能用本地风险豁免开启并行。平台尚未接管的独立进程、启动补丁、技能、规则和工作流资源由[打包器与安装器共同检查](../../crates/plugins/src/manifest/transport.rs)。

```toml
[runtime]
kind = "wasm_module"
parallel = true
entry = "backend/plugin.wasm"
```

1. [安装器](../../crates/plugins/src/lifecycle/install/parallel.rs)重新核验候选身份、依赖提供者和版本范围、配置及当前授权。必需依赖缺失、冲突、循环、扩权或预览摘要变化均拒绝发布。可选依赖缺失会显示在已安装插件详情中。旧版没有并行声明时，先通过兼容更新安装首个声明并行的版本。该次过渡无法保证旧执行接续。
2. [制品目录](../../crates/plugins/src/lifecycle/artifacts.rs)存放在 Profile 下的 `artifacts/<sha256>`。摘要覆盖已解包的完整文件树，包含签名。它和市场压缩包的下载摘要、预览用的信任绑定、浏览器模块修订各有用途。同一版本号可以有不同内容。旧安装目录中的已声明版本只有在签名和原记录均匹配时才可导入。
3. [安装事务](../../crates/plugins/src/config/transaction.rs)同时确认配置与发布记录。默认版本保留在 `installed-versions.json` 的 `packages`，`parallel` 保存逻辑安装标识、入口修订和上一版来源。未提交的目录不能成为入口。默认制品损坏时停止装载，不会自动运行更早的代码。
4. 新版发布后，旧任务或面板仍占用上一版时，第三版只完成准备。任务返回 `plugin_manager/parallel_slots_busy`，两个入口保持原状。结束旧任务、关闭相关面板后重新提交，安装器会再次验证再切换。只保留一个未选中的完整候选，后续准备和成功提交时回收无引用的旧候选。
5. 管理员从已安装插件详情按摘要回退。服务端以 `GET /api/v1/plugins/{id}/release` 返回的字符串修订调用 `POST /api/v1/plugins/{id}/rollback/{revision}`，返回普通更新任务。回退使用本地上一版签名文件，重新核验当前授权、信任与依赖，然后生成新的入口修订。过期请求失败。回退不恢复旧配置、重放任务或重置用户布局。

## 执行与界面

[执行绑定](../../crates/runtime/src/event_bus/execution.rs)在任务进入和[生命周期发布](../../crates/runtime/src/host_api/lifecycle.rs)时共用串行化边界。新的 [Harness 回合](../../crates/harness/src/runtime/dispatch.rs)、事件、工具批次和动态请求沿用同一执行上下文。只有实际替换的行才保留先前处理器和资源。最后一个引用释放时清理原实例。取消、禁用和撤权优先于继续运行。候选仅在私有视图登记处理器，激活前禁止通过受控接口向外广播、调用和写入。

[面板租约](../../crates/plugins/src/ui/leases.rs)在 Profile 下持久化。服务器按已认证的账户、项目、授权身份和面板范围核对安装标识、制品、入口及传递依赖。重启后重新建立运行代次。浏览器资源票据和面板引用分别续期。面板由 [Web 宿主](../../apps/web/src/host/rightbar/panelLeases.ts)恢复，使用独立模块地址、SDK、Provider、翻译和样式。关闭面板会释放引用，退出登录时注销对应登录的租约。租约不能给旧客户端授予新版后端权限，无法证明归属的请求会失败。

- [资源票据](../../crates/api/src/client_tickets.rs)最长有效 120 秒。面板租约空闲 24 小时后失效，每个账户范围最多保留 64 份。浏览器在当前窗口的 `sessionStorage` 中按主体、会话和面板保存引用 ID。刷新恢复时提交 `expected_lease_id`，服务端核对归属。403 仅允许重试。旧布局返回 404 时，可在当前窗口显式切换到已发布布局。
- [模块预检](../../crates/plugins/src/ui/imports.rs)解析静态导入、再导出和字面量动态导入，拒绝无法解析的代码、计算出的导入路径和缺失分块。此检查不执行插件脚本。[配置快照](../../crates/plugins/src/ui/leases/configs.rs)只持久化经脱敏的界面配置，恢复时再按原包和当前包的密钥声明过滤。标签标题和正文可以来自不同入口，必须按同一标签 ID 匹配并分别授权。
- [跨租户审批](../../apps/host/src/plugins/plan_todo_dynamic_tests/cloud.rs)由平台管理员发起时，Harness 在持有会话锁时核验归属，再为会话所属租户启动普通权限的独立回合。普通嵌套调用仍不能换租户。跨租户管理操作不广播计划内容，其他客户端需重新读取状态。同租户操作保留更新通知。

## 可执行验证

| 试验 | 检查内容 |
| --- | --- |
| [实际签名工具](../../crates/plugins/tests/parallel_tools.rs) | 阻塞 V1 的 `runtime_inspect`，先由 V2 在 Wasm 内计算数量，再释放 V1 得到原列表。回退后继续调用已绑定的两份工具，覆盖跨租户、取消与撤权 |
| [安装与回收](../../crates/plugins/tests/agipkg/parallel.rs) | 同版本不同构建、权限扩大、依赖冲突、第三版等待、无网络回退、损坏制品、停用和卸载 |
| [中断恢复](../../crates/plugins/src/config/transaction/parallel_crash.rs) | 在写完制品、写完配置但尚未更新默认入口和入口提交后三个时刻退出子进程，逐次重建内核并检查当前版本、授权与修订 |
| [生命周期](../../crates/runtime/tests/lifecycle_view.rs)与[资源接口](../../crates/api/src/client_lease_tests.rs) | 重复切换、流式响应、候选副作用、签名入口和延迟分块损坏、跨账户访问、最后释放与续约并发、依赖修订和退出登录 |
| [会话恢复与授权](../../crates/api/src/client_lease_scope_tests.rs) | 重认证、租约不匹配、配置隔离、同 ID 不同入口的标题与正文分别授权、传递依赖损坏 |
| [浏览器与桌面](../../tests/e2e/plugin_parallel_ui.mjs) | 两个已登录页面、浮窗与标签页、超过 120 秒后首次加载分块、重开 Electron、局部故障、样式释放和布局回退 |
| [运行时基准](../../tests/bench/tests/parallel_release.rs) | 在 1 个和 64 个旧执行存活时各切换 1,000 次，逐次断言新旧响应与最终释放，分别测量发布、新调用、旧调用的 P95。仅计进程内调度，不含签名、文件、编译和网络开销 |
| [Cloud 存储](../../tests/e2e/plugin_cloud_state.mjs) | SQLite 与 PostgreSQL/MinIO 环境分别持有两版布局，重启后重认证、恢复两个面板、拒绝越权或过期回退并继续原会话 |

本机最终一轮 `make ci` 通过，Web 109 个测试文件共 598 项通过。生产 JS 压缩后为 429,819 字节，低于 512,000 字节限制。签名 Wasm、真实 Chrome 与 Electron、外部数据库试验在常规 CI 之外单独执行通过。后端使用受控的上游服务，客户端试验使用真实浏览器和桌面进程。

同一轮发布构建使用进程内测试处理器，每组执行 1,000 次。表中为本机单次测试的 P95，单位为微秒。每轮都校验响应和释放。两组之间的时间差会受到缓存和调度影响，不能据此推算并发扩展能力或端到端升级耗时。

| 同时保留的旧执行数 | 入口切换 | 旧绑定调用 | 新绑定调用 |
| --- | --- | --- | --- |
| 1 | 37.21 | 7.42 | 6.71 |
| 64 | 28.33 | 3.33 | 3.12 |

### 复测命令

```sh
cargo test --locked -p agistack-plugins --lib parallel_publication_survives_process_exit
cargo test --locked -p agistack-plugins --test agipkg parallel
cargo test --locked -p agistack-plugins --test parallel_tools -- --ignored
cargo test --locked -p agistack-runtime --test lifecycle_view
cargo test --locked -p agistack-api --lib client_lease
cargo test --locked -p agistack-host workspace_reload
make test-plugin-packages
make test-plugin-clients
make ci
```

Chrome 和 Electron 验证需要本地可用的客户端。PostgreSQL 分支需要独立的测试数据库和回环 MinIO 实例。未设置测试夹具时 Node 会跳过该分支。签名所用密钥由测试在临时目录内生成。

配置好独立测试库 `TEST_DATABASE_URL` 和 [MinIO 测试环境](../../tests/e2e/plugin_cloud_state.mjs)后，可单独复测数据库、管理员审批续跑和 Cloud 双版本恢复。

```sh
cargo test --locked -p agistack-storage-pg -- --ignored --test-threads=1
cargo test --locked -p agistack-host pg_plan_tools_and_approvals_share_one_authority -- --ignored
node --test tests/e2e/plugin_cloud_state.mjs
```

## 当前边界

- 运行中的后端执行绑定保存在本进程。进程退出会失去进行中的调用栈。重启验证覆盖已提交入口、面板及既有业务检查点的恢复。不得将进行中的外部写操作自动重试到新版本。
- 后端试验的上游检查服务可控制等待和返回数据，两个真实签名 Wasm 包各自处理结果。存在活动强依赖方且无法单独卸载的提供者仍会拒绝切换，保留原服务。
- 草稿、焦点和快捷键覆盖同一页面内的热升级。Electron 跨端口重启依赖服务端仍有效的持久租约和既有导航记录，恢复布局与版本，不持久化未提交的草稿。Shadow DOM 隔离样式，执行脚本仍限可信包。
- 两种 Cloud 存储模式共用本机 Profile 的制品、入口和 UI 租约。这里没有验证跨机器并发发布、任意节点恢复或网络分区。
- 两个试点分别验证后端执行与前端面板。阶段 2 将在同一条计划审批中把业务回执、跨重启续跑和原界面连接起来。其余委托给 Host 的业务、同名辅助进程和调度者按迁移计划继续处理。
