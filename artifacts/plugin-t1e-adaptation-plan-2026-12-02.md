# T1e：Agent 应用服务与 HTTP 路由 ADAPT 计划

> 基线：`codex/shared-plugin-runtimes` @ `f032af2a1`（T1d #85、T1c #83 已合并）。
> 依据：`plugin-unpacking-ticket-plan-2026-12-01.md` 的 T1e、`artifacts/plugin-unpacking-move-keep-2026-12-01.md`。
> 本文是开工前的边界核对与切片计划，不是完成状态；本文件不移动业务代码。

## 1. 结论

T1e 不能按 T1a–T1d 的方式做整文件搬迁。当前 28 个应用服务文件同时定义了 20 个
`KEEP-HOST` 的 persistence provider、1 个 runtime module 和 1 个 host event publisher。
直接 `git mv` 会把 DB session/仓储 provider、后台任务管理器和宿主事件发布器一起带进包，
违反 P0 清单的 KEEP-HOST 边界。

T1e 需要一个**先拆文件、再走命令端口**的垂直切片：

1. 把每个文件中的应用服务定义与 KEEP-HOST provider 定义拆成独立模块；
2. 为宿主路由增加“取包 → 签发 grant → 调用 guest command”的统一分发；
3. 为包内应用服务增加受控的宿主数据端口（或把数据访问保留在宿主，包只接收结构化结果）；
4. 按路由族逐个 ADAPT，保留宿主授权、租户/项目隔离、DB session 和持久化。

## 2. 当前边界

### 2.1 应用服务文件与 manifest 归属

| 源文件 | 模块数 | 可 ADAPT/迁移 | KEEP-HOST |
| --- | ---: | --- | --- |
| `agent_binding_services.py` | 1 | `agent-bindings` |  |
| `agent_definition_management_services.py` | 2 | `agent-definition-management` | `agent-definition-repository-provider` |
| `agent_event_query_services.py` | 2 | `agent-event-query` | `agent-event-query-repository-provider` |
| `agent_execution_query_services.py` | 2 | `agent-execution-query` | `agent-execution-repository-provider` |
| `agent_execution_resume_services.py` | 1 | `agent-execution-resume` |  |
| `agent_graph_management_services.py` | 2 | `agent-graph-management` | `agent-graph-repository-provider` |
| `agent_message_history_services.py` | 2 | `agent-message-history` | `agent-message-history-repository-provider` |
| `agent_subagent_control_services.py` | 1 | `agent-subagent-control` |  |
| `agent_workflow_status_services.py` | 1 | `agent-workflow-status` |  |
| `ai_tool_services.py` | 2 | `ai-tool-services` | `ai-tool-tenant-provider` |
| `attachment_services.py` | 2 | `attachment-services` | `attachment-provider` |
| `background_task_services.py` | 3 | `background-task-services` | `background-task-access-provider`, `background-task-manager` |
| `conversation_collection_services.py` | 2 | `conversation-collection` | `conversation-created-redis-publisher` |
| `conversation_config_services.py` | 1 | `conversation-config` |  |
| `conversation_context_status_services.py` | 2 | `conversation-context-status` | `context-summary-provider` |
| `conversation_generation_services.py` | 1 | `conversation-generation` |  |
| `conversation_participant_services.py` | 1 | `conversation-participants` |  |
| `conversation_revision_services.py` | 2 | `conversation-revision` | `conversation-revision-provider` |
| `event_log_services.py` | 2 | `event-log-query-services` | `event-log-query-provider` |
| `reflection_services.py` | 2 | `reflection-services` | `reflection-provider` |
| `skill_evolution_repository_services.py` | 2 | `skill-evolution-repository` | `skill-evolution-repository-provider` |
| `skill_repository_services.py` | 3 | `skill-repository` | `skill-repository-provider`, `skill-version-repository-provider` |
| `subagent_management_services.py` | 2 | `subagent-management` | `subagent-repository-provider` |
| `subagent_selection_services.py` | 2 | `subagent-selection`（application + judgment） |  |
| `subagent_template_management_services.py` | 2 | `subagent-template-management` | `subagent-template-repository-provider` |
| `task_log_services.py` | 2 | `task-log-services` | `task-log-repository-provider` |
| `tenant_agent_config_services.py` | 2 | `tenant-agent-config-services` | `tenant-agent-config-provider` |
| `tenant_skill_config_services.py` | 2 | `tenant-skill-config-services` | `tenant-skill-config-provider` |

