# ADR-0013 · 会话事件溯源:SessionSurface 双视图投影与双端 SQL 持久化

- 状态:已接受
- 日期:2026-12
- 关联:[06-agent-core-design](../architecture/06-agent-core-design.md)、[ADR-0005](0005-round-boundary-checkpoint.md)、[ADR-0012](0012-dual-track-rust-first-boundary.md)

## 背景

此前系统中的会话状态分散在运行期可变 `messages` 数组、内存压缩裁剪器、`CheckpointStore` 全量快照及局部事件日志中。原地修改消息数组不仅导致模型实际输入难以事后精确复现,还在上下文裁剪时易产生孤儿 `tool` 消息。参考 DeepSeek Harness 的会话设计,需要确立单一、可审计、可无损回放的会话真源。

## 决策

1. **模型可见即已记录 (Model-Visible Iff Logged)**:`Session` 是一份具有连续单调序号 (`seq: u64`) 的仅追加 `SessionEvent` 日志。任何影响模型请求的输入 (系统提示词段增量、用户消息、注入上下文、助手响应、工具调用与结果、压缩替换) 必须先记入日志。
2. **`SessionSurface` 纯函数派生**:
   - 产生模型消息的事件必须携带 `SurfaceOp::Append` 或 `SurfaceOp::Replace { start_seq, end_seq, shadowed_seqs }`。
   - `derive_messages()` 沿当前活跃 Surface 节点纯函数派生只读消息列表 (尾部追加为 `O(new)` 增量缓存);面向人类的聊天记录视图 (Transcript) 则读取追加源事件,无损保留被压缩前的原始推理与工具输出。
   - 路由、采样配置或工具 Schema 集变更时写入 `request/header` 快照;模型流式输出紧凑帧与 `TokenUsage` 内嵌于 `assistant/message`,未产生表面消息的失败或取消尝试记为 `assistant/attempt`。
   - 事件信封默认 `ignorable: false`:读取器遇到未知且未显式标记 `ignorable: true` 的事件类型时必须拒绝恢复 (Fail Closed),严禁静默跳过。
3. **双端 SQL 持久化适配**:
   - 云端复用并兼容 `ordered-sql-event-log` Postgres 表结构,不破坏性修改 Python 拥有的表;纯 Rust 附加投影缓存使用 `agistack_` 前缀表。
   - 桌面端与移动端基于 SQLite 单调递增 `SCHEMA_VERSION` 维护有序事件表及相邻版本前向迁移函数,已提交事件永不覆写。

## 后果

- [收益] 任意历史步骤的模型输入均可从事件日志 100% 确定性重建,直接支撑无 API Key 的录制会话快照回放门禁与零拷贝会话 `fork`。
- [收益] 彻底消除运行期原地切片修改消息列表引发的并发与状态漂移缺陷。
- [约束] 新增任何模型可见上下文注入点都必须同步定义对应的 `SessionEvent` 变体与投影规则。
