# 物理拆包 P0：277 个 builtin 模块 move/keep 清单

> 基线：`codex/shared-plugin-runtimes`（PR #51）@ `7b041d825`。
> Manifest: `config/plugin-manifests-v2/memstack-runtime-kernel.v2.json` @ sha256 `41cd4f40e2195bd077237d2e3f80808025eee488d36932275d33d31cee6703cf`。
> 生成时间：2026-12-01 17:20 +0800。
> 依据：`artifacts/plugin-unpacking-ticket-plan-2026-12-01.md` 的四批/T1–T10 拆分。
> 这是 worker 生成的待 review 清单；每个后续 ticket 开工前仍需按实际代码复核。

## 关键边界（开工前必读）

PR #51 的 `src/tests/unit/infrastructure/plugins/v2/test_phase5_host_residuals.py` 把
“可由包 backend 提供、但仍由 kernel manifest 装配”的源文件集合冻结为 5 个
Environments/Automation substrate；`production_bundle.py` 也明确拒绝六包的
in-process application adapter。六包是签名 guest。

因此本清单里的 MOVE 不是“把 `src/infrastructure/plugins/v2/*.py` 文件挪进
`plugins/business/*` 后继续在宿主编译进 builtin generation”；那样的搬迁会直接
违反上述边界。MOVE 表示：由包通过签名 guest/worker 或宿主授权端口拥有该能力，
宿主不再在进程内装配它。T1–T8 的验收按 plan 的行为门槛执行，不能只做目录移动。

当前 P0 门槛：PR #51 head `7b041d825`，`rest-d` 检查仍 pending；在 #51 全绿前
不开始实现 PR（见 plan 1.3）。

## 判定规则

- `MOVE`：该 ticket 负责让包拥有此能力，宿主移除对应的进程内业务实现。
- `ADAPT`：宿主 HTTP 路由作为传输层保留，但业务处理改为调用包内命令/worker，不再在宿主进程内实例化业务服务。
- `KEEP-KERNEL`：认证、租户/项目授权、Alembic、vault、沙箱/进程边界、Loader/代际/发布回执。
- `KEEP-HOST`：宿主通用的运行时、DB session/repository、事件持久化、传输、运维面。
- `DONE`：已在 PR #51 上由包 backend 提供。
- `REVIEW`：所有权仍需人或后续 ticket 判定，不直接开工。

## 汇总

| 操作 | Ticket | 归属 | 数量 |
| --- | --- | --- | ---: |
| ADAPT | T1 | Agent | 13 |
| ADAPT | T2 | Models | 1 |
| ADAPT | T3 | Automation | 4 |
| ADAPT | T4 | Channels | 1 |
| ADAPT | T5 | Knowledge | 10 |
| ADAPT | T6 | Workspace | 5 |
| ADAPT | T7 | Ops | 2 |
| ADAPT | T8 | Billing | 1 |
| ADAPT | T8 | Environments | 9 |
| DONE | DONE | Existing package | 10 |
| KEEP-HOST | KEEP-HOST | Host | 96 |
| KEEP-KERNEL | KEEP-KERNEL | Kernel | 19 |
| MOVE | T1 | Agent | 83 |
| MOVE | T3 | Automation | 3 |
| MOVE | T5 | Knowledge | 7 |
| MOVE | T6 | Workspace | 5 |
| MOVE | T7 | Ops | 2 |
| MOVE | T8 | Billing | 1 |
| MOVE | T8 | Environments | 5 |

## 按批次

| Ticket | 范围 | MOVE | ADAPT | 目标包 |
| --- | --- | ---: | ---: | --- |
| T1 | Agent 运行时残留 | 83 | 13 | plugins/business/agent |
| T2 | 模型适配器残留 | 0 | 1 | plugins/adapters/models |
| T3 | Automation 事件与幂等 | 3 | 4 | plugins/business/automation |
| T4 | 渠道（飞书）运行时 | 0 | 1 | plugins/adapters/channels/feishu |
| T5 | Knowledge 图/索引/检索 | 7 | 10 | plugins/business/knowledge |
| T6 | Workspace Core 事务与协作 | 5 | 5 | plugins/business/workspace |
| T7 | 运营统计/系统管理与旧客户端 | 2 | 2 | src/ host operations |
| T8 | Environments / Billing 残留 | 6 | 10 | plugins/business/{environments,billing} |

## T1 切片建议（XL 拆小，按 stack 顺序）