合计：28 个文件、51 个 manifest module；其中 28 个 application/judgment module 可迁，
20 个 persistence provider + 1 个 runtime + 1 个 host event publisher 必须留在宿主。

#### 2.1.1 必须留在宿主的 20 个 persistence provider

| # | Module ref | 源文件 | 保留理由 |
| ---: | --- | --- | --- |
| 1 | `persistence/agent-definition-repository-provider` | `agent_definition_management_services.py` | Agent 定义仓储；绑定 operation AsyncSession 与 SQL 仓储 |
| 2 | `persistence/agent-event-query-repository-provider` | `agent_event_query_services.py` | 会话事件查询仓储 provider |
| 3 | `persistence/agent-execution-repository-provider` | `agent_execution_query_services.py` | 执行记录仓储 provider |
| 4 | `persistence/agent-graph-repository-provider` | `agent_graph_management_services.py` | Agent graph 仓储 provider |
| 5 | `persistence/agent-message-history-repository-provider` | `agent_message_history_services.py` | 消息历史仓储 provider |
| 6 | `persistence/ai-tool-tenant-provider` | `ai_tool_services.py` | AI tools 的 tenant/user 解析；凭据与租户分配边界 |
| 7 | `persistence/attachment-provider` | `attachment_services.py` | 附件持久化；DB session 与对象存储元数据 |
| 8 | `persistence/background-task-access-provider` | `background_task_services.py` | 后台任务访问；DB session 与任务状态 |
| 9 | `persistence/context-summary-provider` | `conversation_context_status_services.py` | 上下文摘要仓储 provider |
| 10 | `persistence/conversation-revision-provider` | `conversation_revision_services.py` | 会话修订仓储 provider |
| 11 | `persistence/event-log-query-provider` | `event_log_services.py` | 事件日志查询仓储 provider |
| 12 | `persistence/reflection-provider` | `reflection_services.py` | reflection 仓储 + 项目成员读取 provider |
| 13 | `persistence/skill-evolution-repository-provider` | `skill_evolution_repository_services.py` | Skill evolution 仓储 provider |
| 14 | `persistence/skill-repository-provider` | `skill_repository_services.py` | Skill 仓储 provider |
| 15 | `persistence/skill-version-repository-provider` | `skill_repository_services.py` | Skill 版本仓储 provider |
| 16 | `persistence/subagent-repository-provider` | `subagent_management_services.py` | SubAgent 仓储 provider |
| 17 | `persistence/subagent-template-repository-provider` | `subagent_template_management_services.py` | SubAgent 模板仓储 provider |
| 18 | `persistence/task-log-repository-provider` | `task_log_services.py` | Task log 仓储 provider |
| 19 | `persistence/tenant-agent-config-provider` | `tenant_agent_config_services.py` | 租户 Agent 配置 provider |
| 20 | `persistence/tenant-skill-config-provider` | `tenant_skill_config_services.py` | 租户 Skill 配置 provider |

同文件里还有 2 个非 persistence 的 KEEP-HOST module：
`runtime/background-task-manager`（后台任务调度）和
`events/conversation-created-redis-publisher`（宿主事件发布器）。

### 2.2 HTTP 路由行（13 个模块）

`acp-routes`、`agent-pool-routes`、`agent-routes`、`ai-tools-routes`、
`attachments-upload-routes`、`background-tasks-routes`、`events-routes`、
`reflection-routes`、`skills-routes`、`subagents-routes`、`task-session-routes`、
`tenant-skill-configs-routes`、`voice-websocket-routes`。

这些模块目前注册的是宿主 `src/infrastructure/adapters/primary/web/routers/` 下的 FastAPI
endpoint；endpoint 内部直接依赖 application authority/service。ADAPT 后 endpoint 只保留
HTTP 解析、用户/租户/项目授权和响应映射，业务处理走包命令。

## 3. 为什么不能直接搬

