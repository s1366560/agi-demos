# 阶段 3B 工作区、工具与进程隔离

[分阶段迁移计划](migration.md) · [模型与执行迁移](phase-3a.md) · [计划审批迁移](phase-2.md) · [双版本试点](phase-1.md) · [目标架构](architecture.md) · [改造前审计](audit.md) · [业务记录与调度迁移](phase-4a.md) · [Bot 与桥接迁移](phase-4b.md) · [交付验收](phase-5.md) · [持续运行](soak.md)

本工作树的 CUA MCP 包从 0.2.2 起支持并行发布，其余七个包从 0.3.0 起支持。CUA 的 0.3.x 由另一条 Wasm 发布线使用，详见[交付验收](phase-5.md)。先部署兼容的 Host 和 Web。之后可以单独替换一个包，保留其他包和同一宿主进程。正在审批、执行或等待嵌套调用的任务继续使用原有实现。关闭旧页面或回退某个包都不撤销已经完成的文件修改。

## 谁决定版本

| 对象 | 绑定时机 | 换版后 |
| --- | --- | --- |
| 工具与模型回合 | 进入执行时，绑定主体、租户和可见的作用域 | 只保留实际被替换的注册项。撤权仍生效，取消和超时释放回调 |
| Web 页面 | 加载签名模块时，按页面持有独立租约 | 旧面板保留原组件与 Provider。新窗口加载新模块，旧窗口发起的新任务也选择当前实现 |
| PTY | 创建时记录工作区、会话和终端标识 | 重连同一终端能恢复原 Shell。关闭所属会话释放其终端，其他会话不受影响 |
| 技能和规则 | 以资源包标识、激活实例和资源种类确定目录 | 同名技能先按任务选择目录，再应用工作区优先级。旧实例清理时只释放它自己的目录 |
| MCP 连接 | 工具发现时选择 MCP 实例及下游租约 | 原调用留在原连接，工具刷新、断开和回收以实例为界。当前版本独占配置写入权 |

[执行绑定](../../crates/runtime/src/event_bus/execution.rs)随异步任务每次轮询恢复。实例编号与展示顺序分离，准备失败的候选也不会重用编号。[并行安装](../../crates/plugins/src/lifecycle/install/parallel.rs)检查已启用调用方所需的能力和版本范围。兼容替换只在私有草稿中移出原提供方，发布失败保留旧实例。显式停用仍按依赖图执行。

## 执行与权限

- [dev-workspace](../../plugins/agistack.dev-workspace/backend/src/terminals.rs) 在包内决定新终端尺寸和目录选择。桌面宿主维护受限 PTY。发布前不写入工作区配置。原终端可以跨版本恢复，不承诺跨 Host 重启保留 Shell。
- [tools-workspace](../../plugins/agistack.tools-workspace/backend/src/plugin/policy.rs) 提供工具目录、允许补充的缺省参数和结果格式。宿主校验可调用集合，拒绝替换已审批参数。会话与 Bot 使用相同的文件保护。[本地文件系统](../../crates/tools-builtin/src/local_fs.rs)在同一宿主内共享写锁，提交前重验权限和修订。外部进程仍可能在最后核验与改名之间修改文件，不能把它当作跨进程原子比较交换。
- [skills-rules](../../plugins/agistack.skills-rules/backend/src/mounts.rs) 的服务工厂共享挂载记录。资源包可声明并行的 `skills_dir` 和 `rules_dir`。缺少目录、无挂载权限或挂载失败会拒绝发布。系统事件须与包身份和激活编号相符。包内策略生成提示段和技能指令，文件读取、启用状态与根目录检查留在适配器。
- [ptc-wasm](../../plugins/agistack.ptc-wasm/backend/src/plugin.rs) 选择工具定义、输入和输出。宿主保留代码原文、授权上限、配额、调用记录和回执。[嵌套请求](../../crates/harness/src/composite_tools.rs)使用当前执行的私有回调，按调用来源和用户复核。即使拿到相同地址，其他执行也不能调用它。
- [mcp](../../plugins/agistack.mcp/backend/src/plugin/pool.rs) 分开维护配置写入、连接和任务可见的工具。旧写入返回冲突，保存失败保留当前连接。已删除的连接不接收新调用，在途调用结束后回收。设备入口复核真实入场主体，不能用工具会话身份获得管理员权限。