| 切片 | 范围 | 数量 | 首个可 review 的 PR |
| --- | --- | ---: | --- |
| T1a | 内建工具与 Skill 贡献（tool/*、skill/*、tool-set） | 26 | 先搬工具/Skill 契约与授权，保留 host 的 run 权限 |
| T1b | Agent 定义、能力集、路由、SubAgent 注册表 | 10 | 包内定义/路由 + pinned run 选择 |
| T1c | 循环、prompt、生命周期 Hook、编排 | 13 | Hook 分发走 pinned generation，不引入进程级注册表 |
| T1d | Turn / Worker / Pool / Recovery 运行时 | 4 | 跨 worker 续跑、旧 run 固定摘要、撤权停新调用 |
| T1e | Agent 应用服务与 HTTP 路由（ADAPT 为主） | 43 | 宿主路由/服务改为包命令端口，保留授权与持久化 |

## 逐模块清单

| Module ref | 当前源文件 | 操作 | Ticket | 归属 | 契约(p/r/e/h) | 理由 |
| --- | --- | --- | --- | --- | --- | --- |
| `builtin://memstack/agent/capability-set` | `src/infrastructure/plugins/v2/agent_capabilities.py` | MOVE | T1 | Agent | 2p/0r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/command-catalog` | `src/infrastructure/plugins/v2/agent_commands.py` | MOVE | T1 | Agent | 1p/0r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/command-contribution` | `src/infrastructure/plugins/v2/agent_commands.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/conversation-title-lifecycle` | `src/infrastructure/plugins/v2/conversation_title_lifecycle.py` | MOVE | T1 | Agent | 0p/2r/0e/1h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/default-selection` | `src/infrastructure/plugins/v2/agent_default_selection.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/definition` | `src/infrastructure/plugins/v2/agent_definition.py` | MOVE | T1 | Agent | 2p/0r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/definition-contribution` | `src/infrastructure/plugins/v2/agent_definition.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/lifecycle-notifier` | `src/infrastructure/plugins/v2/agent_lifecycle_notifier.py` | MOVE | T1 | Agent | 1p/0r/2e/2h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/loop` | `src/infrastructure/plugins/v2/agent_loop.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/memory-lifecycle` | `src/infrastructure/plugins/v2/agent_lifecycle_runtime.py` | MOVE | T1 | Agent | 0p/0r/0e/3h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/orchestration-runtime` | `src/infrastructure/plugins/v2/agent_orchestration_runtime.py` | MOVE | T1 | Agent | 1p/2r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/persisted-definition-contribution` | `src/infrastructure/plugins/v2/agent_persisted_definition.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/pool-runtime` | `src/infrastructure/plugins/v2/agent_pool_runtime.py` | MOVE | T1 | Agent | 1p/0r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/recovery-stream` | `src/infrastructure/plugins/v2/agent_recovery_stream_services.py` | MOVE | T1 | Agent | 1p/3r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/routing` | `src/infrastructure/plugins/v2/agent_routing.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/sisyphus/after-tool-execute` | `src/infrastructure/plugins/v2/sisyphus_runtime.py` | MOVE | T1 | Agent | 0p/0r/0e/1h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/sisyphus/before-request` | `src/infrastructure/plugins/v2/sisyphus_runtime.py` | MOVE | T1 | Agent | 0p/0r/0e/1h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/sisyphus/session-start` | `src/infrastructure/plugins/v2/sisyphus_runtime.py` | MOVE | T1 | Agent | 0p/0r/0e/1h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/skill-contribution` | `src/infrastructure/plugins/v2/agent_capabilities.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/skill-evolution-lifecycle` | `src/infrastructure/plugins/v2/agent_lifecycle_runtime.py` | MOVE | T1 | Agent | 0p/1r/0e/2h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/skill-mcp-manager` | `src/infrastructure/plugins/v2/agent_skill_mcp_service.py` | MOVE | T1 | Agent | 1p/0r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/skill/darwinian-evolver` | `src/infrastructure/plugins/v2/darwinian_evolver_capability.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/skill/docker-compose` | `src/infrastructure/plugins/v2/docker_compose_capabilities.py` | MOVE | T1 | Agent | 0p/2r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/skill/drone` | `src/infrastructure/plugins/v2/drone_capabilities.py` | MOVE | T1 | Agent | 0p/2r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/skill/github` | `src/infrastructure/plugins/v2/github_capabilities.py` | MOVE | T1 | Agent | 0p/2r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/subagent-contribution` | `src/infrastructure/plugins/v2/agent_capabilities.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/subagent-run-registry` | `src/infrastructure/plugins/v2/subagent_run_registry_service.py` | MOVE | T1 | Agent | 1p/0r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/system-prompt` | `src/infrastructure/plugins/v2/system_prompt.py` | MOVE | T1 | Agent | 2p/0r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool-set` | `src/infrastructure/plugins/v2/tool_set.py` | MOVE | T1 | Agent | 2p/0r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/canvas` | `src/infrastructure/plugins/v2/agent_canvas_tools.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/cron` | `src/infrastructure/plugins/v2/agent_task_session_tools.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/custom` | `src/infrastructure/plugins/v2/agent_custom_tools.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/docker-compose` | `src/infrastructure/plugins/v2/docker_compose_capabilities.py` | MOVE | T1 | Agent | 2p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/drone` | `src/infrastructure/plugins/v2/drone_capabilities.py` | MOVE | T1 | Agent | 4p/3r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/env-var` | `src/infrastructure/plugins/v2/agent_runtime_utility_tools.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/github` | `src/infrastructure/plugins/v2/github_capabilities.py` | MOVE | T1 | Agent | 3p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/hitl` | `src/infrastructure/plugins/v2/agent_hitl_tools.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/mcp-registration` | `src/infrastructure/plugins/v2/agent_runtime_utility_tools.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/memory` | `src/infrastructure/plugins/v2/agent_memory_tools.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/model-awareness` | `src/infrastructure/plugins/v2/agent_model_awareness_tools.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/orchestration` | `src/infrastructure/plugins/v2/agent_orchestration_tools.py` | MOVE | T1 | Agent | 0p/2r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/peer-session` | `src/infrastructure/plugins/v2/agent_task_session_tools.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/sandbox-mcp` | `src/infrastructure/plugins/v2/agent_sandbox_mcp_tools.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/session-status` | `src/infrastructure/plugins/v2/agent_task_session_tools.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/skill-management` | `src/infrastructure/plugins/v2/agent_runtime_utility_tools.py` | MOVE | T1 | Agent | 0p/2r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/system-api` | `src/infrastructure/plugins/v2/agent_system_api_tool.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/todo` | `src/infrastructure/plugins/v2/agent_task_session_tools.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/tool/web` | `src/infrastructure/plugins/v2/agent_runtime_utility_tools.py` | MOVE | T1 | Agent | 0p/1r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/turn-service` | `src/infrastructure/plugins/v2/agent_turn_services.py` | MOVE | T1 | Agent | 1p/3r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/worker-runtime` | `src/infrastructure/plugins/v2/agent_worker_runtime.py` | MOVE | T1 | Agent | 1p/5r/0e/0h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/workspace/after-tool-execute` | `src/infrastructure/plugins/v2/workspace_runtime.py` | MOVE | T1 | Agent | 0p/0r/0e/1h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/workspace/before-request` | `src/infrastructure/plugins/v2/workspace_runtime.py` | MOVE | T1 | Agent | 0p/0r/0e/1h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/agent/workspace/session-start` | `src/infrastructure/plugins/v2/workspace_runtime.py` | MOVE | T1 | Agent | 0p/0r/0e/1h | Agent-owned capability; host keeps run authorization, cancellation, budget, event persistence and version selection |
| `builtin://memstack/application/agent-bindings` | `src/infrastructure/plugins/v2/agent_binding_services.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | Agent binding service |
| `builtin://memstack/application/agent-definition-management` | `src/infrastructure/plugins/v2/agent_definition_management_services.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | Agent definition management |
| `builtin://memstack/application/agent-event-query` | `src/infrastructure/plugins/v2/agent_event_query_services.py` | MOVE | T1 | Agent | 1p/2r/0e/0h | Agent event query service |
| `builtin://memstack/application/agent-execution-query` | `src/infrastructure/plugins/v2/agent_execution_query_services.py` | MOVE | T1 | Agent | 1p/2r/0e/0h | Agent execution query service |
| `builtin://memstack/application/agent-execution-resume` | `src/infrastructure/plugins/v2/agent_execution_resume_services.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | Agent execution resume service |
| `builtin://memstack/application/agent-graph-management` | `src/infrastructure/plugins/v2/agent_graph_management_services.py` | MOVE | T1 | Agent | 1p/2r/0e/0h | Agent graph management |
| `builtin://memstack/application/agent-message-history` | `src/infrastructure/plugins/v2/agent_message_history_services.py` | MOVE | T1 | Agent | 1p/3r/0e/0h | Agent message history |
| `builtin://memstack/application/agent-subagent-control` | `src/infrastructure/plugins/v2/agent_subagent_control_services.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | SubAgent control service |
| `builtin://memstack/application/agent-workflow-status` | `src/infrastructure/plugins/v2/agent_workflow_status_services.py` | MOVE | T1 | Agent | 1p/0r/0e/0h | Agent workflow status |
| `builtin://memstack/application/ai-tool-services` | `src/infrastructure/plugins/v2/ai_tool_services.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | Agent AI tool service |
| `builtin://memstack/application/attachment-services` | `src/infrastructure/plugins/v2/attachment_services.py` | MOVE | T1 | Agent | 1p/2r/0e/0h | Agent attachment service |
| `builtin://memstack/application/background-task-services` | `src/infrastructure/plugins/v2/background_task_services.py` | MOVE | T1 | Agent | 1p/2r/0e/0h | Background task scheduling |
| `builtin://memstack/application/conversation-collection` | `src/infrastructure/plugins/v2/conversation_collection_services.py` | MOVE | T1 | Agent | 1p/3r/1e/0h | Conversation collection service |
| `builtin://memstack/application/conversation-config` | `src/infrastructure/plugins/v2/conversation_config_services.py` | MOVE | T1 | Agent | 1p/2r/0e/0h | Conversation configuration |
| `builtin://memstack/application/conversation-context-status` | `src/infrastructure/plugins/v2/conversation_context_status_services.py` | MOVE | T1 | Agent | 1p/2r/0e/0h | Conversation context status |
| `builtin://memstack/application/conversation-generation` | `src/infrastructure/plugins/v2/conversation_generation_services.py` | MOVE | T1 | Agent | 1p/3r/0e/0h | Conversation generation |
| `builtin://memstack/application/conversation-participants` | `src/infrastructure/plugins/v2/conversation_participant_services.py` | MOVE | T1 | Agent | 1p/3r/0e/0h | Conversation participants |
| `builtin://memstack/application/conversation-revision` | `src/infrastructure/plugins/v2/conversation_revision_services.py` | MOVE | T1 | Agent | 1p/2r/0e/0h | Conversation revision |
| `builtin://memstack/application/event-log-query-services` | `src/infrastructure/plugins/v2/event_log_services.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | Session event log query |
| `builtin://memstack/application/reflection-services` | `src/infrastructure/plugins/v2/reflection_services.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | Agent reflection service |
| `builtin://memstack/application/skill-evolution-repository` | `src/infrastructure/plugins/v2/skill_evolution_repository_services.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | Skill evolution repository service |
| `builtin://memstack/application/skill-repository` | `src/infrastructure/plugins/v2/skill_repository_services.py` | MOVE | T1 | Agent | 1p/2r/0e/0h | Skill repository service |
| `builtin://memstack/application/subagent-management` | `src/infrastructure/plugins/v2/subagent_management_services.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | SubAgent management |
| `builtin://memstack/application/subagent-selection` | `src/infrastructure/plugins/v2/subagent_selection_services.py` | MOVE | T1 | Agent | 1p/2r/0e/0h | SubAgent selection decision |
| `builtin://memstack/application/subagent-template-management` | `src/infrastructure/plugins/v2/subagent_template_management_services.py` | MOVE | T1 | Agent | 1p/2r/0e/0h | SubAgent template management |
| `builtin://memstack/application/task-log-services` | `src/infrastructure/plugins/v2/task_log_services.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | Agent task log service |
| `builtin://memstack/application/tenant-agent-config-services` | `src/infrastructure/plugins/v2/tenant_agent_config_services.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | Tenant Agent configuration |
| `builtin://memstack/application/tenant-skill-config-services` | `src/infrastructure/plugins/v2/tenant_skill_config_services.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | Tenant skill configuration |
| `builtin://memstack/http/acp-routes` | `src/infrastructure/plugins/v2/builtin_acp_http_routes.py` | ADAPT | T1 | Agent | 0p/1r/0e/0h | Agent client protocol endpoint |
| `builtin://memstack/http/agent-pool-routes` | `src/infrastructure/plugins/v2/builtin_agent_pool_http_routes.py` | ADAPT | T1 | Agent | 0p/1r/0e/0h | Agent pool endpoint |
| `builtin://memstack/http/agent-routes` | `src/infrastructure/plugins/v2/builtin_agent_http_routes.py` | ADAPT | T1 | Agent | 0p/2r/0e/0h | Agent chat/turn endpoint |
| `builtin://memstack/http/ai-tools-routes` | `src/infrastructure/plugins/v2/builtin_ai_tools_http_routes.py` | ADAPT | T1 | Agent | 0p/1r/0e/0h | Agent tool catalog endpoint |
| `builtin://memstack/http/attachments-upload-routes` | `src/infrastructure/plugins/v2/builtin_attachments_upload_http_routes.py` | ADAPT | T1 | Agent | 0p/1r/0e/0h | Agent attachment upload surface |
| `builtin://memstack/http/background-tasks-routes` | `src/infrastructure/plugins/v2/builtin_background_tasks_http_routes.py` | ADAPT | T1 | Agent | 0p/1r/0e/0h | Background task scheduling surface |
| `builtin://memstack/http/events-routes` | `src/infrastructure/plugins/v2/builtin_events_http_routes.py` | ADAPT | T1 | Agent | 0p/1r/0e/0h | Agent session event endpoint |
| `builtin://memstack/http/reflection-routes` | `src/infrastructure/plugins/v2/builtin_reflection_http_routes.py` | ADAPT | T1 | Agent | 0p/1r/0e/0h | Agent reflection endpoint |
| `builtin://memstack/http/skills-routes` | `src/infrastructure/plugins/v2/builtin_skills_http_routes.py` | ADAPT | T1 | Agent | 0p/1r/0e/0h | Agent skill endpoint |
| `builtin://memstack/http/subagents-routes` | `src/infrastructure/plugins/v2/builtin_subagents_http_routes.py` | ADAPT | T1 | Agent | 0p/1r/0e/0h | SubAgent endpoint |
| `builtin://memstack/http/task-session-routes` | `src/infrastructure/plugins/v2/builtin_task_session_http_routes.py` | ADAPT | T1 | Agent | 0p/1r/0e/0h | Agent task/session endpoint |
| `builtin://memstack/http/tenant-skill-configs-routes` | `src/infrastructure/plugins/v2/builtin_tenant_skill_configs_http_routes.py` | ADAPT | T1 | Agent | 0p/1r/0e/0h | Tenant skill configuration endpoint |
| `builtin://memstack/http/voice-websocket-routes` | `src/infrastructure/plugins/v2/builtin_voice_websocket_http_routes.py` | ADAPT | T1 | Agent | 0p/1r/0e/0h | Agent voice transport endpoint |
| `builtin://memstack/judgment/conversation-enrichment` | `src/infrastructure/plugins/v2/conversation_enrichment_judge.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | Agent semantic decision |
| `builtin://memstack/judgment/subagent-selection` | `src/infrastructure/plugins/v2/subagent_selection_services.py` | MOVE | T1 | Agent | 1p/1r/0e/0h | Agent semantic decision |
| `builtin://memstack/application/cron-services` | `src/infrastructure/plugins/v2/cron_services.py` | MOVE | T3 | Automation | 1p/3r/0e/0h | Cron service |
| `builtin://memstack/application/engine-catalog` | `src/infrastructure/plugins/v2/engine_services.py` | MOVE | T3 | Automation | 1p/0r/0e/0h | Workflow engine catalog |
| `builtin://memstack/application/tenant-webhook-services` | `src/infrastructure/plugins/v2/tenant_webhook_services.py` | MOVE | T3 | Automation | 1p/1r/0e/0h | Tenant webhook service |
| `builtin://memstack/http/cron-routes` | `src/infrastructure/plugins/v2/builtin_cron_http_routes.py` | ADAPT | T3 | Automation | 0p/1r/0e/0h | Cron automation endpoint |
| `builtin://memstack/http/engines-routes` | `src/infrastructure/plugins/v2/builtin_engines_http_routes.py` | ADAPT | T3 | Automation | 0p/2r/0e/0h | Workflow engine catalog endpoint |
| `builtin://memstack/http/tenant-webhooks-routes` | `src/infrastructure/plugins/v2/builtin_tenant_webhooks_http_routes.py` | ADAPT | T3 | Automation | 0p/1r/0e/0h | Tenant webhook endpoint |
| `builtin://memstack/http/webhooks-routes` | `src/infrastructure/plugins/v2/builtin_webhooks_http_routes.py` | ADAPT | T3 | Automation | 0p/1r/0e/0h | Webhook ingestion endpoint |
| `builtin://memstack/application/billing-services` | `src/infrastructure/plugins/v2/billing_services.py` | MOVE | T8 | Billing | 1p/1r/0e/0h | Billing service |
| `builtin://memstack/http/billing-routes` | `src/infrastructure/plugins/v2/builtin_billing_http_routes.py` | ADAPT | T8 | Billing | 0p/1r/0e/0h | Billing business endpoint |
| `builtin://memstack/http/channels-routes` | `src/infrastructure/plugins/v2/builtin_channels_http_routes.py` | ADAPT | T4 | Channels | 0p/1r/0e/0h | Channel adapter endpoint |
| `builtin://memstack/application/cluster-services` | `src/infrastructure/plugins/v2/cluster_services.py` | MOVE | T8 | Environments | 1p/1r/0e/0h | Cluster service |
| `builtin://memstack/application/instance-channel-services` | `src/infrastructure/plugins/v2/instance_channel_services.py` | MOVE | T8 | Environments | 1p/1r/0e/0h | Instance channel service |
| `builtin://memstack/application/instance-deploy-services` | `src/infrastructure/plugins/v2/instance_deploy_services.py` | MOVE | T8 | Environments | 1p/1r/0e/0h | Instance deployment service |
| `builtin://memstack/application/instance-file-services` | `src/infrastructure/plugins/v2/instance_file_services.py` | MOVE | T8 | Environments | 1p/1r/0e/0h | Instance file service |
| `builtin://memstack/application/instance-template-services` | `src/infrastructure/plugins/v2/instance_template_services.py` | MOVE | T8 | Environments | 1p/1r/0e/0h | Instance template service |
| `builtin://memstack/http/clusters-routes` | `src/infrastructure/plugins/v2/builtin_clusters_http_routes.py` | ADAPT | T8 | Environments | 0p/1r/0e/0h | Cluster endpoint |
| `builtin://memstack/http/deploy-routes` | `src/infrastructure/plugins/v2/builtin_deploy_http_routes.py` | ADAPT | T8 | Environments | 0p/1r/0e/0h | Deployment endpoint |
| `builtin://memstack/http/instance-channels-routes` | `src/infrastructure/plugins/v2/builtin_instance_channels_http_routes.py` | ADAPT | T8 | Environments | 0p/1r/0e/0h | Instance channel endpoint |
| `builtin://memstack/http/instance-files-routes` | `src/infrastructure/plugins/v2/builtin_instance_files_http_routes.py` | ADAPT | T8 | Environments | 0p/1r/0e/0h | Instance file endpoint |
| `builtin://memstack/http/instance-templates-routes` | `src/infrastructure/plugins/v2/builtin_instance_templates_http_routes.py` | ADAPT | T8 | Environments | 0p/1r/0e/0h | Instance template endpoint |
| `builtin://memstack/http/instances-routes` | `src/infrastructure/plugins/v2/builtin_instances_http_routes.py` | ADAPT | T8 | Environments | 0p/1r/0e/0h | Instance endpoint |
| `builtin://memstack/http/project-sandbox-routes` | `src/infrastructure/plugins/v2/builtin_project_sandbox_http_routes.py` | ADAPT | T8 | Environments | 0p/2r/0e/0h | Project sandbox endpoint |
| `builtin://memstack/http/sandbox-routes` | `src/infrastructure/plugins/v2/builtin_sandbox_http_routes.py` | ADAPT | T8 | Environments | 0p/1r/0e/0h | Sandbox endpoint |
| `builtin://memstack/http/terminal-routes` | `src/infrastructure/plugins/v2/builtin_terminal_http_routes.py` | ADAPT | T8 | Environments | 0p/1r/0e/0h | Terminal endpoint |
| `builtin://memstack/application/sandbox-operation-services` | `plugins/business/environments/backend/sandbox/sandbox_operation_services.py` | DONE | DONE | Existing package | 1p/1r/0e/0h | Already package-backed on #51 |
| `builtin://memstack/application/sandbox-services` | `plugins/business/environments/backend/sandbox/sandbox_runtime.py` | DONE | DONE | Existing package | 1p/1r/0e/0h | Already package-backed on #51 |
| `builtin://memstack/application/workflow-pattern-services` | `plugins/business/automation/backend/workflow_pattern_services.py` | DONE | DONE | Existing package | 1p/1r/0e/0h | Already package-backed on #51 |
| `builtin://memstack/application/workflow-services` | `plugins/business/automation/backend/workflow_runtime.py` | DONE | DONE | Existing package | 1p/1r/0e/0h | Already package-backed on #51 |
| `builtin://memstack/channel/feishu-adapter` | `plugins/adapters/channels/feishu/contribution.py` | DONE | DONE | Existing package | 0p/1r/0e/0h | Already package-backed on #51 |
| `builtin://memstack/persistence/workflow-pattern-provider` | `plugins/business/automation/backend/workflow_pattern_services.py` | DONE | DONE | Existing package | 1p/0r/0e/0h | Already package-backed on #51 |
| `builtin://memstack/sandbox/http-service-registry` | `plugins/business/environments/backend/sandbox/sandbox_http_service_registry.py` | DONE | DONE | Existing package | 1p/0r/0e/0h | Already package-backed on #51 |
| `builtin://memstack/sandbox/mcp-docker-runtime` | `plugins/business/environments/backend/sandbox/sandbox_runtime.py` | DONE | DONE | Existing package | 1p/0r/0e/0h | Already package-backed on #51 |
| `builtin://memstack/sandbox/operation-service-provider` | `plugins/business/environments/backend/sandbox/sandbox_operation_services.py` | DONE | DONE | Existing package | 1p/1r/0e/0h | Already package-backed on #51 |
| `builtin://memstack/workflow/asyncio-runtime` | `plugins/business/automation/backend/workflow_runtime.py` | DONE | DONE | Existing package | 1p/1r/0e/0h | Already package-backed on #51 |
| `builtin://memstack/application/artifact-content-services` | `src/infrastructure/plugins/v2/artifact_content_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/2r/0e/0h | Artifact content persistence stays host |
| `builtin://memstack/application/artifact-http-services` | `src/infrastructure/plugins/v2/artifact_http_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/3r/0e/0h | Artifact HTTP service stays host |
| `builtin://memstack/application/artifact-lifecycle-services` | `src/infrastructure/plugins/v2/artifact_lifecycle_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/3r/0e/0h | Artifact lifecycle persistence stays host |
| `builtin://memstack/application/backend-store-services` | `src/infrastructure/plugins/v2/backend_store_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/1r/0e/0h | Backend store transport |
| `builtin://memstack/application/mcp-services` | `src/infrastructure/plugins/v2/mcp_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/1r/0e/0h | MCP host service |
| `builtin://memstack/application/notification-services` | `src/infrastructure/plugins/v2/notification_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/1r/0e/0h | Notification delivery service |
| `builtin://memstack/application/smtp-config-services` | `src/infrastructure/plugins/v2/smtp_config_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/1r/0e/0h | Tenant SMTP configuration |
| `builtin://memstack/application/tunnel-services` | `src/infrastructure/plugins/v2/tunnel_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/1r/0e/0h | Tunnel transport service |
| `builtin://memstack/events/artifact-publisher` | `src/infrastructure/plugins/v2/artifact_events.py` | KEEP-HOST | KEEP-HOST | Host | 1p/1r/4e/4h | Host event bus/publisher stays host-owned |
| `builtin://memstack/events/conversation-created-redis-publisher` | `src/infrastructure/plugins/v2/conversation_collection_services.py` | KEEP-HOST | KEEP-HOST | Host | 0p/1r/0e/1h | Host event bus/publisher stays host-owned |
| `builtin://memstack/graph/runtime` | `src/infrastructure/plugins/v2/graph_runtime.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | Graph runtime lifecycle/collection stays host-owned |
| `builtin://memstack/http/artifacts-routes` | `src/infrastructure/plugins/v2/builtin_artifacts_http_routes.py` | KEEP-HOST | KEEP-HOST | Host | 0p/1r/0e/0h | Artifact lifecycle persistence stays host-owned |
| `builtin://memstack/http/maintenance-routes` | `src/infrastructure/plugins/v2/builtin_maintenance_http_routes.py` | KEEP-HOST | KEEP-HOST | Host | 0p/1r/0e/0h | Host maintenance endpoint |
| `builtin://memstack/http/mcp-routes` | `src/infrastructure/plugins/v2/builtin_mcp_http_routes.py` | KEEP-HOST | KEEP-HOST | Host | 0p/1r/0e/0h | MCP host transport endpoint |
| `builtin://memstack/http/notifications-routes` | `src/infrastructure/plugins/v2/builtin_notifications_http_routes.py` | KEEP-HOST | KEEP-HOST | Host | 0p/1r/0e/0h | Notification delivery endpoint |
| `builtin://memstack/http/observability-routes` | `src/infrastructure/plugins/v2/builtin_observability_http_routes.py` | KEEP-HOST | KEEP-HOST | Host | 0p/1r/0e/0h | Observability endpoint |
| `builtin://memstack/http/smtp-config-routes` | `src/infrastructure/plugins/v2/builtin_smtp_config_http_routes.py` | KEEP-HOST | KEEP-HOST | Host | 0p/1r/0e/0h | Tenant SMTP configuration surface |
| `builtin://memstack/http/system-routes` | `src/infrastructure/plugins/v2/builtin_system_http_routes.py` | KEEP-HOST | KEEP-HOST | Host | 0p/1r/0e/0h | Host system endpoint |
| `builtin://memstack/http/tunnel-routes` | `src/infrastructure/plugins/v2/builtin_tunnel_http_routes.py` | KEEP-HOST | KEEP-HOST | Host | 0p/1r/0e/0h | Tunnel transport endpoint |
| `builtin://memstack/http/websocket-routes` | `src/infrastructure/plugins/v2/builtin_websocket_http_routes.py` | KEEP-HOST | KEEP-HOST | Host | 0p/1r/0e/0h | Generic WebSocket transport endpoint |
| `builtin://memstack/http/workspace-core-provider-routes` | `src/infrastructure/plugins/v2/builtin_workspace_core_provider_http_routes.py` | KEEP-HOST | KEEP-HOST | Host | 0p/1r/0e/0h | Workspace Core provider surface |
| `builtin://memstack/http/workspace-core-routes` | `src/infrastructure/plugins/v2/builtin_workspace_core_http_routes.py` | KEEP-HOST | KEEP-HOST | Host | 0p/1r/0e/0h | Workspace Core host surface |
| `builtin://memstack/http/workspace-core-static-routes` | `src/infrastructure/plugins/v2/builtin_workspace_core_static_http_routes.py` | KEEP-HOST | KEEP-HOST | Host | 0p/1r/0e/0h | Workspace Core static surface |
| `builtin://memstack/llm/tenant-client-factory` | `src/infrastructure/plugins/v2/llm_client_service.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | Model credentials/provider allocation boundary; T2 keeps host authority |
| `builtin://memstack/mcp/operation-service-provider` | `src/infrastructure/plugins/v2/mcp_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/1r/0e/0h | MCP host operation service |
| `builtin://memstack/messaging/admin-dlq-provider` | `src/infrastructure/plugins/v2/admin_dlq_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/1r/0e/0h | DLQ messaging infrastructure |
| `builtin://memstack/persistence/agent-definition-repository-provider` | `src/infrastructure/plugins/v2/agent_definition_management_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/agent-event-query-repository-provider` | `src/infrastructure/plugins/v2/agent_event_query_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/agent-execution-repository-provider` | `src/infrastructure/plugins/v2/agent_execution_query_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/agent-graph-repository-provider` | `src/infrastructure/plugins/v2/agent_graph_management_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/agent-message-history-repository-provider` | `src/infrastructure/plugins/v2/agent_message_history_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/agent-recovery-stream-repository-provider` | `src/infrastructure/plugins/v2/agent_recovery_stream_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/agent-turn-repository-provider` | `src/infrastructure/plugins/v2/agent_turn_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/ai-tool-tenant-provider` | `src/infrastructure/plugins/v2/ai_tool_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/artifact-content-orphan-gc` | `src/infrastructure/plugins/v2/artifact_content_gc_runtime.py` | KEEP-HOST | KEEP-HOST | Host | 1p/2r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/artifact-content-provider` | `src/infrastructure/plugins/v2/artifact_content_persistence.py` | KEEP-HOST | KEEP-HOST | Host | 1p/1r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/artifact-http-provider` | `src/infrastructure/plugins/v2/artifact_http_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/artifact-lifecycle-provider` | `src/infrastructure/plugins/v2/artifact_lifecycle_persistence.py` | KEEP-HOST | KEEP-HOST | Host | 1p/1r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/async-session-factory` | `src/infrastructure/plugins/v2/artifact_content_gc_runtime.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/attachment-provider` | `src/infrastructure/plugins/v2/attachment_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/audit-query-provider` | `src/infrastructure/plugins/v2/audit_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/backend-store-provider` | `src/infrastructure/plugins/v2/backend_store_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/background-task-access-provider` | `src/infrastructure/plugins/v2/background_task_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/billing-provider` | `src/infrastructure/plugins/v2/billing_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/cicd-pipeline-repository-provider` | `src/infrastructure/plugins/v2/cicd_pipeline_repository_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/cloud-knowledge-sync` | `src/infrastructure/plugins/v2/cloud_knowledge_sync_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/cluster-provider` | `src/infrastructure/plugins/v2/cluster_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/context-summary-provider` | `src/infrastructure/plugins/v2/conversation_context_status_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/conversation-collection-repository-provider` | `src/infrastructure/plugins/v2/conversation_collection_repository.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/conversation-crud-repository-provider` | `src/infrastructure/plugins/v2/conversation_access_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/conversation-repository-provider` | `src/infrastructure/plugins/v2/conversation_access_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/conversation-revision-provider` | `src/infrastructure/plugins/v2/conversation_revision_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/cron-provider` | `src/infrastructure/plugins/v2/cron_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/event-log-query-provider` | `src/infrastructure/plugins/v2/event_log_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/gene-provider` | `src/infrastructure/plugins/v2/gene_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/instance-channel-provider` | `src/infrastructure/plugins/v2/instance_channel_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/instance-deploy-provider` | `src/infrastructure/plugins/v2/instance_deploy_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/instance-file-provider` | `src/infrastructure/plugins/v2/instance_file_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/instance-template-provider` | `src/infrastructure/plugins/v2/instance_template_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/invitation-provider` | `src/infrastructure/plugins/v2/invitation_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/memory-repository-provider` | `src/infrastructure/plugins/v2/memory_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/notification-provider` | `src/infrastructure/plugins/v2/notification_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/plugin-config-repository-provider` | `src/infrastructure/plugins/v2/plugin_config_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/project-access-provider` | `src/infrastructure/plugins/v2/project_access_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/project-tenant-provider` | `src/infrastructure/plugins/v2/project_tenant_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/reflection-provider` | `src/infrastructure/plugins/v2/reflection_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/schema-provider` | `src/infrastructure/plugins/v2/schema_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/shares-provider` | `src/infrastructure/plugins/v2/shares_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/skill-evolution-repository-provider` | `src/infrastructure/plugins/v2/skill_evolution_repository_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/skill-repository-provider` | `src/infrastructure/plugins/v2/skill_repository_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/skill-version-repository-provider` | `src/infrastructure/plugins/v2/skill_repository_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/smtp-config-provider` | `src/infrastructure/plugins/v2/smtp_config_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/subagent-repository-provider` | `src/infrastructure/plugins/v2/subagent_management_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/subagent-template-repository-provider` | `src/infrastructure/plugins/v2/subagent_template_management_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/support-ticket-provider` | `src/infrastructure/plugins/v2/support_ticket_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/task-log-repository-provider` | `src/infrastructure/plugins/v2/task_log_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/tenant-agent-config-provider` | `src/infrastructure/plugins/v2/tenant_agent_config_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/1r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/tenant-skill-config-provider` | `src/infrastructure/plugins/v2/tenant_skill_config_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/tenant-webhook-provider` | `src/infrastructure/plugins/v2/tenant_webhook_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/persistence/workspace-context-provider` | `src/infrastructure/plugins/v2/workspace_context_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | DB session, migration authority and repository provider stay host-owned |
| `builtin://memstack/runtime/background-task-manager` | `src/infrastructure/plugins/v2/background_task_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | Runtime infrastructure stays host-owned |
| `builtin://memstack/runtime/channel-manager` | `src/infrastructure/plugins/v2/channel_runtime.py` | KEEP-HOST | KEEP-HOST | Host | 1p/2r/0e/0h | Runtime infrastructure stays host-owned |
| `builtin://memstack/runtime/cron-scheduler-gateway` | `src/infrastructure/plugins/v2/cron_services.py` | KEEP-HOST | KEEP-HOST | Host | 2p/0r/0e/0h | Runtime infrastructure stays host-owned |
| `builtin://memstack/runtime/docker-event-monitor` | `src/infrastructure/plugins/v2/docker_monitor_runtime.py` | KEEP-HOST | KEEP-HOST | Host | 1p/2r/0e/0h | Runtime infrastructure stays host-owned |
| `builtin://memstack/runtime/generation-boundary` | `src/infrastructure/plugins/v2/builtin_modules.py` | KEEP-HOST | KEEP-HOST | Host | 2p/0r/9e/0h | Runtime infrastructure stays host-owned |
| `builtin://memstack/runtime/llm-health-checker` | `src/infrastructure/plugins/v2/llm_health_runtime.py` | KEEP-HOST | KEEP-HOST | Host | 1p/1r/0e/0h | Runtime infrastructure stays host-owned |
| `builtin://memstack/runtime/redis-client` | `src/infrastructure/plugins/v2/redis_runtime.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | Runtime infrastructure stays host-owned |
| `builtin://memstack/runtime/reflection` | `src/infrastructure/plugins/v2/reflection_runtime.py` | KEEP-HOST | KEEP-HOST | Host | 1p/2r/1e/1h | Runtime infrastructure stays host-owned |
| `builtin://memstack/runtime/skill-evolution-scheduler` | `src/infrastructure/plugins/v2/skill_evolution_runtime.py` | KEEP-HOST | KEEP-HOST | Host | 1p/5r/0e/0h | Runtime infrastructure stays host-owned |
| `builtin://memstack/runtime/tunnel-connection-provider` | `src/infrastructure/plugins/v2/tunnel_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | Runtime infrastructure stays host-owned |
| `builtin://memstack/session/event-log` | `src/infrastructure/plugins/v2/session_event_log.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | Session event persistence authority stays host-owned |
| `builtin://memstack/storage/object-storage-provider` | `src/infrastructure/plugins/v2/artifact_content_gc_runtime.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | Object storage transport stays host-owned |
| `builtin://memstack/telemetry/runtime` | `src/infrastructure/plugins/v2/telemetry_runtime.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | Telemetry exporter stays host-owned |
| `builtin://memstack/workspace-core/contract-actor-resolver` | `src/infrastructure/plugins/v2/workspace_contract_actor_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/1r/0e/0h | Workspace Core transactions, membership and event order stay host-owned |
| `builtin://memstack/workspace-core/prompt-context` | `src/infrastructure/plugins/v2/workspace_prompt_context_services.py` | KEEP-HOST | KEEP-HOST | Host | 1p/2r/0e/0h | Workspace Core transactions, membership and event order stay host-owned |
| `builtin://memstack/workspace-core/runtime` | `src/infrastructure/plugins/v2/workspace_core_runtime.py` | KEEP-HOST | KEEP-HOST | Host | 1p/0r/0e/0h | Workspace Core transactions, membership and event order stay host-owned |
| `builtin://memstack/application/audit-query-services` | `src/infrastructure/plugins/v2/audit_services.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 1p/1r/0e/0h | Audit query authority |
| `builtin://memstack/application/conversation-access` | `src/infrastructure/plugins/v2/conversation_access_services.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 1p/2r/0e/0h | Membership-scoped conversation authorization |
| `builtin://memstack/application/invitation-services` | `src/infrastructure/plugins/v2/invitation_services.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 1p/1r/0e/0h | Invitation identity authority |
| `builtin://memstack/application/plugin-config-repository` | `src/infrastructure/plugins/v2/plugin_config_services.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 1p/1r/0e/0h | Plugin configuration control plane |
| `builtin://memstack/application/project-access` | `src/infrastructure/plugins/v2/project_access_services.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 1p/1r/0e/0h | Project authorization |
| `builtin://memstack/application/project-tenant-services` | `src/infrastructure/plugins/v2/project_tenant_services.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 1p/1r/0e/0h | Tenant/project identity authority |
| `builtin://memstack/channel/adapter-catalog` | `src/infrastructure/plugins/v2/channel_adapters.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 2p/0r/1e/0h | Channel adapter registry stays host; Feishu adapter is already package-backed |
| `builtin://memstack/http/audit-routes` | `src/infrastructure/plugins/v2/builtin_audit_http_routes.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 0p/1r/0e/0h | Audit persistence is kernel authority |
| `builtin://memstack/http/auth-routes` | `src/infrastructure/plugins/v2/builtin_auth_http_routes.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 0p/1r/0e/0h | Authentication kernel endpoint |
| `builtin://memstack/http/invitations-public-routes` | `src/infrastructure/plugins/v2/builtin_invitations_public_http_routes.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 0p/1r/0e/0h | Invitation acceptance identity path |
| `builtin://memstack/http/invitations-routes` | `src/infrastructure/plugins/v2/builtin_invitations_http_routes.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 0p/1r/0e/0h | Invitation identity path |
| `builtin://memstack/http/platform-plugins-routes` | `src/infrastructure/plugins/v2/builtin_platform_plugins_http_routes.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 0p/1r/0e/0h | Plugin control plane endpoint |
| `builtin://memstack/http/plugin-marketplace-routes` | `src/infrastructure/plugins/v2/builtin_plugin_marketplace_http_routes.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 0p/1r/0e/0h | Plugin marketplace control plane |
| `builtin://memstack/http/route-table-builder` | `src/infrastructure/plugins/v2/route_effects.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 2p/0r/0e/0h | Generation route table builder |
| `builtin://memstack/http/security-ws-routes` | `src/infrastructure/plugins/v2/builtin_security_ws_http_routes.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 0p/1r/0e/0h | Security WebSocket admission |
| `builtin://memstack/http/tenants-routes` | `src/infrastructure/plugins/v2/builtin_tenants_http_routes.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 0p/1r/0e/0h | Tenant identity/authorization endpoint |
| `builtin://memstack/http/trust-routes` | `src/infrastructure/plugins/v2/builtin_trust_http_routes.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 0p/1r/0e/0h | Trust/signature authority endpoint |
| `builtin://memstack/http/trust-workspace-routes` | `src/infrastructure/plugins/v2/builtin_trust_workspace_http_routes.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 0p/1r/0e/0h | Workspace trust authority endpoint |
| `builtin://memstack/plugins/selection-judge` | `src/infrastructure/plugins/v2/selection_judge.py` | KEEP-KERNEL | KEEP-KERNEL | Kernel | 1p/0r/0e/0h | Plugin control-plane judgment |
| `builtin://memstack/application/cloud-knowledge-sync` | `src/infrastructure/plugins/v2/cloud_knowledge_sync_services.py` | MOVE | T5 | Knowledge | 1p/1r/0e/0h | Knowledge sync service |
| `builtin://memstack/application/gene-services` | `src/infrastructure/plugins/v2/gene_services.py` | MOVE | T5 | Knowledge | 1p/1r/0e/0h | Memory gene service |
| `builtin://memstack/application/graph-services` | `src/infrastructure/plugins/v2/graph_application_services.py` | MOVE | T5 | Knowledge | 1p/1r/0e/0h | Knowledge graph service |
| `builtin://memstack/application/memory-services` | `src/infrastructure/plugins/v2/memory_services.py` | MOVE | T5 | Knowledge | 1p/2r/0e/0h | Memory service |
| `builtin://memstack/application/schema-services` | `src/infrastructure/plugins/v2/schema_services.py` | MOVE | T5 | Knowledge | 1p/1r/0e/0h | Graph schema service |
| `builtin://memstack/application/search-services` | `src/infrastructure/plugins/v2/search_services.py` | MOVE | T5 | Knowledge | 1p/2r/0e/0h | Knowledge search service |
| `builtin://memstack/http/cloud-knowledge-sync-routes` | `src/infrastructure/plugins/v2/builtin_cloud_knowledge_sync_http_routes.py` | ADAPT | T5 | Knowledge | 0p/2r/0e/0h | Knowledge sync endpoint |
| `builtin://memstack/http/enhanced-search-routes` | `src/infrastructure/plugins/v2/builtin_enhanced_search_http_routes.py` | ADAPT | T5 | Knowledge | 0p/1r/0e/0h | Knowledge search endpoint |
| `builtin://memstack/http/episodes-routes` | `src/infrastructure/plugins/v2/builtin_episodes_http_routes.py` | ADAPT | T5 | Knowledge | 0p/1r/0e/0h | Memory episode endpoint |
| `builtin://memstack/http/genes-routes` | `src/infrastructure/plugins/v2/builtin_genes_http_routes.py` | ADAPT | T5 | Knowledge | 0p/1r/0e/0h | Memory gene endpoint |
| `builtin://memstack/http/graph-routes` | `src/infrastructure/plugins/v2/builtin_graph_http_routes.py` | ADAPT | T5 | Knowledge | 0p/1r/0e/0h | Knowledge graph endpoint |
| `builtin://memstack/http/graph-stores-routes` | `src/infrastructure/plugins/v2/builtin_graph_stores_http_routes.py` | ADAPT | T5 | Knowledge | 0p/1r/0e/0h | Graph store endpoint |
| `builtin://memstack/http/memories-routes` | `src/infrastructure/plugins/v2/builtin_memories_http_routes.py` | ADAPT | T5 | Knowledge | 0p/1r/0e/0h | Memory endpoint |
| `builtin://memstack/http/recall-routes` | `src/infrastructure/plugins/v2/builtin_recall_http_routes.py` | ADAPT | T5 | Knowledge | 0p/1r/0e/0h | Knowledge recall endpoint |
| `builtin://memstack/http/retrieval-stores-routes` | `src/infrastructure/plugins/v2/builtin_retrieval_stores_http_routes.py` | ADAPT | T5 | Knowledge | 0p/1r/0e/0h | Retrieval store endpoint |
| `builtin://memstack/http/schema-routes` | `src/infrastructure/plugins/v2/builtin_schema_http_routes.py` | ADAPT | T5 | Knowledge | 0p/1r/0e/0h | Graph schema endpoint |
| `builtin://memstack/retrieval/env-runtime` | `src/infrastructure/plugins/v2/retrieval_runtime.py` | MOVE | T5 | Knowledge | 1p/1r/0e/0h | Knowledge retrieval runtime |
| `builtin://memstack/http/llm-providers-routes` | `src/infrastructure/plugins/v2/builtin_llm_providers_http_routes.py` | ADAPT | T2 | Models | 0p/1r/0e/0h | Model provider configuration endpoint |
| `builtin://memstack/application/admin-dlq-services` | `src/infrastructure/plugins/v2/admin_dlq_services.py` | MOVE | T7 | Ops | 1p/1r/0e/0h | DLQ operations service |
| `builtin://memstack/application/support-ticket-services` | `src/infrastructure/plugins/v2/support_ticket_services.py` | MOVE | T7 | Ops | 1p/1r/0e/0h | Support ticket service |
| `builtin://memstack/http/admin-dlq-routes` | `src/infrastructure/plugins/v2/builtin_admin_dlq_http_routes.py` | ADAPT | T7 | Ops | 0p/1r/0e/0h | DLQ operations endpoint |
| `builtin://memstack/http/support-routes` | `src/infrastructure/plugins/v2/builtin_support_http_routes.py` | ADAPT | T7 | Ops | 0p/1r/0e/0h | Support ticket endpoint |
| `builtin://memstack/application/shares-services` | `src/infrastructure/plugins/v2/shares_services.py` | MOVE | T6 | Workspace | 1p/1r/0e/0h | Membership-scoped sharing surface |
| `builtin://memstack/application/workspace-context-services` | `src/infrastructure/plugins/v2/workspace_context_services.py` | MOVE | T6 | Workspace | 1p/2r/0e/0h | Workspace context selection |
| `builtin://memstack/http/data-export-routes` | `src/infrastructure/plugins/v2/builtin_data_export_http_routes.py` | ADAPT | T6 | Workspace | 0p/1r/0e/0h | Workspace export endpoint |
| `builtin://memstack/http/project-my-work-routes` | `src/infrastructure/plugins/v2/builtin_project_my_work_http_routes.py` | ADAPT | T6 | Workspace | 0p/1r/0e/0h | Workspace my-work endpoint |
| `builtin://memstack/http/projects-routes` | `src/infrastructure/plugins/v2/builtin_projects_http_routes.py` | ADAPT | T6 | Workspace | 0p/1r/0e/0h | Project workspace endpoint |
| `builtin://memstack/http/shares-routes` | `src/infrastructure/plugins/v2/builtin_shares_http_routes.py` | ADAPT | T6 | Workspace | 0p/1r/0e/0h | Share surface; Workspace owns membership-scoped sharing |
| `builtin://memstack/http/tasks-routes` | `src/infrastructure/plugins/v2/builtin_tasks_http_routes.py` | ADAPT | T6 | Workspace | 0p/1r/0e/0h | Workspace task endpoint |
| `builtin://memstack/judgment/workspace-context-selector` | `src/infrastructure/plugins/v2/workspace_context_services.py` | MOVE | T6 | Workspace | 1p/0r/0e/0h | Workspace semantic decision |
| `builtin://memstack/workspace/pipeline-provider/drone` | `src/infrastructure/plugins/v2/workspace_pipeline.py` | MOVE | T6 | Workspace | 1p/0r/0e/0h | Workspace-owned capability |
| `builtin://memstack/workspace/wtp-publisher` | `src/infrastructure/plugins/v2/workspace_wtp_publisher.py` | MOVE | T6 | Workspace | 1p/1r/0e/0h | Workspace-owned capability |
