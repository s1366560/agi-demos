# 工作区授权与会话隔离

## 桌面工作空间和新会话

会话列表顶部的「工作区」栏提供搜索、筛选和添加工作区三个按钮。点击带加号的文件夹图标或按 Cmd/Ctrl + O，可一次选择多个本机仓库、已有 worktree 和普通目录。需要跨目录分批选择时，在筛选菜单中选择「浏览并添加工作区」，将目录加入列表后统一确认。第一个目录是默认主目录，同一主目录只对应一个工作区。

点击工作区名称旁的铅笔图标打开「编辑工作区」，可以重命名、添加或移除文件夹、调整顺序和设置主目录。清空名称会恢复主目录名。点击「保存」一次应用全部修改，点击「取消」或按 Esc 放弃修改。移除文件夹保留磁盘内容，编辑其他工作区不会切换当前工作区。点击目录数量可展开或收起该组的文件夹列表。

在已启用桌面工作空间插件时，全局新建、Cmd/Ctrl + N 和工作空间旁的加号都会打开本地草稿。输入框上方可以切换草稿的工作空间、勾选非空目录集合并指定本次主目录。工作空间旁的加号预选该组，展开分组只影响显示。输入内容、目录选择、Agent 预设与执行模式保存在本地。附件只在内存中暂存，重启后要重新选择。

- 当前分支沿用原目录。已检出的分支复用已有 worktree，对同一目录的修改彼此可见。选择 detached HEAD 会固定到相应提交。
- 未检出的本地分支在首次发送时创建隔离 worktree。远程跟踪分支来自本机 Git 引用，优先复用对应本地跟踪分支，无需联网。也可以选定基准分支后输入新分支名。
- 新工作树位于源目录同级的 `.agistack-worktrees` 中。需确保该位置也在允许范围内。系统保留原分支和未提交修改，不自动删除工作树。隔离工作树中的命令仍受沙箱约束，写入所选目录以外的共享 Git 元数据可能受限。
- 首次发送时核对注册表版本、授权和目标引用，准备工作树，使用预分配 ID 创建会话，再上传附件并发送。网络错误后保留草稿，按原 ID 和工作树目标核对已完成的步骤。已创建会话的环境只读。选择「使用此配置新建会话」沿用目录和工作树，聊天记录留在原会话。

## 授权与恢复

Desktop 的 `agistack.dev-workspace` 持有动态工作区。它从自己的作用域存储读取配置，校验目录后提供 `workspace.snapshot` 定向查询。Host 只传入启动单根。Cloud、Headless 和 ACP 不激活 Desktop 目录管理与终端，也不读取 Desktop 的历史挂载。

SQLite 升级到 `user_version=8` 时，在独占写入事务中将旧的 `workspaces` 设置复制到 `kv:default:agistack.dev-workspace:workspaces`。已有作用域值优先，旧数据原样保留，迁移只运行一次。每个工作区首次加载时获得稳定的 `workspace_id`。切换主目录保留 ID，目标已属于另一工作区时拒绝覆盖。插件重启与工作区变更都会推进注册表的 `revision`。

消费者先订阅生命周期与目录变更，再通过 `ScopedHostApi` 向目录提供者读取当前快照。查询要求 `event:request:workspace.snapshot` 以及默认租户平台授权。返回值包含 `workspace_id`、`revision`、主目录 `root` 和有序 `roots`。收到 `workspace.switched` 后按版本刷新，旧事件无法恢复被撤销的挂载。仅在从未接收过版本化快照时兼容来自原提供者、经平台认证的旧版无版本事件。提供者卸载时清空动态根和文件观察，目录移除后关闭对应终端。Bot 后台任务有独立授权和目录快照，前台目录切换不会改写其目标。

自定义名称按 `workspace_id` 保存。批量追加、排序和重命名使用 `PUT /workspace/folders` 以及读取时的 `revision`，整批解析规范路径并去重后一次提交。非当前工作空间通过 `workspace_id` 选择，创建会话无需切换全局工作空间。`GET /worktrees?view=options` 使用 `workspace_id`、`folder_root` 和 `revision`，返回本地分支、远程跟踪引用、上游关系和已授权工作树。