1. **KEEP-HOST 与 ADAPT 同文件**：28 个文件里的 persistence provider 是 DB session、
   repository provider 和迁移权威，不能进签名包；应用服务定义与它们共享文件、共享相对
   import。整文件移动会同时改变 20 个 provider 的归属。
2. **guest bridge 没有通用数据端口**：`plugins/business/agent/guest/binding.py` 的
   `CommandPort` 只暴露固定的 `http`、`tenant_sessions`、`model_routes` 等方法；没有
   通用 repository/DB 回调，也没有 reflection/events/tenant-skill-config 等域的读端口。
3. **宿主路由没有统一分发**：现有 builtin route 直接注入 application authority；
   `dispatch_project_command` 只服务 generic optional-business route。要 ADAPT 一个
   builtin 路由族，需要把 package service、grant 签发、operation scope 和 progress
   转发接到该路由的依赖链上。
4. **本轮 PR 的规模**：51 个模块 + 13 个路由族一次改完会同时改变 public 路由注入、
   manifest entrypoint、catalog digest、provider 归属和测试 fixture，无法独立 review/回退。

## 4. 建议的垂直切片

### T1e-1（建议首个）：reflection 只读路由

- 范围：`reflection-services` 应用定义、`reflection-routes` 的 2 个 GET
  （`/playbooks`、`/reflection-verdicts`）。
- 拆分：`reflection_services.py` 只保留 `reflection-provider` 作为宿主模块；应用定义
  迁入包 backend，provider 仍由宿主 generation 发布。
- 端口：新增 `app.agent.reflection.playbooks` / `app.agent.reflection.verdicts` 命令；
  宿主只把“已授权、已租户/项目校验”的结构化查询结果交给包，或提供窄的 read port。
- 路由：`list_playbooks`/`list_reflection_verdicts` 改为 dispatch guest command；保留
  `get_current_user`、feature flag、项目成员校验和 404/403 映射。
- 验收：成员/非成员、跨项目、停用包、旧 generation 固定摘要、宿主无 reflection 业务
  import；单包升级/回退只影响该路由。

### T1e-2：AI tools 路由

- 范围：`ai-tool-services`、`ai-tools-routes` 的 2 个 POST。
- 需要先补 LLM client 的宿主端口（凭据、租户分配、取消/超时仍在宿主）；包只做
  prompt/响应映射。
- 验收：租户隔离、无 client 501、模型错误 500、包升级/回退。

### T1e-3：events 只读路由

- 范围：`event-log-query-services`、`events-routes` 的 2 个 GET。
- 拆分 provider 与 application；宿主保留 DB/feature flag/租户选择。
- 验收：feature 关闭、跨租户、分页/过滤、类型列表。

### T1e-4：tenant-skill-configs 路由

- 范围：`tenant-skill-config-services`、7 个读写路由。
- 宿主保留 SQL repository、租户权限和事件；包命令只接收结构化配置变更。
- 验收：读/写/启停/删除、并发 revision、停用包。

### T1e-5：其余路由族

- `skills-routes`（23 个 endpoint）、`subagents-routes`、`task-session-routes`、
  `attachments-upload-routes`、`background-tasks-routes`、`agent-pool-routes`、
  `agent-routes`、`acp-routes`、`voice-websocket-routes`。
- 每个路由族独立 PR；先只读、后写入；先小族、后 `agent-routes`/`voice`。
- `agent-routes` 与现有 `app.agent.*` guest 操作重叠，优先复用现有 dispatch。

## 5. 每个切片的统一验收

- 宿主 public 路径、请求/响应 schema、状态码不变；
- 授权顺序不变：认证 → 租户/项目成员 → 包安装/设备/发布者信任 → 业务作用；
- provider 仍在宿主：DB session、Alembic、repository、事件持久化；
- 失败保留旧 generation；停用/撤权后新请求不再进入包，旧请求完成原摘要；
- `make plugin-v2-contract-gate`、catalog `--check`、ruff/mypy、相关单测/集成通过；
- 无 UI 变更的 PR 不附前后截图；有页面变更时补 Before/After。

## 6. 本 PR 的非目标

- 不移动任何 `KEEP-HOST` provider、runtime module 或 host event publisher；
- 不改 public route 的 schema/状态码；
- 不把 DB session/迁移/租户授权放进包；
- 不一次性完成 51 个模块的 ADAPT。
