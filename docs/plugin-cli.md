# 在仓库外构建和签名插件

开发机用 `agistack-host plugin` 创建和构建项目。生产宿主直接安装预构建的 `.agipkg`，无需 Cargo、Node 或 pnpm。安装包只包含声明的入口和发布资源。签名不授予路由、存储、工具或事件权限。

## 创建项目

在仓库根目录运行下列命令。仓库通过 `rust-toolchain.toml`（含 `wasm32-unknown-unknown` 目标）与 `.node-version` 锁定 Rust 与 Node.js 工具链。`make init` 安装本地 JavaScript 依赖。SDK 尚未发布时用绝对路径 `AGISTACK_SDK_ROOT` 指向当前检出目录。仅在可信的开发项目中执行构建，Rust 项目可能包含构建脚本。

```sh
make init
cargo build --locked -p agistack-host -p agistack-plugin-host
export AGISTACK_SDK_ROOT="$PWD"
export PATH="$PWD/target/debug:$PATH"
mkdir -p "$HOME/agistack-examples"
cd "$HOME/agistack-examples"
agistack-host plugin init acme.hello --template ts-fullstack
agistack-host plugin check acme.hello --strict
agistack-host plugin pack acme.hello --out-dir dist
agistack-host plugin pack acme.hello --out-dir repeat
cmp dist/acme.hello-0.1.0.agipkg repeat/acme.hello-0.1.0.agipkg
```

目录名是插件 ID。`init` 不覆盖已有项目。前五种模板带 Schema 2.1 清单 `agistack-plugin.toml`，`rust-process` 生成 Schema 2.2 独立进程清单，均包含本地化示例。

| 模板 | 可修改的内容 |
| --- | --- |
| `rust-wasm` | `backend/src/lib.rs` 实现 Rust Guest 和 `GET /hello`，`ui/src` 提供前端 |
| `rust-process` | `backend/src/lib.rs` 实现 Schema 2.2 独立进程 Rust Guest，`GET /hello` 按请求启动，`ui/src` 提供前端 |
| `ts-fullstack` | `backend/src/index.ts` 通过 QuickJS 执行，`ui/src` 通过 SDK 访问 `/hello` |
| `ui-only` | 纯客户端视图，前端使用宿主提供的共享模块 |
| `mcp-bundle` | 按实际服务修改清单中的 MCP 服务器声明和权限 |
| `declarative` | 由宿主渲染的声明式设置插槽 |

`check` 校验清单、入口、权限与本地化数据，并构建声明的后端和 UI。`--strict` 还检查宽泛授权和 `locale/en.json`、`locale/zh-CN.json` 的完整性。源码模式的 `pack` 使用严格检查。QuickJS 插件会同时生成 `backend/entry.mjs` 和 `backend/entry.qjsc`。相同输入和工具链的两次打包应给出相同的字节和 SHA-256。签名操作另行记录时间。

已有构建流程可用 `plugin pack <dir> --prebuilt --out-dir <dir>` 导入独立的发布目录。输入使用 `agistack-plugin.json` 和已构建的 `backend/`、`ui/` 等资源。只放可发布文件，输出目录置于输入之外。已有签名、摘要、制品元数据和外部字节码会被拒绝。该模式不会检查 TypeScript 源码或运行 Rust 构建，调用方负责原始项目的检查。包上限 64 MiB，单个文件上限 16 MiB。

## 独立进程插件（Schema 2.2）

```sh
agistack-host plugin init acme.reports --template rust-process
agistack-host plugin check acme.reports --strict
agistack-host plugin pack acme.reports --out-dir dist
```

模板把执行位置和启动时机写入签名清单：

```toml
[runtime]
kind = "wasm_module"
entry = "backend/plugin.wasm"
parallel = true
execution = "process"
activation = "on_request"
```