## 请求与回滚

客户端通过 `GET /workspace` 获取最新版本。切换工作区、修改目录列表、创建目录和 Git 工作树时带上 `revision`。版本冲突返回 HTTP 409，客户端重新获取状态，用户确认新目标后再操作。变更列表的每行保留读取时的版本。会话变更查询和回滚都携带 `session_id`。回滚使用所选行的 `folder_root`、`path`、`revision` 和 `file_version`，目标或文件版本改变后需重新检查。

文件的身份由绝对挂载根 `folder_root` 和真实相对路径 `path` 共同确定。显示标签 `folder_name` 不参与文件定位。多目录写入和回滚必须指定根。单根兼容旧版省略根的客户端。以下请求表示在第二个挂载目录中回滚一个文件。

```http
POST /api/v1/p/agistack.deliverables/revert?session_id=example
Content-Type: application/json

{"folder_root":"/projects/backend","path":"src/main.rs","revision":12,"file_version":"<value returned by changes>"}
```

文件树调用 `/fs/list` 时提供挂载根，响应项返回相对路径。Desktop 目录选择器在挂载之外浏览新工作区时使用绝对路径。仅默认租户平台管理员可通过 `/fs/mkdir` 的 `picker=true` 模式在挂载外创建新目录，必须提交当前版本，并继续遵守系统目录限制与 `AGISTACK_ALLOWED_WORKSPACE_ROOTS`。

## 会话与客户端

新建桌面会话的 `workspace_binding` 包含来源工作空间 ID、版本和有序目录，每个目录记录 `source_root`、实际执行路径 `path`、分支和 HEAD。第一项的路径同步写入 `workspace_root`。SQLite 版本 10 和 PostgreSQL 迁移 0006 为会话头添加可空的绑定字段。分叉与子 Agent 继承整个绑定。切换全局工作空间、调整目录列表或重启不会替换它。使用时重新检查路径、权限、仓库归属和检出状态。命名分支可以前进，detached HEAD 必须仍指向原提交。校验失败时中止，不回退到当前工作空间。

没有绑定字段的旧会话保持原语义。显式指定目录的会话只使用该目录，隐式多目录会话跟随当前工作空间，在轮次开始时固定有序目录快照，工具分发时重新核对。草稿通过 `selection` 仅从已存在且获授权的目标目录补全文件与技能。已有会话的对话补全查询 `/files` 和 `/skills` 时提交 `session_id`。文件内容、规则和工作流查询也支持该参数。服务端先向会话所有者请求 `agent.command.authorize`，再选取目录，授权失败时不会扩大查询范围。

当前项目规则按 `workspace` 阶段装入模型请求，首条持久化系统消息和压缩锚点保持不变。模型视图会移除旧格式的项目规则段和过期的注入式技能提示，原始记录仍可查阅。录制快照 24 在两次请求间重载规则，比较模型输入和持久化前缀。

Web 与 Electron 共享 Dev Workspace Provider 和状态存储。停用 Agent 后仍由工作区插件处理目录变更和原生目录菜单。全屏覆盖层打开时，后台工作区忽略原生目录命令。卸载时取消订阅、清空状态并丢弃迟到的响应。两个变更面板均按目录与路径区分同名文件。

## 回归验证

```sh
cargo test -p agistack-storage-sqlite --lib migrate_legacy_workspace
cargo test -p agistack-host --bin agistack-host workspace
cargo test -p agistack-harness --lib
cargo test -p agistack-snapshots --test phase4_usability_scenarios --test workspace_binding
pnpm --filter @agistack/dev-workspace-ui test
make test-plugin-clients
pnpm --dir apps/web test -- WorkspaceProvider MultiFolderWorkspace DevWorkbenchPanels Stage4Workbench
```