## 程序交付与设备

[打包器](../../crates/plugins/src/program.rs)读取 `programs/<os>-<arch>/<program>`，Windows 文件名带 `.exe`。本机开发未提供该目录时，只从打包 CLI 同目录取对应的第一方程序。运行时根据签名清单选择当前目标，逐片核对大小和完整 SHA-256，再物化到每个实例独占的临时目录。单程序上限 48 MiB，每片至多 12 MiB，所有目标和其他文件仍共用 64 MiB 的归档内容上限。缺失目标或摘要不符都拒绝激活。

- [Browser](../../apps/browser-mcp/src/main.rs) 按工作区执行和目标管理桥接。操作员凭据只交给与宿主认可的程序摘要和桥接目标匹配的调用。修改目标或换成不同字节的程序不会继承旧凭据。
- [CUA](../../apps/cua-mcp/src/device.rs) 使用进程内排队和设备锁。相同用户、私有主目录和设备标识下，繁忙设备拒绝并发输入。取消与超时须等待旧辅助进程退出。不同主目录、不同机器之间没有分布式互斥保证。
- [LSP](../../crates/plugins/src/execution/mcp_sidecar/live.rs) 按工作区快照、修订和程序实例建立连接。旧查询完成前保留原目录。区分无快照、语言服务器缺失和协议失败。

## 升级与回退

1. 运行 `make plugin-local PLUGIN=all` 生成当前工作树的本地开发包，或使用已有可信发布渠道。开发包和正式包分别管理签名信任。
2. 对从委托版首次迁移的技能插件，安装预览会列出 `ui:client_module` 与 `ui:slot:workspace.resources`。授权码绑定签名人、两个包的摘要、配置修订和原授权。勾选确认后才允许增加这两项权限。撤权、换包或过期预览需要重新检查。后续同权限升级沿用已有授权。
3. 保持下游不变时可以先升级 MCP，再分别升级 Browser、CUA、LSP。候选必须完成所需握手。独占冲突或程序异常时保留当前服务。两个版本槽都被占用时，先让原有任务和窗口结束，再发布第三个版本。
4. 回退时使用当前发布记录的修订。新任务回到目标实现，正在执行的任务仍使用它们的入场版本。回退目录包不会回退技能服务、工作区路径或已经生效的写入。旧委托包没有并行制品槽，完整回退实验从两版并行包开始。

## 可执行验证

在已完成 `make init`、安装 Chrome 和相应 Rust 目标的 macOS 工作树中运行下面的命令。各用例使用临时数据目录和测试签名密钥。模型响应由本地脚本提供。

```sh
make test-plugin-cli
make test-plugin-process-native
pnpm --filter @agistack/web build
node --test --test-concurrency=2 tests/e2e/plugin_workspace.mjs \
  tests/e2e/plugin_workspace_upgrade.mjs tests/e2e/plugin_process_upgrade.mjs \
  tests/e2e/plugin_mcp_upgrade.mjs
node --test tests/e2e/plugin_workspace_upgrade_ui.mjs
make ci
```

后端用例已纳入 `make test-plugin-packages`，Chrome 用例已纳入 `make test-plugin-clients`。两个分组独立于 `make ci`。工作区基线用例需要可用的 Shell、Git 和 clangd。进程换版用例还需要 Unix 执行权限和 Python 3。