按下文的[签名和验证](#签名和验证)步骤将 `pkg` 设为 `dist/acme.reports-0.1.0.agipkg`，确认宿主信任发布者后安装。`--accept-risk` 无法替代受信签名。安装和更新时先用短期进程检查激活能否成功。打开 **Hello** 视图并点击 **Say hello**，首个通过鉴权的 `GET /api/v1/p/acme.reports/hello` 启动该租户的工作进程，应看到 `Hello from Rust`。未通过鉴权的请求不会启动工作进程。

进程模式仅支持需要鉴权且一次返回完整响应的 GET 路由。每条路由都要声明精确的 `route:register:<path>` 权限。跨插件查询可声明具体的 `event:request:<topic>` 权限，示例见[观测插件](../plugins/agistack.observability/agistack-plugin.toml)。视图、客户端插槽和可选宿主通知（`optional = ["ui:notify"]` 搭配 `ui.isolation = "sandbox"` 与 `[ui.notifications]`）可随清单注册。插槽须声明 `renderer = "client_module"` 与入口、`ui:client_module` 和对应的 `ui:slot:<slot>` 权限，参见[工作区面板](../plugins/agistack.rightbar/agistack-plugin.toml)。通配授权、宿主服务、存储、密钥与后台事件处理均不在此模式的支持范围。

## 声明宿主通知

带客户端模块的新模板已声明 `ui.isolation = "sandbox"`。插件在自己的区域内管理菜单、表单和局部反馈。需要在用户离开页面后继续提示时，将下列字段合并进已有的 [Schema 2.1 清单](../schemas/agistack-plugin.schema.json)。保留插件自己的必需权限。

```toml
[permissions]
required = ["ui:client_module", "ui:view"]
optional = ["ui:notify"]

[ui]
isolation = "sandbox"

[ui.notifications]
types = ["notice"]
actions = ["open_record"]
```

`ui:notify` 只能作为可选权限，必须与 `ui.notifications` 一起声明。只需显示就地反馈的插件可以省略两者。普通通知使用 `notice`。如果没有详情入口，可以省略 `actions`。宿主负责全局显示位置，声明任意弹层位置或执行动作会导致清单校验失败。

需要在重启后恢复待处理事项时，参考[聊天插件](../plugins/agistack.agent-runtime/agistack-plugin.toml)的声明。将 `action_required` 加入 `types` 后，必须提供 `actions = ["open_record"]`、非空的 `reasons` 和 `pending_source`。其中 `pending_source` 指向插件内部的具体相对路径，如 `/operations/pending-notices`。它必须匹配唯一的已声明 GET 路由，使用 `unary` 响应、强制认证和该插件的 `:read` 权限。宿主只在对应路由注册权限有效时提供读入口。打开记录后仍由插件完成业务核实。

管理员在安装或升级时可以选择授权。API 单项请求使用 `allow_notifications` 和检查结果中的 `expected_sha256`。批量安装在已确认的安装计划中用 `notification_grants` 列出勾选的插件 ID。批量更新在各自的 `reviewed_updates` 条目中选择 `allow_notifications`，其余预览字段保持原样。省略选择时，首次安装默认关闭，升级仅保留此前已授权且当前仍声明的通知权限。历史通配符不会自动开启普通通知。管理员单独授予或撤销 `ui:notify` 时，已打开的客户端会刷新授权，运行中的任务和插件界面保持可用。个人静音只影响本人的提醒。

### 发布与撤回

同一问题使用稳定的局部 ID。用户正看着出错面板时，面板就地说明原因。切换页面后用同一个 ID 更新可见性，铃铛会接管提醒。操作成功时撤回问题。以下示例中的 `openRecord` 只打开原记录，不能重放上一次写入。

```ts
function reportSyncIssue(inline: boolean) {
  sdk.ui.publishNotice?.({
    id: 'sync',
    title: '暂时无法刷新记录',
    inline,
    action: { id: 'open_record', label: '查看记录', run: openRecord },
  });
}

function onSyncSuccess() {
  sdk.ui.withdrawNotice?.('sync', 'resolved');
}
```

宿主从当前 SDK 和租约确定来源。普通通知必须同时满足清单声明、当前授权与个人偏好。静音和撤权会清理对应的普通提醒及回调。Cloud 在同一租户下按账号同步偏好。Desktop 按本机身份保存。通知正文、操作记录和核实证据都不会随偏好同步。

`action_required` 由宿主从已授权的只读来源拉取，不能通过 `publishNotice` 创建。接口返回 [PendingNoticePageDto](../packages/plugin-contracts/src/generated/PendingNoticePageDto.ts)，每项包含记录标识、版本、序号和声明过的原因。视图用 `onPendingNotice` 接收用户选择的标识和版本，用 `showingPendingNotices` 告知宿主当前可见的记录，业务处理后调用 `refreshPendingNotices`。普通提醒的静音开关不影响待处理事项。详见[逐项核实与恢复](recovery.md)。

### 客户端边界

缺少隔离声明的旧客户端模块暂停加载，用户可从插件中心更新。独立页面使用不含 `allow-same-origin` 的 iframe。跨区域操作由宿主校验和定位，插件不能把宿主 DOM 节点、通知存储或桌面 IPC 当作 SDK 使用。

宿主将通过校验的 JavaScript 和样式作为数据交给独立文档。页面、设置、侧栏、工具栏、右栏布局和标签正文都遵循相同边界。插件可以在获分配的区域内自选组件、样式和状态管理。跨区域菜单与浮窗由宿主校验触发条件、分配显示范围，通知铃铛与通知中心始终由宿主绘制。未声明或未获授权的普通通知不会显示。界面模块缺失或不兼容时，宿主仍可根据授权检查待处理事项。

每个文档独享一条随文档销毁的消息通道。宿主从已装配的入口确定插件、角色和权限。插件之间不能传递组件、DOM 节点、函数或可变的状态容器。

- 聊天主文档负责会话和核实流程。侧栏按版本更新会话摘要与状态，搜索、切换、改名等操作由主文档处理。发送消息后，客户端等待宿主返回实际写入结果。连接中断时按已有操作编号查询回执，不能把通道投递成功当作业务完成。
- 工作区控制器发布包含修订号的目录快照，聊天按快照读取草稿选项。创建工作树、文件操作、终端连接和系统目录选择仍由对应的受限接口处理。
- 布局控制器返回标签位置和可见性。宿主将各标签的独立文档限制在批准的区域内。跨栏移动复用原文档及终端连接，切换会话时重新绑定。

验证入口见 [签名客户端验收](../tests/e2e/plugin_signed_ui.mjs)、[右栏交互](../tests/e2e/plugin_rightbar.mjs)和[通知与恢复](../tests/e2e/plugin_notifications.mjs)。验收应使用本次构建的插件包和独立配置目录。已安装的旧包需要通过插件中心显式升级。

## 在工作区添加标签

Schema 2.1 插件可以在 `agistack-plugin.toml` 中声明一个标签。把以下权限合并到已有的 `permissions.required`，从 `ui/src/index.tsx` 导出 `Notes` 组件。组件可通过 `PluginSlotProps<RightbarTabProps>` 访问当前会话、可见状态和标签参数。

```toml
[permissions]
required = ["ui:client_module", "ui:slot:rightbar.tab.body"]

[ui]
isolation = "sandbox"

[[ui.slots]]
slot = "rightbar.tab.body"
id = "notes"
title = "Notes"
scope = "session"
renderer = "client_module"
entry = "ui/client.mjs"
export_name = "Notes"
tab = { locations = ["right", "bottom", "float"], keep_mounted = true }
```

`scope = "session"` 要求先选择会话。允许在未选中会话时使用的标签可声明 `session_maybe`。`tab = {}` 默认只在右栏打开一个实例。设置 `multiple = true` 可打开多个实例。设置 `default_location` 时应将该位置列入 `locations`。省略整个 `tab` 会保留旧插槽行为，开始页不添加入口。

可选的 `rightbar.tab.title` 和 `rightbar.guide` 分别控制标签标题和开始页说明，需单独授权，并与本插件的标签主体使用相同的 `id` 和 `scope`。替换布局可贡献根插槽 `workspace.rightbar`，如需底栏则在同一插件声明 `workspace.bottom`。可参考[默认布局](../plugins/agistack.rightbar/)和[第三方标签与替换布局的签名包测试](../tests/e2e/plugin_rightbar.mjs)。

## 本地调试

### 通过本地插件市场安装

在仓库根目录运行 `make init` 并安装 Rust 的 `wasm32-unknown-unknown` 目标。以下示例将计划插件打包到当前工作树的开发目录，再启动独立的 Desktop 环境。

```sh
make plugin-local PLUGIN=agistack.plan-todo
make dev-desktop LOCAL_MARKET=1
```

打开插件市场，默认进入 **本地开发**。点击 **刷新本地索引**，查看插件、预检权限并确认安装。修改源码后在另一终端重复第一条命令，刷新本地索引并选择 **重新安装**。调试时可以沿用同一版本号。如果预检后制品内容发生变化，请刷新并重新预检。打包本身不会触发安装。

`PLUGIN` 也接受仓库外的源码目录，例如 `make plugin-local PLUGIN="$HOME/agistack-examples/acme.hello"`。要打包 `plugins/` 下所有带清单的项目，运行 `make plugin-local PLUGIN=all`。这些命令调用 `plugin publish` 进行严格构建、签名并原子替换同名制品。只对可信源码使用此命令，Rust 构建脚本会在开发机执行。

Web 开发使用 `make dev LOCAL_MARKET=1`，另开终端运行 `make dev-web`。此模式使用回环地址和独立 SQLite 数据目录，忽略项目 `.env` 中的存储配置。启动前仍需取消终端导出的 PostgreSQL 和 S3 连接变量。Cloud 保持登录验证，首次使用请按[本地管理员配置](model-network.md)初始化账户。

两种启动命令都会按对应 Profile 的 `default_plugins` 补齐缺少的签名包，供宿主首次安装。首次运行任一开发命令会在 `$HOME/.agistack/dev/<工作树路径摘要>/` 创建私有目录，终端会打印制品目录。

| 子目录 | 用途 |
| --- | --- |
| `archives/` | Cloud 和 Desktop 共用的本地索引及首装目录，仅存放签名制品 |
| `keys/` | 可重复签名的开发私钥 `publisher.key` 和公钥 `publisher.pub`，请勿提交或分发私钥 |
| `data/cloud/`、`data/desktop/` | 分别存储两个开发环境的数据库与 Profile。仅创建环境时写入开发公钥，后续打包和启动都不会覆盖或恢复信任名单 |

### 在已有环境启用本地索引

若已有可信发布者和签名包，可直接设置 `AGISTACK_LOCAL_MARKET_DIR` 指向宿主上的制品目录，例如 `AGISTACK_LOCAL_MARKET_DIR="$PWD/dist" make dev-desktop`。直接启动宿主时可指定 `--local-market-dir <目录>`，优先于环境变量。此方式不传 `LOCAL_MARKET=1`，沿用当前数据目录、信任配置和首装设置。仅支持回环 Desktop 和显式使用本机 SQLite 的回环 Cloud。安全模式会关闭本地索引。

手动接入时，用当前环境已信任的发布者密钥向所选目录打包。`make plugin-local` 始终写入独立开发目录。下面的命令在仓库根目录运行，先将 `PUBLISHER_KEY` 设为已有私钥的文件路径。

```sh
export AGISTACK_LOCAL_MARKET_DIR="$PWD/dist"
mkdir -p "$AGISTACK_LOCAL_MARKET_DIR"
target/debug/agistack-host plugin publish plugins/agistack.plan-todo \
  --key "$PUBLISHER_KEY" --target "dir://$AGISTACK_LOCAL_MARKET_DIR"
```

### 本地索引与安装规则

本地视图只扫描目录第一层的 `.agipkg` 普通文件，跳过符号链接和验签失败的包。相同 ID 和版本出现不同内容时，该版本会被排除。移除冲突文件后重新刷新。默认展示最高稳定版，只有预发布版本时展示最高预发布版。重装保留原配置，界面禁用低于已安装版本的操作。切换到 **在线市场** 可继续浏览线上发布。线上更新检查会跳过从本地索引安装的插件，线上套装也不会自动选用开发目录中的同名包。

使用 API 时，从 `GET /api/v1/plugins/market/indexes` 找到宿主管理的 `local_dir` 索引。搜索与刷新都显式传入 `index_id=agistack-local`。将选中版本的 `install_spec` 原样交给预检，确认后在安装请求的 `spec` 或更新请求的 `local_spec` 中提交同一个值。两种请求的 `expected_sha256` 均使用预检返回的 `package_sha256`，索引中的归档摘要仅用于识别具体制品。

### 直接监听项目并部署

在同一台机器启动测试宿主。将测试宿主颁发的凭据经进程环境 `AGISTACK_API_TOKEN` 提供给 CLI，避免在命令参数、项目文件或日志中放入凭据。以下命令仅适用于可丢弃的本地开发环境。

```sh
agistack-host plugin dev acme.hello --host http://127.0.0.1:8000 --once --accept-risk
```

`dev` 限回环地址。它通过正常的预检与安装队列等待结果。去掉 `--once` 后会监听项目改动并重新部署。`--accept-risk` 显式接受本地未受信开发包，不能跳过兼容性检查或放宽 Cloud 策略。若安装被拒绝，可在插件管理页查看任务原因。详细的离线验证见 `make test-plugin-cli`。

## 签名和验证

在可信的发布机生成密钥。私钥是 PKCS#8 文件，保存在项目和制品目录外。相邻的 `publisher.pub` 是 Base64 编码的公钥。`keygen` 不覆盖已有文件。以下示例生成新公钥表，已有信任配置应由管理员审核后合并。

```sh
keys="$HOME/.agistack/keys"
agistack-host plugin keygen --out "$keys/publisher.key"
pkg="dist/acme.hello-0.1.0.agipkg"
agistack-host plugin sign "$pkg" --key "$keys/publisher.key"
agistack-host plugin verify "$pkg"
node -e 'const fs=require("node:fs"), key=fs.readFileSync(process.argv[1],"utf8").trim()
fs.writeFileSync("trusted-keys.json",JSON.stringify([key]),{flag:"wx"})' "$keys/publisher.pub"
agistack-host plugin verify "$pkg" --trusted-keys trusted-keys.json
```

`sign` 校验原包后原子替换文件。`verify` 要求有效签名，输出签名后整个文件的 SHA-256 和发布者 ID。`self-signed` 只表明签名有效。`--trusted-keys` 还要求匹配受信发布者。只有受信签名包中与当前 QuickJS 引擎、原始源码及执行包装一致的字节码才能进入实例池，其余可接受的包从源码编译。签名或摘要无效时整个包被拒绝。

同版本重新发布时可用 `plugin verify <新包> --trusted-keys trusted-keys.json --same-payload-as <已发布包>` 检查两份签名、签名者和完整内容摘要。时间戳不同不影响比较。内容或签名者变化时应递增版本。

## 宿主安装与更新

1. 通过独立可信渠道核对发布者公钥。宿主从 `<data-dir>/profiles/<profile>/trusted_publishers.json` 读取公钥数组，也接受由密钥 ID 到公钥的映射。[验签实现](../crates/plugins/src/agipkg/signature.rs)默认内置官方发布者公钥，构建时可通过 `AGISTACK_OFFICIAL_PUBLISHER_KEY` 覆盖。CLI 使用的本地公钥表不会自动更改运行中宿主的信任配置。
2. 在插件管理页预检宿主可访问的制品路径或市场条目。Web 与 Desktop 展示宿主验签结果。`POST /api/v1/plugins/inspect` 返回的 `package_sha256` 绑定解包内容和信任判断，安装时通过 `expected_sha256` 回传。发布后下载校验使用整个制品的 SHA-256。两者用途不同。
3. Cloud 对外部安装要求受信发布者。当前安装在整个 Profile 生效，暂不提供租户级开发例外。Desktop 与 Headless 可显式接受开发风险并留下记录。兼容性豁免需另行确认。任何环境都拒绝无效签名和篡改。随宿主发布的内置目录条目沿用原有来源校验。
4. 更新前保留已验签的旧版本。安装失败时检查旧路由和配置。启动和重新挂载会复核内容与信任。签名机制引入前安装的旧包仅在原安装记录与目录内容相符时兼容读取。撤销公钥后应停用已运行的实例，避免等待下一次重新挂载。紧急恢复可用 `--disable-external-plugins` 启动宿主。

使用 `plugin index-gen` 生成市场索引时，参见[静态插件市场](plugin-market.md)。生成索引不对外发布文件。

### 首次安装

`default_plugins` 定义首次安装的包。所有 Profile 都安装 `agistack.llm-router`、`agistack.agent-runtime` 和 `agistack.tools-workspace`。Cloud 和 Desktop 在后台安装这些包及 `agistack.rightbar`，Desktop 还安装 `agistack.dev-workspace`。Headless 与 ACP 等待安装完成后再接受首个请求。已有 Profile 可在市场单独安装侧栏，也可选择 Developer Workstation 组合包。文件、终端、变更和计划标签需要相应的业务插件声明入口，已安装旧包需单独升级。

1. 用 `--seed-plugins-dir <路径>` 或环境变量 `AGISTACK_SEED_PLUGINS_DIR` 指向宿主可读的签名制品目录，启动参数优先。先匹配 `<id>.agipkg`，否则选择 `<id>-<版本>.agipkg` 中最高的稳定语义版本。只有缺包时才访问内置官方签名索引。已找到的包校验失败会直接报错。
2. 仓库开发可运行 `make plugin-seeds`，按输出设置两个临时目录变量并选择 Cloud 或 Desktop 启动命令。该目标构建七个签名包，仅将临时发布者公钥写入新目录的各个 Profile。开发用的制品目录还包含可选的变更和计划插件，可在插件管理页通过制品路径安装。结束时删除临时私钥。需要脱机首装时请备齐对应 Profile 所需的所有包。
3. 已有安装目录、配置补丁或版本记录的 Profile 不自动补装。首次安装状态保存在 `<data-dir>/profiles/<profile>/.bootstrap-state.json`，中断后从未成功的步骤继续。管理员通过 `GET /api/v1/plugins/bootstrap` 查询进度，修复错误后通过 `POST /api/v1/plugins/bootstrap/retry` 重试。已成功的步骤在用户停用、卸载后不会重做。
4. `--skip-default-plugins` 仅跳过本次自动安装。显式传入 `--plugin-package` 时也跳过默认列表。安全模式 `--disable-external-plugins` 同时禁止启动补装、首装重试和市场批量安装。这些选项不会清除先前进度。

### 升级已有工作区

1. 使用同一次构建的宿主、Web 客户端和可信签名包。先在插件管理页更新已使用的业务插件。此版本的 `agistack.dev-workspace` 和 `agistack.plan-todo` 变更了授权声明，新宿主会跳过与服务契约不匹配的 0.2.1 包。若已安装列表中没有旧包，直接安装相应的 0.2.2 制品即可。保留原 Profile 和配置。
2. 安装并启用 `agistack.rightbar`。文件和终端由 `agistack.dev-workspace` 提供，变更由 `agistack.deliverables` 提供，计划由 `agistack.plan-todo` 提供。这三个业务插件从 0.2.2 版开始提供标签。聊天页的底部面板按钮需要 `agistack.agent-runtime` 0.2.3 或更新版本。未安装的业务插件不会占用开始页。终端在用户请求创建时启动。
3. 在聊天页按 **Cmd/Ctrl+Alt+B** 打开右栏。替换布局时启用新布局并停用原布局。如果两者同时启用，按根插槽的 `order` 从小到大选择，数值相同时按完整 ID 排序。停用所有布局后仍可使用聊天。关闭终端标签会保留进程，点击终端中的终止按钮或删除所属会话会结束进程。

### 无 HTTP 的启动补装

在目标 Profile 已经信任发布者、且两个制品来自同一套兼容构建时，可直接运行下面的本地回合。

```sh
LLM_PROVIDER=local LLM_MODEL=echo AGISTACK_MODELS_DEV_OFFLINE=1 agistack-host \
  --profile headless --data-dir ./local-data --workspace "$PWD" \
  --plugin-package ./dist/agistack.llm-router-0.2.3.agipkg \
  --plugin-package ./dist/agistack.agent-runtime-0.2.3.agipkg \
  --prompt "Hello"
```

四种 Profile 均支持重复传入本地 `--plugin-package`。预检会验证签名、兼容性、路由传输和必需依赖。使用 `event:request:host.service.*` 的包必须明确声明一个具体服务，并且始终需要受信发布者。启动参数仅补装缺失的包，跳过已安装项，切换和升级使用管理接口。预检成功后按依赖逐包提交，实际挂载失败只回滚该包。`--disable-external-plugins` 优先于补装。`make headless` 使用临时密钥和目录执行同一流程。
