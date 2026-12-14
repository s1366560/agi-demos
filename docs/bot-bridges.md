# 连接 Bot 与 Agent

选择一个 Bot，点击左侧的 **连接**，在「Bot 和 Agent」中选择可接收委派的对象。宿主校验插件身份、租户、用户与角色，Bot Runtime 再限制每个 Bot 的授权目标。停用任一适配器不会停用其他适配器或独立 Bot。

## 内置 Agent

启用 `agistack.bot-agent-bridge` 与 `agistack.agent-runtime`，并为当前用户授予 `agistack.agent-runtime:write`。默认目标为 `agent:default`，其余目标由 Agent 公布的预设决定。

每次委派都有单独的 Agent 会话。普通会话列表、搜索、HTTP 操作和 WebSocket 订阅均不能读取这类会话。委派使用目标 Agent 自己的工具、工作区和权限。授权前应核对目标的执行环境。取消请求后，已完成的外部操作仍可能产生影响。

## 外部 ACP Agent

### Cloud 仅支持 Docker

为宿主配置环境变量 `AGISTACK_BOT_ACP_ENDPOINTS`。下面是一个模板，将镜像名、启动程序、租户和用户替换成实际值。管理员应先在 Docker 上部署受信的 ACP v1 镜像，确保它能以 UID/GID 65532 在空的 `/workspace` 中运行，未声明 VOLUME。宿主只检查本地镜像并锁定其 ID，不自动拉取。

```json
[{
  "name": "review",
  "transport": "docker_stdio",
  "tenant_id": "tenant-a",
  "user_id": "reviewer",
  "image": "registry.example.com/review-agent:1",
  "command": "/opt/agent/bin/review",
  "args": ["acp"],
  "workspace": "none",
  "allow_network": false,
  "timeout_ms": 300000,
  "memory_bytes": 268435456,
  "nano_cpus": 1000000000,
  "pids_limit": 128
}]
```

重启后启用 `agistack.bot-acp`，授予对应用户 `agistack.bot-acp:use` 并在 Bot 中选择目标。插件使用 `sandbox:duplex`、`process:acp` 和 `storage:journal:self`，需要凭据时通过 `secret:self` 解析自身 Vault 引用。配置中的 `secrets` 是环境变量名到该插件 Vault 键名的映射，例如 `{"MODEL_TOKEN":"review.token"}`。切勿写入密钥值。仅授权可信镜像和受控 Docker 守护服务，容器进程及拥有 Docker 管理权限的用户能访问注入的凭据。

- 默认空目录、无网络、不挂载宿主目录或 Docker Socket。禁止配置 `cwd` 和 `home`。Cloud 在首次启动和热启用时都拒绝本地程序。Docker 离线、镜像不可用时目标标记为不可用。
- 只有当宿主 `AGISTACK_SANDBOX_DUPLEX_NETWORK=true`、端点 `allow_network=true`、当前 Bot 已授权该端点联网三项同时满足时才使用 Docker bridge。其余会话使用 none。该开关独立于终端工具，bridge 可访问的内外网范围由部署方的 Docker 防火墙策略约束。
- 端点的 `workspace` 决定权限上限。选 `read` 可发送获准的只读文件副本。选 `changes` 可在隔离副本内提出修改，Bot 持有 read、write 和目录授权后逐文件请求审批。每个 Bot 的工作区及联网授权均绑定当前端点配置和镜像 ID，变化时需重新授权。
- 只传递相对路径的 UTF-8 文本文件，每批最多 256 个，每个最多 256 KiB，总计 2 MiB。拒绝越界路径、特殊文件、链接和删除。目录快照通过内存归档交换，解析时不在宿主解压。停止容器后才收集候选文件。用户可查看原文与提议内容，批准后由 Bot 走带版本校验的工具流程。冲突、断线或取消不会触发自动写回。
- 资源限制受宿主硬上限约束，默认最多 2 CPU、512 MiB 内存和 512 个进程，端点默认时限 5 分钟。容器移除 Linux capabilities、禁止提权、关闭 Docker 日志。完成、超时、取消和插件卸载都触发清理。启用 Docker 端点的宿主还会在启动时及每分钟复查专属名称和管理标签，仅回收硬租约已过期的双工容器。

### 授权更新与撤销

在「连接」中勾选 Docker 目标时，客户端只设置该端点的空目录和禁网授权。按需配置副本范围和联网。授权绑定租户、用户、端点、镜像 ID 与运行策略。更换镜像、参数、Vault 引用或策略后，旧绑定不能继续使用。保存 Bot 时会重新查询配置。如果端点已变更，先与管理员核实变更，再点击“重新授权”，从空目录和禁网开始设置。若从 Docker 切换为本地进程，请先取消勾选该目标并核实权限。