| 用例 | 验证内容 |
| --- | --- |
| [工作区升级](../../tests/e2e/plugin_workspace_upgrade.mjs) | 在旧任务等待审批时为新技能服务增加 UI 许可，拒绝未授权或伪造的预览。随后让 V2 先完成，再批准 V1。检查两版嵌套调用各只返回一次、同名技能与规则互不混用、禁用状态和重载计数正确、切换工作区后 Bash 仍只写入原根。单独回退目录包后服务仍为 V2 |
| [窗口与终端](../../tests/e2e/plugin_workspace_upgrade_ui.mjs) | 在 Chrome 中打开同一桌面 Host 的两个页面。核对工作区、技能和 MCP 上的不同模块内容、租约及请求头。旧页面保持旧界面，在切换后新建的终端采用新版默认列数。PTY 环境变量、重连和会话删除由工作区升级用例覆盖 |
| [连接管理器换版](../../tests/e2e/plugin_mcp_upgrade.mjs) | 固定下游程序，切换和回退 MCP。检查三次握手、不同进程、刷新隔离、取消只投递一次，以及连接删除后的回收 |
| [下游换版](../../tests/e2e/plugin_process_upgrade.mjs) | 固定 MCP，逐个切换三个程序。在第一版阻塞时发起新请求，复核桥接目标、设备繁忙处理、不同根下的同名文件、程序摘要和回收。整个切换过程保持宿主 PID 不变 |
| [工作区基线](../../tests/e2e/plugin_workspace.mjs) | 覆盖真实 clangd、多仓库工作树、停用与回退，并重启带有 11 个签名包的宿主。调试构建的冷恢复等待上限为 60 秒，热更新路径不依赖重启 |
| [回调隔离](../../crates/harness/src/composite_tools_tests.rs)与[编译基准](../../tests/bench/tests/parallel_release.rs) | 验证取消、超时与跨执行拒绝。基准同时保留 64 个执行，注册相同回调地址，检查每次分发和清理结果，记录 1,000 轮的 P95 |

本机 macOS ARM64 独立运行 `make bench` 时，64 个执行批量注册回调的 P95 为 9.92 微秒，单次分发为 1.88 微秒。保留 64 个旧执行的事件处理器发布 P95 为 66.67 微秒。测量只覆盖进程内操作，未计入编译、验签、进程启动或设备调用。工作区基线的一次调试版冷恢复耗时 18.14 秒。

[发布流程](../../.github/workflows/plugin-programs.yml)为 Linux、macOS 和 Windows 分别构建 x86_64 与 AArch64 程序。[组包测试](../../scripts/lib/plugin-programs.test.mjs)用格式样本检查六个目标进入同一签名清单、缺失目标、架构错误与大小限制。本地验证包括 macOS ARM64 的真实 Release 程序，其他五个目标仍需原生运行器验证。没有在本次验证中发布市场包。

## 验证边界

- 0.2.3 的技能服务在测试中由当前 SDK 重建旧委托接口。未使用历史生产签名包。技能开关按名称在同一宿主的工厂实例间共享，宿主重启后不会持久保留。
- [进程用例](../../tests/e2e/lib/process_fixtures.mjs)分两种运行方式。普通用例用单独签名的启动程序执行原生实现，记录 PID、检查环境变量和回收。`make test-plugin-process-native` 直接签入 Debug 和 Release 两份不同的二进制文件，检查运行时摘要和请求结果。两份原生构建使用相同源码，调用受控的本地桥接、语言服务和记录助手。
- 浏览器验收使用本地 Chrome 与桌面模式 Host，未启动 Electron。CUA 记录助手不向真实桌面发送输入。真实鼠标、键盘和系统权限变更仍需在隔离测试桌面验收。
- 只有停用时依赖关系未变且提供方离线，才允许下游暂缓核对该必选依赖。新增依赖、改变版本范围以及重新启用都要校验。旧任务占用按插件行保守判断，在快速连续回退时即使其中一个制品已经空闲，第三个制品也可能要等旧任务结束。
