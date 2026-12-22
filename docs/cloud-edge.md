# 端云联调与故障恢复

桌面端主动连接云端，云端通过这条反向 WebSocket 隧道把任务发给用户的设备。浏览器可以登记在线状态和派发任务，不能代替桌面接单。执行位置按会话保存。

## 在本机运行

在同一工作树执行 `make init` 和 `make plugin-local PLUGIN=all`。分别在三个终端启动以下进程。

```sh
make dev LOCAL_MARKET=1
make dev-web
make dev-desktop LOCAL_MARKET=1
```

此开发市场使用工作树独立的签名、数据目录和本机 SQLite。需要 PostgreSQL 和 MinIO 时，请使用[云端存储设置](../README.md)和已信任的签名包。不要为连接开发市场而更改生产环境的信任设置。真实模型只需在实际执行任务的宿主上配置。双向测试需要两端各自可用。

1. 在 [Web](http://localhost:3000) 登录。在桌面端设置的 Cloud-Edge 页面填入云端地址 `http://127.0.0.1:8000`、该账号的有效凭据和设备名。线上使用 HTTPS。等待界面显示已连接，核对账号和设备编号。
2. 在浏览器的设备与远程任务页面确认桌面在线。新建会话，选择该桌面，发送一个可核对答案的纯文本问题。再在桌面端新建会话，切到云端，发送另一个问题。刷新页面，应能按原任务查回已完成的回复。
3. 在设备页手动派发任务，核对任务编号、目标设备和结果。要取消执行，请等设备确认取消。已完成的任务应保留原结果。要移除设备记录，先在设备上断开，再移除离线记录。
4. 单独验证本地执行时，桌面选择本地，Web 选择云端。两者均表示在当前宿主执行。选择指定设备时，即使选中本机，也会经过云端派发。

## 结果核对

- 操作使用原始 `operation_id`。普通回执只包含状态与关联标识。聊天界面仅在完成后按原会话、操作、任务、会话创建时间和版本读取正文。远端正文不会写进发起端的聊天历史或恢复队列。
- 刷新后需要登录原账号并恢复原连接与执行位置。切换目标、断线或更换账号可能暂时无法核对原操作。先恢复连接并查询原任务，避免再次发送。停止跟踪只会从当前客户端移除提示。
- 使用同一数据目录重启桌面端，已绑定的设备应自动重连并保留原设备编号。旧版本如果只保存了绑定，插件会在核对云端地址、租户和用户后恢复原编号。若编号无法读取或保存，先检查本地存储和目录权限，避免把新建的同名设备当作原设备。
- 设备拒绝远程派发时会记录失败。重试相同派发键会读回原结果。需要人工处理时，在原执行端核对真实审批或恢复请求。现有隧道没有可核验的远程批准回执。
- 远端会话当前支持文本。附件留在原宿主。云端的本机进程、浏览器、LSP 和桌面控制受[运行环境限制](plugin-upgrade/phase-5.md)。本机输入与窗口操作还取决于系统权限及锁屏状态。
- 模型通过 `list_user_devices` 和 `dispatch_device_task` 操作本人设备。调用方需使用带操作编号、经认证的会话。服务任务和匿名工具调用不能借用其他用户的设备权限。

## 可重复测试

```sh
make test-plugin-sessions
cargo test --locked -p agistack-cloud-edge --lib
```

[签名双端用例](../tests/e2e/plugin_cloud_edge.mjs)使用两个独立模型服务，验证真实 Host、登录、隧道、三条跨端执行路径、回执、工具、取消、拒绝策略和重连。CI 使用受控模型，避免依赖付费接口。配置专用的 `TEST_DATABASE_URL` 以及 `AGISTACK_MINIO_FIXTURE_ENDPOINT`、`AGISTACK_MINIO_FIXTURE_ACCESS` 和 `AGISTACK_MINIO_FIXTURE_SECRET` 后，还会运行 PostgreSQL 和 MinIO 用例。

### 本机双进程验证

配置上述四个专用 PostgreSQL 和 MinIO 测试变量后，在同一工作树运行以下命令。若未全部设置，用例只覆盖单机分支，不能据此确认跨副本派发。

```sh
make plugin-test-host
node --test --test-concurrency=1 \
  --test-name-pattern='T1-PCONT-11:|T3-PCOMB-04:|T4-PJOURNEY-03:' \
  tests/e2e/tiers/tier1_phase_runtime.test.mjs \
  tests/e2e/tiers/tier3_long_running_edge.test.mjs \
  tests/e2e/tiers/tier4_workbench_journeys.test.mjs
```

两个 Cloud Host 在本机分别启动，使用独立的临时数据目录和工作区、同一测试签名密钥、PostgreSQL 和 MinIO。当前 Host 仍从本地 SQLite `identity.db` 复核身份。为使两个进程看到同一成员记录，[测试辅助函数](../tests/e2e/tiers/cloud_edge_fixtures.mjs)仅在临时目录内用符号链接指向第一进程的测试身份库，并核对用户和租户编号及角色。两个数据库分别创建同名账号会生成不同的身份。线上多机部署需要一致的成员身份和授权数据，单独共享 PostgreSQL 与对象存储无法满足这个条件。请勿将测试用的 SQLite 符号链接用于生产部署。

用例验证 WebSocket 票据只能跨进程兑换一次，以及会话、附件和记忆的跨进程读取。T4 通过模拟设备隧道验证另一进程可见在线设备、发起派单、按原键重试并读取终态。这组自动测试使用受控模型。真实模型、操作系统权限和多机网络需要单独验证。

在 PostgreSQL 模式下，设备的最近有效连接按租户、用户和设备登记，心跳续期，断开或超时后停止接单。派发及取消请求通过同一用户的插件日志交接。只有对应连接可以领取指令，领取后不会自动重发。设备的终态回执用于确认执行结果和取消结果。若未确认送达，请用原任务编号查询。

从任一云实例移除设备会撤销当前隧道的接单资格。旧连接不能续期或重新写入设备记录，已完成的任务仍可查询。移除记录不会撤销登录凭据，仍持有有效凭据的设备可以重新连接。

另用独立测试数据库配置 `AGISTACK_EDGE_TEST_DATABASE_URL` 后，可运行下面的交接测试。请勿使用业务库。

```sh
cargo test --locked -p agistack-cloud-edge --lib -- --include-ignored --test-threads=1
```

关于未知结果、原操作恢复和人工介入，参见[恢复协议](recovery.md)。