更换或解除工作区会取消文件副本授权。改为「只读」后，原来的「允许提出修改」会重置为空目录，可另行选择只读副本。即使本地审批方式为「自动执行」，Docker 提议仍须逐文件审批。移除协作目标会同时移除其联网和文件授权。复制 Bot 不继承任何授权。容器 Agent 发起的操作审批与宿主写回审批分开处理。每次写回只针对卡片中列出的一份文件。可在“任务”或“资料库 → 文件变更”逐项查看原文、提议内容和写入状态。已写入的文件不会因为后续文件发生冲突而被回滚。

### Desktop 可信本地程序


在运行宿主的机器上配置 `AGISTACK_BOT_ACP_ENDPOINTS`。下面的示例使用另一个 AGI Stack 进程。请替换程序、目录和身份，并提前创建工作目录。

```sh
export AGISTACK_BOT_ACP_ENDPOINTS='[
  {
    "name": "review",
    "transport": "local_stdio",
    "command": "/opt/agistack/bin/agistack-host",
    "args": ["--profile", "acp", "--data-dir", "/srv/agents/review-data"],
    "cwd": "/srv/agents/review",
    "tenant_id": "default",
    "user_id": "local-owner"
  }
]'
```

重新启动宿主并启用 `agistack.bot-acp`。具有 `agistack.bot-acp:use` 且身份完全匹配的用户可以在 Bot 设置中选择 `acp:review`。省略 transport 的旧端点沿用 local_stdio，仅在桌面模式启用。未配置端点时，外部目标列表为空。

- 程序和工作目录必须使用绝对路径。程序由管理员指定，直接使用参数数组启动。用户界面仅显示目标名称。对于同一租户和用户，重复名称会让整组配置失效。
- 仅配置可信程序，使用独立受限的操作系统账户或隔离容器。程序以宿主进程的操作系统身份启动，工作目录本身不能隔离文件或网络权限。外部 Agent 的工具策略由该 Agent 自行执行。
- 子进程默认获得最小化的环境变量，不继承宿主的 HOME 或模型凭据。请勿在启动参数中填写密钥或令牌。需要认证时，应在目标 Agent 的受保护凭据存储中预先配置。
- 每次委派启动一个独立进程，协商 ACP v1 后通过 stdio 建立会话，收集文本与工具动态。只支持单次同意或拒绝授权。客户端不会为对端提供本机文件系统或终端方法。
- 每帧最大 1 MiB，汇总文本最大 64 KiB。执行后连接中断、响应异常或超时会进入结果待确认状态。先在目标中核查执行结果，避免重复写入。

### Desktop 使用已登录的 Cursor CLI

在运行 Host 的同一台机器上使用已经登录的 `cursor-agent`。在受信的独立账号下准备一个空目录。管理员可按以下结构给指定端点设置 `AGISTACK_BOT_ACP_ENDPOINTS`。程序、工作目录和可选的 `home` 都必须是已存在的绝对路径。将示例替换成实际路径和用户作用域。

```json
[{
  "name": "cursor",
  "command": "/home/reviewer/.local/bin/cursor-agent",
  "args": ["--mode", "ask", "--sandbox", "enabled", "acp"],
  "cwd": "/srv/review/empty",
  "home": "/home/reviewer",
  "tenant_id": "default",
  "user_id": "local-owner"
}]
```

Cursor 启动脚本使用 HOME 找到自身的已有登录配置。仅显式配置的端点收到该值，委派内容不能指定或替换它。HOME 可能让子进程使用该账号自己的配置和已有连接，只应授予可信程序。不要把凭据填进 args、配置文件或任务。登录前即使 ACP 初始化成功，创建会话仍可能返回 -32000。宿主会提示需要登录，且不展示来自对端的错误详情。提示已经投递后若回执不明则保留待核实。

完成 Cursor 登录后仍可能遇到计费限制。对端声明 Cursor 登录方式并在提示结束时仅返回 `Add a payment method to continue` 或 `Upgrade your plan to continue`，适配器会将本次执行标为失败并提示付款方式或套餐限制。此时没有收到可用的验证结论。普通回答中引用这些词句不会触发这一状态。若对端仅返回流已关闭的诊断信息，保留结果待核实状态。

已登录的 Cursor 也可能在 `end_turn` 中只返回连接错误。适配器在分片期间暂缓发布疑似诊断前缀，对完整的单行 Cursor DNS、超时及服务错误回执返回脱敏的 `unknown`。任务已发往外部，仍需核对实际结果。普通回答中的引用和没有声明 `cursor_login` 的其他 ACP 端点沿用原有文本处理。未知回执不会触发自动重发或文件写回。

## 适配器协议

`bot.agent.v1` 和 `bot.acp.v1` 是内部请求主题，仅接受 `agistack.bot` 发出的命令。主体由已认证的宿主注入。调用方查询 `list` 后，以 `task_id` 和 `target` 标识委派。

