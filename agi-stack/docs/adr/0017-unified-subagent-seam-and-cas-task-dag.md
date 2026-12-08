# ADR-0017 · 多智能体统一收敛:SubagentSeam 零拷贝前缀 Fork 与 CAS 任务图

- 状态:已接受
- 日期:2026-12
- 关联:[ADR-0004](0004-plan-as-append-only-dag.md)、[ADR-0008](0008-agent-runtime-as-pluggable-harness.md)、[ADR-0011](0011-agent-supervised-verdict.md)、[ADR-0013](0013-event-sourced-session-surface.md)

## 背景

此前系统中存在多套职责交叠的子代理与工作区编排实现,且父子会话传递依赖截断至 4,000 字符的摘要桥接 (`ContextBridge`),在复杂工程委派中极易丢失关键上下文。同时 `agistack-core` 仅有面向单会话顺序推进的 `Plan` 与 `MiniOrchestrator`,尚未提供统一的子代理激活树与并发安全的团队任务板。

## 决策

1. **`SubagentSeam` 统一本地与外部子代理激活**:
   - 在 `agistack-core` 定义 `SubagentRuntime` 与 `SubagentProvider` 契约,统一管理三类委派模式:
     - `spawn`:使用独立 Preset 启动空白上下文子会话。
     - `fork`:基于 [ADR-0013](0013-event-sourced-session-surface.md) 在父会话已完成轮次边界通过 `inherited_event_count` 零拷贝继承精确事件前缀,替代有损截断桥接。
     - `external`:桥接 `CliBackendHarness` 或 `ACP` 外部单次执行句柄。
   - 建立以 `lead` 为根的斜杠分隔层级路径寻址 (如 `lead`、`planner/coder-1`)、父会话日志内的 `subagent_catalog` 持久发现投影、离线子会话收到 `send_message` 时的按需冷恢复,以及严格区分模型消息 (`AgentMessageSource`) 与运行时完成通知 (`SubagentSettledMessageSource`)。
2. **单会话 Plan 与多智能体团队共用 CAS `TeamTaskSnapshot` DAG**:
   - 将 `agistack-core` 的 `Plan` 升级为携带 `revision: u64` 乐观锁 (Compare-And-Set) 的无环任务图,包含 `blocked_by` 依赖边、`owner_id` 归属以及规范化写入范围提示 `write_scopes` (自动计算并行任务间的路径重叠告警 `write_scope_warnings`)。
   - 保持拓扑就绪计算、CAS 冲突拒绝与路径重叠检测 100% 确定性;将任务拆解、验收评审与异常重规划等主观判断严格委托给 [ADR-0011](0011-agent-supervised-verdict.md) 定义的 `SupervisorPort` 结构化 Agent 工具调用。

## 后果

- [收益] 消除多套子代理机制的概念分裂,零拷贝前缀 `fork` 让子代理在零额外摘要开销下获得完整且可缓存命中的父级上下文前缀。
- [收益] 单智能体规划与 P6 多智能体协作复用同一套轻量、可回放且符合 Agent First 铁律的 CAS 任务图核心。
- [约束] 跨分支消息投递与冷恢复需受子代理树共享并发容量 (`SubagentCapacity`) 与祖先权限校验约束。
