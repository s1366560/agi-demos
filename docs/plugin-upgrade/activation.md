# 插件按需激活与独立运行

[目标架构](architecture.md) · [双版本运行](phase-1.md) · [签名交付](phase-5.md) · [开发工具](../plugin-cli.md) · [执行位置](../cloud-edge.md)

**第一优先级是让已授权的入口在插件进程未启动时也可被发现。** 例如用户能看到 Observability 命令，打开页面后第一次读取审计记录才启动后端。升级只改变后续任务的默认制品，旧任务和页面继续使用自己绑定的版本。宿主在每次调用时仍按当前权限决定能否执行。

## 从 VS Code 得到的设计依据

下列链接指向同一份微软源码，便于沿路径阅读。两边的插件信任边界不同，AGI Stack 保留签名制品、Wasm 资源限制、租户授权和任务版本绑定。

| VS Code 中可观察到的行为 | 在本项目中的取舍 |
| --- | --- |
| [命令贡献点](https://github.com/microsoft/vscode/blob/adfa637f994f9d84133408e72f0ecb6760c99a94/src/vs/workbench/services/actions/common/menusExtensionPoint.ts#L939-L949)生成命令事件，[隐式激活](https://github.com/microsoft/vscode/blob/adfa637f994f9d84133408e72f0ecb6760c99a94/src/vs/platform/extensionManagement/common/implicitActivationEvents.ts#L49-L83)将贡献映射为激活条件，[注册表](https://github.com/microsoft/vscode/blob/adfa637f994f9d84133408e72f0ecb6760c99a94/src/vs/workbench/services/extensions/common/extensionDescriptionRegistry.ts#L65-L118)维护描述与索引 | 复用清单已有的 routes、tools、views、commands 和 slots。只声明触发时机，避免再维护一份事件名列表。 |
| [Simple Browser 清单](https://github.com/microsoft/vscode/blob/adfa637f994f9d84133408e72f0ecb6760c99a94/extensions/simple-browser/package.json#L16-L45)声明入口，[activate](https://github.com/microsoft/vscode/blob/adfa637f994f9d84133408e72f0ecb6760c99a94/extensions/simple-browser/src/extension.ts#L50-L78)注册实现并托管资源 | 注册轻量路由代理和页面元数据。页面加载、首次后端执行、安装校验各有独立生命周期。停用与旧代退役复用原有释放钩子。 |
| [ExtensionActivator](https://github.com/microsoft/vscode/blob/adfa637f994f9d84133408e72f0ecb6760c99a94/src/vs/workbench/api/common/extHostExtensionActivator.ts#L217-L329)复用激活操作并处理依赖，[扩展宿主服务](https://github.com/microsoft/vscode/blob/adfa637f994f9d84133408e72f0ecb6760c99a94/src/vs/workbench/api/common/extHostExtensionService.ts#L409-L449)执行激活 | 相同挂载和租户只共享一次启动。依赖选择仍在原请求的执行上下文内，首个等待者退出不会取消其他等待者。 |
| [宿主选择](https://github.com/microsoft/vscode/blob/adfa637f994f9d84133408e72f0ecb6760c99a94/src/vs/workbench/services/extensions/electron-browser/nativeExtensionService.ts#L710-L746)区分本地、Web 和远端，[RPC](https://github.com/microsoft/vscode/blob/adfa637f994f9d84133408e72f0ecb6760c99a94/src/vs/workbench/services/extensions/common/rpcProtocol.ts#L241-L269)关联请求和响应，[退出处理](https://github.com/microsoft/vscode/blob/adfa637f994f9d84133408e72f0ecb6760c99a94/src/vs/workbench/services/extensions/common/abstractExtensionService.ts#L897-L951)限制反复重启 | 执行位置由会话或用户指定。进程只在当前 Host 所在端启动。宿主通过私有管道分派有界请求，进程崩溃只影响本挂载、本租户的调用。 |

## 已实现的执行路径

```mermaid
sequenceDiagram
    participant U as Web 或 Electron
    participant H as Host 路由与授权
    participant P as 本端 Rust 子进程
    participant D as 绑定的能力提供方
    U->>H: 请求装配信息
    H-->>U: 已授权的视图、命令、模块地址
    U->>H: 取得页面租约并请求 GET /summary
    H->>H: 固定版本与调用方，检查路由和事件权限
    opt 本租户首次访问或上次进程已退出
        H->>P: Init 发送已验证的清单和 Wasm
        P-->>H: Ready
    end
    H->>P: Invoke 请求编号和过滤后的参数
    P->>H: Call 能力、主题与负载
    H->>D: 复核权限后按当前依赖绑定请求
    D-->>H: 结果和提供方身份
    H-->>P: Reply
    P-->>H: Response
    H-->>U: 复核权限并返回
```

- **清单和发现**　[Schema 2.2](../../crates/plugin-abi/src/manifest/execution.rs) 为并行 Wasm 提供可选的执行策略。既有 2.0、2.1 清单不需要补字段。未知策略、组合不匹配和越界贡献会被拒绝。声明能力不会自动授予权限。
- **进程试点**　[Observability](../../plugins/agistack.observability/agistack-plugin.toml) 和 [Rightbar](../../plugins/agistack.rightbar/agistack-plugin.toml) 设置 `runtime.execution = "process"`、`runtime.activation = "on_request"`。只支持逐项授权、已认证、单次响应的 GET。可以贡献视图和受限槽位，不能携带设置、任意宿主服务、工具或事件处理器。Rightbar 的 UI 挂载和 `/layout` 的调用分开。
- **依赖与权限**　Observability 依赖 `capability:agent-runtime`，通过 SDK 绑定事件请求读取汇总和审计，避免写死提供方 ID。提供方要满足依赖、声明、注册与授权检查。两次读取跨越升级时，原绑定继续有效或请求失败，不拼接不同代的结果。父进程保留真实调用方，拒绝子进程指定身份或授权。每次调用都经过 `ScopedHostApi`。
- **工具**　[Plugin Tools](../../plugins/agistack.plugin-tools/agistack-plugin.toml) 采用 `activation = "on_tool"`。五个工具的发现信息来自清单。执行仍走进程内 Wasmtime、原工具事件及权限链。这个策略与 HTTP 子进程互斥。
- **页面**　[装配](../../crates/plugins/src/ui/assembly.rs)提供 `on_demand_views` 的完整视图标识。[Web 页面注册](../../apps/web/src/plugins/packages/viewPages.ts)按当前授权、视图和租约加载模块，兼容旧装配的并行视图。已有设置编辑器、会话插件和服务提供方继续使用其专有租约。页面租约不替代后端权限。
- **位置**　[Cloud-Edge](../../plugins/agistack.cloud-edge/backend/src/execution_route.rs) 在本地 Agent 委派前核对账号、设备能力和在线连接代次。设备离线、缺少能力或派发前连接被替换时返回错误。恢复连接后由用户重试，或显式更改目标。已有回执按原身份查询和取消。这里没有将普通插件的 IPC 通过网络转发。

### 发布、回收与恢复

1. 预览和 CLI 检查在短命子进程中校验模块。安装和显式激活时另做完整握手，失败会阻止发布。恢复已安装版本时，重新校验制品与信任，注册代理，等首次请求再启动服务进程。安装预检进程不计入业务启动次数。
2. [宿主](../../crates/plugins/src/execution/process.rs)按挂载和租户分配进程。升级会生成新挂载，即使版本字符串相同也以制品摘要区分。请求沿用既有路由和执行绑定，回退按当前 revision 切回旧制品。旧租约释放、停用或卸载触发进程回收。
3. [子进程协议](../../crates/plugin-host-protocol/src/lib.rs)使用大端长度前缀和版本化 JSON。每个请求使用隔离的 Wasm 实例，父进程只转发白名单 SDK 操作。进程无继承环境变量，不通过命令行传输凭据。它与 Host 同属一个操作系统用户，进程隔离负责故障隔离，Wasm 与受限 API 负责插件权限。部署时把同一构建的 `agistack-plugin-host` 放在 `agistack-host` 旁边，缺失时拒绝执行。
4. 每挂载最多保留 64 个租户槽，每个工作进程最多并行 16 个请求、128 个等待者。启动预算 30 秒，调用遵守清单时限。取消请求会取消对应子任务。空闲 5 分钟回收。退出或握手失败返回不可用，下一次新请求才尝试重启，5 分钟内初次失败后最多重启 3 次。在途请求不会自动重放。权限撤销返回 403，运行超时返回 504，资源耗尽或进程不可用返回 503。
5. 管理接口的 `execution` 汇总当前挂载的状态、启动次数、最近原因、耗时和错误码。它与插件已安装、已启用和已挂载状态相互独立。统计不包含租户 ID、进程号、路径、设置或调用负载。

### 冷启动和实例复用

- **安装预检与业务进程共享编译结果。** [父进程](../../crates/plugins/src/execution/process/transport.rs)只在安装握手或首次授权调用时选择缓存目录。预览不访问缓存。安装预检会启动并关闭独立进程。首个租户、其他租户、空闲回收或崩溃恢复后的新进程都需要重新通过握手。Wasmtime 根据原始 Wasm、编译环境和版本区分机器码，同一系统账号可以跨挂载和重启复用相同代码。不同制品仍分别验签、检查导入、核对 ABI 与清单并激活。
- **限定机器码来源。** Unix 下只使用 [Host 账号的专用目录](../../crates/plugins/src/execution/process/transport/code_cache.rs) `$HOME/.agistack-plugin-code-v1`。要求启动环境与系统账号可信。祖先目录必须由该账号或 root 拥有且其他用户不可写，缓存根限本人访问。禁止把该目录单独挂为工作区。不会从 XDG、包、开发工作区或插件配置选择目录。工作进程限制检查深度和条目数，拒绝符号链接、硬链接文件、异主和组或其他用户可写的条目。拥有相同系统账号的进程仍在信任边界内。
- **无持久缓存时仍能运行。** 没有可信主目录或在非 Unix 平台时，改用随挂载退役清理的独立临时目录。子进程无法验证或打开缓存时重新编译。Wasmtime 的 32 个文件、64 MiB 是异步清理的软限制。缓存不含请求、租户身份、配置、授权和实例状态。
- **缓存未命中的首次调用。** [启动逻辑](../../crates/ptc-wasm/src/process/startup.rs)只对已授权的业务进程启用。空缓存时，先让 Wasmtime 校验原始模块，再由 [Wasmi](../../crates/ptc-wasm/src/wasm_module/portable.rs)在同一子进程内编译成字节码并执行。首个调用返回响应（包括错误）或被取消后，给连续请求留出时间。连续 75 毫秒没有调用结束，或距首个调用结束已达 1 秒，就在后台单线程编译原生代码。缓存目录非空时，先给 Wasmtime 50 毫秒加载并激活已有结果。超过时限后，另开线程并行编译字节码，避免占用接收原生编译结果的线程。只有握手选中的实例可以接收请求。安装预检和 CLI 验证仍使用 Wasmtime。
- **适用范围。** 字节码路径只处理不超过 2 MiB、无启动函数且满足 Wasmi 严格限制的进程 HTTP 模块。不支持的模块或初始化未成功时等待 Wasmtime，此前没有分派业务请求。两个引擎都检查导入、内存、ABI 版本和签名清单，使用相同的回调白名单、缓冲区和调用次数上限。Wasmi 按燃料分段让出执行权，保留取消和墙钟时限。两套引擎的燃料计数规则有差异，同一程序耗用的燃料可能不同。
- **热请求和切换。** [实例池](../../crates/ptc-wasm/src/wasm_module/worker.rs)为每次调用提供独立 Store。握手激活的实例只交给第一个配置匹配的请求。首次成功后，连续调用等待宿主回调时最多准备一个无身份实例，后继请求可接管未完成的激活。每次仍运行清单导出，输出与本模块已核验内容完全一致时跳过 JSON 反序列化。父子进程都保留读缓冲，合并读取短帧的长度和正文。子进程的管道、回调和实例激活共用一个 Tokio 执行线程，两个引擎都按燃料分片让出执行权。并发请求可重叠等待 I/O，同一子进程的 CPU 密集型调用按片轮流运行。
- **不重放请求。** Wasmtime 编译并激活后只替换新请求使用的池，在途请求保留原有实例和回调关联。请求结束、异常或取消后释放整个 Store。每个进程最多 16 个并发调用，切换期间两种代码会短暂共存。若原生编译或激活失败，子进程退出，未完成的请求返回不可用。子进程提前退出也可能中止后台编译，下次访问仍可能遇到空缓存。

## 迁移优先级和完成标准

[后续迁移计划](process-migration.md)列出剩余 20 个 Wasm 包的迁移顺序、协议依赖和验证方法。

目前 24 个包均声明并行版本，其中 22 个是 Wasm，两个为 MCP。16 个 Wasm 包仍通过 [guest-adapters](../../apps/guest-adapters/Cargo.toml) 使用随发行版编译的业务服务。独立升级策略代码和完全移除原生服务依赖是两个不同的里程碑。

| 优先级 | 此次范围 | 后续工作和可执行的完成标准 |
| --- | --- | --- |
| P0 隔离与可恢复性 | 已完成：Observability 与 Rightbar 完整签名进程链路 + 热请求 P95 优化 | 补齐 Rightbar 签名进程测试（含 SIGKILL 崩溃恢复、3/5m 限流、实时撤权与租约排空），修复热请求 P95 回退并完成 4 场景 Release 复测（0 失败）。 |
| P1 声明驱动 | 视图按需加载，Plugin Tools 静态发现 | 扩展到事件、流式贡献和其他页面。用无业务 ID 的新包验证，仅打开目标页面时加载，枚举工具时不执行工具业务。 |
| P2 解除原生绑定 | 能力绑定请求与进程 SDK 回调 | 先抽离只读记录查询，再迁移有状态写入，最后处理文件、进程、模型流、调度与 Bot。为每项公共端口定义最小权限、租户作用域、版本范围、取消与幂等语义。逐个移除业务适配器，在精简发行版上用签名包完成原流程和回退。 |
| P3 跨端一致性 | Cloud-Edge 复用显式目标检查 | 将同一约束扩展到其他远程任务。断链、重复回执和换端测试必须证明原目标不变，用户明确选择后新任务才能换端。 |
| P4 发布与运维 | 进程随 Host 交付，管理接口提供聚合诊断 | 根据 Linux、macOS、Windows 上的启动和内存实测调整预算。逐批扩展宿主能力与制品兼容范围，旧任务和租约排空后再撤销历史适配器。 |

## 验证入口

- `make wasm` 构建真实 guest（含 `observability` 与 `rightbar`）和子进程。Node 检查调试版 ABI，进程集成使用与 CLI 相同的发布版 Wasm，运行[签名包进程测试](../../crates/plugins/tests/wasm_module_guest/process.rs)与 [Rightbar 进程测试](../../crates/plugins/tests/wasm_module_guest/rightbar.rs)。[记录快照](../../crates/plugins/tests/wasm_module_guest/process_lifecycle.json)与 [Rightbar 快照](../../crates/plugins/tests/wasm_module_guest/rightbar_lifecycle.json)只比较稳定的状态和计数。Linux 还验证强制结束真实子进程后的恢复和限频。
- `cargo test -p agistack-ptc-wasm --lib` 验证握手、帧长度、回调上限、取消和工具发现。`cargo test -p agistack-runtime --lib capability_bound` 验证能力请求绑定。全量 DTO 由 `make export-ts` 生成。
- `make bench` 运行[编译基准](../../tests/bench/tests/plugin_process.rs)。两个独立测试进程使用同一份编译后的 Observability，各采集 20 次启动、20 次首请求和 1,000 次热请求，报告 P95 和父子进程合计 RSS。进程组启动样本含签名包发现，直接调用组只测编译挂载。比较数据时保留这个口径差异。

### 独立进程 Release 基准

[完整测量记录](activation-release-results.txt)包含两种缓存条件的分轮结果、签名集成测试、独立进程对照和中断后重跑的记录。

这次基线是已有 Wasmtime 机器码缓存、预链接和单个备用实例的版本。新版本增加了字节码启动、后台编译、接管预热任务和单线程异步调度。两个版本都用相同的[编译基准](../../tests/bench/tests/plugin_process.rs)和同一份 386,606 字节的 Observability Release Wasm。使用项目 Release 配置（`opt-level = "z"`，LTO，单个代码生成单元），新版 Wasmi 单独设置 `opt-level = 3`。

在 Codex 云端 Linux 虚机（AMD EPYC 7763，4 核配额，Rust 1.100.1）停止其他构建后，使用 `taskset -c 0,1` 将基准和子进程限制在相同两个虚拟 CPU。每种条件各跑两轮，空缓存按旧、新、新、旧顺序，复用缓存按新、旧、旧、新顺序。表中逐轮保留最近秩分位数。CPU steal 取自 `/proc/stat` 两个虚拟 CPU 的计数差，按日志阶段估算被云平台占用的时间比例。绑核无法保证独享，第二轮复用缓存时新版得到的 CPU 时间更多。结果用于观察量级和权衡，不能直接作为生产延迟承诺。

每次运行先打包、签名、安装与预检，然后恢复同一签名制品 20 次。每次恢复时都没有业务子进程。首请求从路由处理器收到 `GET /audit` 算到返回响应，包含进程启动、激活和受限事件回调。恢复时间单独记录，合计时间逐次相加后取分位数。每次首调后立即串行发送 50 次请求，每轮共 1,000 次。真实插件与 Rust 父子进程参与测试，能力提供方为测试实现，未计入完整 HTTP 服务和生产数据源。RSS 为每批请求结束时父子进程的最高合计采样值，不含安装峰值。

#### 每次恢复使用空的挂载缓存

| 指标（时间默认用毫秒） | 优化前第 1 轮 | 优化后第 1 轮 | 优化前第 2 轮 | 优化后第 2 轮 |
| --- | ---: | ---: | ---: | ---: |
| 首请求 P50 | 3,172.85 | 97.40 | 3,824.51 | 64.96 |
| 首请求 P95 | 5,867.54 | 235.86 | 15,232.19 | 858.10 |
| 首请求最大值 | 7,742.04 | 251.27 | 22,832.75 | 1,437.51 |
| 恢复加首请求 P95 | 5,943.81 | 267.48 | 15,288.12 | 994.22 |
| 热请求 P50 | 1.25 | 4.21 | 1.27 | 4.46 |
| 热请求 P95 | 10.85 | 25.83 | 11.86 | 80.16 |
| 热请求 P99 | 30.95 | 70.51 | 35.81 | 276.23 |
| 父子进程合计最高采样 RSS (MiB) | 49.36 | 31.91 | 49.05 | 32.59 |
| 安装 (s) | 11.23 | 8.65 | 7.78 | 10.36 |
| 安装后首调 P50 | 35.55 | 45.16 | 39.68 | 41.99 |
| 恢复和请求期间的 CPU steal | 55.79% | 47.10% | 67.72% | 69.79% |

通过 `env -u HOME` 禁用跨挂载持久缓存。两轮首调 P95 分别下降 96.0% 和 94.4%，第二轮最慢一次仍需 1.44 秒。恢复、首调和后续 50 次请求组成的整个阶段（20 次恢复，包含计时器外的进程检查和清理）的墙钟时间分别从 79.4 秒降到 11.7 秒，从 112.2 秒降到 24.0 秒。

**开始处理请求更早，紧接着的 50 次请求变慢。** 旧版等到原生代码就绪才返回首个响应。新版在字节码引擎上先接收业务请求，每次仍创建隔离实例。此时热请求 P50 和 P95 两轮都升高。短命进程可能在原生代码准备好之前就退出，因此这组 RSS 也不能代表双引擎并存时的峰值。不能据此宣称所有阶段的热请求都提速。

#### 复用安装预检生成的账号缓存

| 指标（时间默认用毫秒） | 优化前第 1 轮 | 优化后第 1 轮 | 优化前第 2 轮 | 优化后第 2 轮 |
| --- | ---: | ---: | ---: | ---: |
| 首请求 P50 | 67.51 | 51.81 | 44.27 | 29.75 |
| 首请求 P95 | 212.88 | 133.02 | 107.24 | 65.91 |
| 首请求最大值 | 286.29 | 1,048.25 | 122.83 | 122.34 |
| 恢复加首请求 P95 | 294.23 | 158.53 | 118.26 | 80.63 |
| 热请求 P50 | 2.07 | 2.00 | 1.78 | 0.94 |
| 热请求 P95 | 18.01 | 14.19 | 12.06 | 3.77 |
| 热请求 P99 | 42.68 | 31.23 | 27.56 | 9.07 |
| 父子进程合计最高采样 RSS (MiB) | 23.78 | 26.34 | 24.04 | 25.73 |
| 安装 (s) | 11.62 | 8.80 | 3.69 | 3.61 |
| 安装后首调 P50 | 55.27 | 74.55 | 23.58 | 31.32 |
| 恢复和请求期间的 CPU steal | 47.14% | 52.43% | 44.05% | 28.26% |

每次运行使用不同的空账号目录，安装预检的机器码保留到后续 20 次恢复。两轮首调 P95 分别下降 37.5% 和 38.5%，热请求 P95 分别下降 21.2% 和 68.7%。第一轮首调最大值升至 1.05 秒。两轮采样 RSS 均增加约 2 MiB。不能保证每次都命中或在 50 毫秒内完成原生激活。

两张表的安装耗时每轮仅测 1 次。安装后首调来自额外的 5 次独立安装，各自保留当次挂载和预检缓存，两种配置下都可能直接读到机器码。该项中位数四次比较均有回退，增加 2.3 到 19.3 毫秒。开发过程中曾观察到同步字节码编译阻塞原生结果，最终版在非空目录把这一步移到了单独的线程。

#### 单独检查引擎切换和调度波动

在相同的 CPU 上，另用 Python 驱动两个真实 Release 子进程，沿用同一份 Wasm，模拟一次事件回复并检查 HTTP 状态。这里计入管道往返与驱动开销，省去签名安装、父进程路由和授权，不能与上面的端到端基准混算。

- 目录存在 `modules` 子目录但没有机器码时，10 次全新进程的握手加首调 P50 为 150.47 毫秒，最大为 344.99 毫秒。
- 两轮空缓存启动后，新版在 92 和 62 毫秒时返回首个响应，约 5.72 和 4.86 秒时观察到机器码文件。看到文件不代表已完成切换。等到两版都有缓存文件，额外等待 500 毫秒并各跑 20 次预热，再逐请求交替测试，每对交换先后顺序，每版每轮 2,000 次。稳态 P95 分别从 6.33 变为 6.35 毫秒，从 9.55 变为 10.02 毫秒。子进程单独测量未显示稳定提速。
- 正式对照时，旧版空缓存第二轮有一次返回 503，保留失败记录并重跑完整一轮。较早试跑中，旧版和中间版本出现过预检超时，中间版一次签名升级测试的安装也因启动超时回滚。保留原有 30 秒限制。最终版在两种缓存设置下分别通过 5 项签名插件集成测试，包括生命周期快照、崩溃恢复和升级一致性。

#### P0 热请求优化与 4 场景 Release 复测

在独立 Linux x86_64 虚机（Rust 1.100.1，同一 Release Observability Wasm）上，实施 `Response` 写回后空闲备用实例预热、Wasmi 燃料分片 `QUANTUM = 1_000_000`、Linux 编译线程 `nice +10` 与 Release `cranelift-codegen`/`regalloc2` `opt-level = 2` 后，按 4 种缓存/引擎场景完整复测（每场景 `n=20` 次启动、`n=1000` 次热请求，全场景 `0` 失败；原始输出见 [Release 测量记录](activation-release-results.txt)）：

| 场景 | 基线 / 优化后 | 安装 (ms) | 首请求 P50 / P95 / P99 (ms) | 热请求 P50 / P95 / P99 (ms) | 峰值 RSS (KiB) |
| --- | --- | ---: | --- | --- | ---: |
| 1. 空缓存（`env -u HOME`） | 基线 | 1,316.05 | 35.09 / 40.71 / 46.83 | 1.52 / 2.72 / 4.05 | 27,068 |
| 1. 空缓存（`env -u HOME`） | 优化后 | 1,011.84 | 35.78 / 37.63 / 40.46 | 1.43 / **2.04** (-25.2%) / 3.31 | 25,284 |
| 2. 非空目录未命中（`modules/`） | 优化后 | - | 88.68 / 96.17 / 98.08 | 1.46 / 2.47 / 9.70 | 32,280 |
| 3. 预检缓存命中（新 `HOME`） | 基线 | 1,352.49 | 25.40 / 27.73 / 28.67 | 0.72 / 1.00 / 1.38 | 23,752 |
| 3. 预检缓存命中（新 `HOME`） | 优化后 | **922.62** (-31.8%) | 26.04 / 27.70 / 28.61 | 0.63 / **0.78** (-21.6%) / 1.05 | 22,860 |
| 4. 引擎切换后稳态（`n=1000`） | 优化后 | - | 24.81 (单次首调) | **0.68 / 1.25 / 1.34** | 22,188 |

#### 单独复测

从仓库根目录在受信任的 Unix 账号下运行下列命令。空的测试主目录需要位于该账号私有或不可被其他用户写入的路径下。每次测量使用新的测试主目录。可对相同可执行文件使用 `env -u HOME` 复测不保留跨挂载缓存的路径。Linux 上复现此次绑核方式时，可在两条运行命令的 `"$bench"` 前加 `taskset -c 0,1`。如需调整编号，前后两版需使用相同的 CPU 集合。

```bash
set -euo pipefail
cargo build --locked --release -p agistack-observability --no-default-features --target wasm32-unknown-unknown
cargo build --locked --release -p agistack-plugin-host -p agistack-bench \
  --bin agistack-plugin-host --test plugin_process --message-format=json > "${CARGO_TARGET_DIR:-target}/plugin-process-build.jsonl"
output="$(cd "${CARGO_TARGET_DIR:-target}" && pwd)"
bench="$(python3 -c 'import json,sys
print(next(m["executable"] for m in map(json.loads,sys.stdin) if m.get("executable") and m["target"]["name"]=="plugin_process"))' < "$output/plugin-process-build.jsonl")"
export AGISTACK_TEST_GUEST="$output/wasm32-unknown-unknown/release/agistack_observability.wasm"
export AGISTACK_BENCH_OBSERVABILITY_MODE=process
HOME="$(mktemp -d "$output/bench-home-XXXXXX")" "$bench" --include-ignored --nocapture --test-threads=1
env -u HOME "$bench" --include-ignored --nocapture --test-threads=1
```