ACP 的 `list` 同时返回可用 `targets` 和当前用户的 `endpoints`。后者包含 `target`、`transport`、`available`、`binding`、`workspace` 和 `allow_network`，不公开启动参数或凭据。Docker 的 `start` 必须附带当前 `binding`，可附加 `workspace`、`allow_network` 和 `files`。每个文件由 `path`、`content` 和 `version` 组成。成功回执的 `changes` 只返回新建和修改的文件，新建文件版本为 null。

| 操作 | 行为 |
|---|---|
| `start` | 快速返回运行中状态，后台独立处理请求 |
| `poll` | 返回当前状态、文本和可选审批 ID |
| `approve` | 以 `approval_id` 和 `approved` 提交一次性决定 |
| `steer` | 向仍在运行的内置 Agent 追加消息 |
| `cancel` | 请求停止当前委派，取消未决的 ACP 审批 |

Bot Runtime 持久化任务和收发记录。恢复内置 Agent 结果时只读取关联会话已完成且有有效输出的轮次。桌面与云端 ACP 插件都需要 `storage:journal:self`。活跃进程保存在内存，委派摘要、外部会话关联和最终回执保存在按插件、租户及用户隔离的事务日志中。先登记委派，再启动对端。进程失联后只核对原回执。未找到可验证的结果时保留未知状态，避免重复执行。相同委派 ID 携带不同内容会被拒绝。

## 消息与操作恢复

以下接口均位于 `/api/v1/p/agistack.bot`。旧客户端和既有数据可继续使用，日志沿用原作用域存储，无需新增表。

- `POST /messages` 使用稳定的 `message_id`。收到 202 只表示已入库。重连后先用 `GET /operations/{message_id}` 核对状态，只有 `not_found` 才展示由用户按原编号再次发送的选项。查询失败时只允许再次核对。草稿与最小回执按当前身份和会话保存在本机。
- `POST /control` 可传 `operation_id` 和 `expected_revision`。操作编号关联原回执，重复审批不会再次派发。版本过时或编号与内容冲突时返回 409。使用 `GET /operations/{operation_id}` 查询关联任务的最新状态。
- 任务结果未知时，`resolve` 需选择 `verified`、`unsatisfactory`、`not_executed` 或 `uncertain`。前三种必须附核实依据。只提交文字或选择未确认均会保留未知状态。已核实的外部结果交回主持 Bot 验收。选择 `stop_tracking` 会停止提醒并保留原状态与记录。
- 失败的主任务可以经用户确认后 `retry`。同一任务只能产生一个后继任务。重试前重新检查工作区与授权，结果未知的子任务须先核实。模型输出不完整、调用可能已计费或执行可能有副作用时，系统不会据此自动重发。

## 验证

在仓库根目录构建后运行离线测试。HTTP 场景使用独立的临时工作区、随机回环端口、脚本化 SSE 模型以及两个实际的 ACP 子进程，不需要模型密钥。默认长任务持续 30 秒。

```sh
cargo test -p agistack-host bot_bridges
cargo test -p agistack-storage-sqlite
cargo build -p agistack-host
python3 tests/bot_http.py --host target/debug/agistack-host
```

测试期间会查询进度、追加要求、并行派发、完成一次性审批并核实子进程收到取消通知，还会验证断线后进入结果待确认状态。最后在测试宿主停用现有 Agent，确认独立 Bot 仍可响应并完成后台任务。

### 真实容器测试

需要可用的本地 Docker 与已安装的 `python:3.12-alpine` 镜像。该测试使用独立的 Python ACP 对端，覆盖流式输出、审批、取消、断线、快照与热卸载，不调用外部模型服务。

```sh
cargo test -p agistack-sandbox-docker --lib duplex -- --include-ignored
cargo test -p agistack-host --bin agistack-host bot_bridges -- --include-ignored
python3 tests/bot_writeback.py
```

按 [客户端测试环境](bot-routines.md) 构建 Web、Electron 和 Host 并准备 Playwright。以独立临时目录运行真实客户端和真实容器，用本地脚本模型驱动测试。两个客户端分别验证提交授权、逐文件审批、并发修改冲突、任务和资料库中的文件预览。设置 `BOT_SCREENSHOTS` 可保存截图。

```sh
NODE_PATH="$pw/node_modules" node tests/bot_acp_ui.cjs both
```

需要验证容器网络授权时，可在单次测试进程内允许 Docker bridge。首轮只有宿主和端点允许联网，容器仍保持禁网。第二轮在界面中为该 Bot 的同一端点勾选联网，再由容器内脚本检查本地路由表。测试保持 Bot 终端禁网，容器内脚本不向外部发送请求。

```sh
BOT_ACP_TEST_BRIDGE=1 NODE_PATH="$pw/node_modules" node tests/bot_acp_ui.cjs chromium
```
