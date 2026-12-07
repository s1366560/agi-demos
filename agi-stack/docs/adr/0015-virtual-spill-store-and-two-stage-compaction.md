# ADR-0015 · 大输出治理与上下文压缩:虚拟 SpillStorePort 与两阶段平衡压缩

- 状态:已接受
- 日期:2026-12
- 关联:[ADR-0013](0013-event-sourced-session-surface.md)、[03-platform-adapters](../architecture/03-platform-adapters.md)

## 背景

现有工具管线对超长输出采用 50KB/64KB 仅保留头部的硬截断策略,导致编译与测试日志末尾的关键异常调用栈 (Traceback) 被直接丢弃;同时桌面端本地文件工具受 `cap-std` 工作区目录强隔离保护,而浏览器 WASM 与移动端不存在本地 POSIX `/tmp` 文件系统。此外,既有上下文压缩直接裁剪消息文本,存在破坏 `assistant(tool_calls)` 与 `tool(result)` 配对完整性的隐患。

## 决策

1. **虚拟 `SpillStorePort` 与跨四端私有存储**:
   - 当工具纯文本输出超出配置的内联预算时,完整无损内容按 `(session_id, spill_id)` 写入 `SpillStorePort` (云端 S3/Postgres、桌面端应用私有 SQLite、移动端 SQLite、浏览器 IndexedDB)。
   - 绝不向用户 Git 工作区写入临时文件,亦不绕过 `cap-std` 工作区隔离边界。
2. **Head + Tail 保真预览与内置检索工具**:
   - 被 Spill 接管的工具结果向模型返回**首部预览 (默认前 80 行) + 尾部预览 (默认后 40 行,完整保留尾部报错栈)** 及总行数/字节数与 `spill_id`。
   - 核心内置注册只读并发安全的 `spill_read(spill_id, offset_line, limit_lines)` 与 `spill_grep(spill_id, pattern, context_lines)` 工具,在普通工具模式与 PTC `run_code` 中均一致可用。
3. **两阶段非破坏性 `CompactionSeam`**:
   - 第一阶段 (无模型剪枝):优先执行确定性的 `ToolResultPruner` 与 `ImageOffload` 纯消息投影,折叠早期大体积工具输出与历史图片后重新计量 Token。
   - 第二阶段 (平衡边界摘要):若仍超水位,通过 `tool_pairing_balanced_before/after(seq)` 强制验证压缩区间首尾均不拆散任何工具调用与结果配对;以 `compaction/start` -> `compaction/summary` -> `user/message(SurfaceOp::Replace)` -> `compaction/end` 事件锁提交摘要,消除事后孤儿消息清洗补丁。

## 后果

- [收益] 既控制单次模型请求的上下文体积,又保留完整的尾部报错证据与按需精确回查能力,且四端行为完全一致。
- [收益] 配对平衡校验与闭合事件锁保证了压缩过程在任意时刻崩溃或中断都不会产生损坏的模型历史。
- [约束] 需配合会话生命周期清理策略回收已归档或删除会话对应的 Spill 数据块。
