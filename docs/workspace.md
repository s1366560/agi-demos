# 工作区授权与会话隔离

## 授权与恢复

Desktop 的 `agistack.dev-workspace` 持有动态工作区。它从自己的作用域存储读取配置，校验目录后提供 `workspace.snapshot` 定向查询。Host 只传入启动单根。Cloud、Headless 和 ACP 不激活 Desktop 目录管理与终端，也不读取 Desktop 的历史挂载。

SQLite 升级到 `user_version=8` 时，在独占写入事务中将旧的 `workspaces` 设置复制到 `kv:default:agistack.dev-workspace:workspaces`。已有作用域值优先，旧数据原样保留，迁移只运行一次。每个工作区首次加载时获得稳定的 `workspace_id`。切换主目录保留 ID，目标已属于另一工作区时拒绝覆盖。插件重启与工作区变更都会推进注册表的 `revision`。

消费者先订阅生命周期与目录变更，再通过 `ScopedHostApi` 向目录提供者读取当前快照。查询要求 `event:request:workspace.snapshot` 以及默认租户平台授权。返回值包含 `workspace_id`、`revision`、主目录 `root` 和有序 `roots`。收到 `workspace.switched` 后按版本刷新，旧事件无法恢复被撤销的挂载。仅在从未接收过版本化快照时兼容来自原提供者、经平台认证的旧版无版本事件。提供者卸载时清空动态根和文件观察，目录移除后关闭对应终端。Bot 后台任务有独立授权和目录快照，前台目录切换不会改写其目标。

## 请求与回滚

客户端通过 `GET /workspace` 获取最新版本。切换工作区、修改目录列表、创建目录和 Git 工作树时带上 `revision`。版本冲突返回 HTTP 409，客户端重新获取状态，用户确认新目标后再操作。变更列表的每行保留读取时的版本。回滚只使用该行的 `folder_root`、`path`、`revision`。

文件的身份由绝对挂载根 `folder_root` 和真实相对路径 `path` 共同确定。显示标签 `folder_name` 不参与文件定位。多目录写入和回滚必须指定根。单根兼容旧版省略根的客户端。以下请求表示在第二个挂载目录中回滚一个文件。

```http
POST /api/v1/p/agistack.deliverables/revert
Content-Type: application/json

{"folder_root":"/projects/backend","path":"src/main.rs","revision":12}
```

文件树调用 `/fs/list` 时提供挂载根，响应项返回相对路径。Desktop 目录选择器在挂载之外浏览新工作区时使用绝对路径。仅默认租户平台管理员可通过 `/fs/mkdir` 的 `picker=true` 模式在挂载外创建新目录，必须提交当前版本，并继续遵守系统目录限制与 `AGISTACK_ALLOWED_WORKSPACE_ROOTS`。

## 会话与客户端

显式指定目录的 Agent 会话只从该目录加载项目规则、技能与资源、工作流和文件。隐式多目录会话在轮次开始时固定有序目录快照，工具分发时重新核对。目录变化会使旧快照失效。对话补全查询 `/files` 和 `/skills` 时提交 `session_id`。文件内容、规则和工作流查询也支持该参数。服务端先向会话所有者请求 `agent.command.authorize`，再选取目录，授权失败时不会扩大查询范围。

当前项目规则按 `workspace` 阶段装入模型请求，首条持久化系统消息和压缩锚点保持不变。模型视图会移除旧格式的项目规则段和过期的注入式技能提示，原始记录仍可查阅。录制快照 24 在两次请求间重载规则，比较模型输入和持久化前缀。

Web 与 Electron 共享 Dev Workspace Provider 和状态存储。停用 Agent 后仍由工作区插件处理目录变更和原生目录菜单。全屏覆盖层打开时，后台工作区忽略原生目录命令。卸载时取消订阅、清空状态并丢弃迟到的响应。两个变更面板均按目录与路径区分同名文件。

## 回归验证

```sh
cargo test -p agistack-storage-sqlite --lib migrate_legacy_workspace
cargo test -p agistack-host --bin agistack-host workspace
cargo test -p agistack-harness --lib
cargo test -p agistack-snapshots --test phase4_usability_scenarios
pnpm --dir apps/web test -- WorkspaceProvider MultiFolderWorkspace DevWorkbenchPanels Stage4Workbench
```
