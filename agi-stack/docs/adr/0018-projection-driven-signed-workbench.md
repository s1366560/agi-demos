# ADR-0018 · 客户端与流式协议收敛:共享签名工作台、SessionProjection 与声明式工具卡片

- 状态:已接受
- 日期:2026-12
- 关联:[ADR-0013](0013-event-sourced-session-surface.md)、[10-production-migration](../architecture/10-production-migration.md)

## 背景

旧版前端流式路由 (`web/src/services/agent/messageRouter.ts` 与桌面端 3,342 行的 `ChatPanel.tsx`) 通过硬编码分发百余种细分事件类型维护界面状态,每新增一个工具或侧边事件需横跨前后端修改 6 处代码。与此同时,仓库已建成 Web (`projectPackages`) 与 Desktop (`packageHost`) 共用的签名对话工作台 (`plugins/business/agent/ui/signed/WebChatPage.tsx`)。参考 DeepSeek Harness 的投影与纯展示卡片设计,需收敛前后端协议复杂度。

## 决策

1. **单一前端演进主干**:以 Web 与 Desktop 共享的签名工作台 (`WebChatPage.tsx`) 为唯一演进目标;冻结旧版 `ChatPanel.tsx` 与 `messageRouter.ts` 的新特性开发。
2. **`SessionProjection` 快照 + 单一瞬态增量流**:
   - 在服务端/Sidecar 引入 `SessionProjectionRegistry`,从持久 `SessionEvent` 日志增量折叠客户端状态视图 (任务图、模型选择、Token/成本统计、子代理目录、HITL 待处理项)。
   - 实时流通道收敛为持久 `SessionEvent` 追加通知与单一瞬态模型输出流 `AssistantStreamFrame` (`start | chunk | end`)。
3. **工具自声明无副作用展示卡片**:
   - 工具契约可选提供纯函数展示映射 (`present_call` / `present_result`),产出平台无关的卡片渲染意图 (`generic | diff | terminal | search | mcp_app`),并随 `tool/result.meta` 持久化。
   - 客户端基于该标准卡片联合类型直接渲染,使实时流式展示与冷会话回放完全一致,新增工具无需改动客户端分发路由。
4. **绞杀期 WS 线协议兼容桥与无 Key 快照门禁**:
   - 在 `/api/v1/agent/ws` 边界保留单向兼容投影器,将 `SessionEvent` 与 `AssistantStreamFrame` 映射为存量 `AgentEventType` 字典,确保迁移期存量消费者零破坏。
   - 建立录制会话无 Key 回放测试门禁 (`test:snapshot`),固化标准多轮会话事件包并在 CI 中验证核心折叠与卡片投影的一致性。

## 后果

- [收益] 大幅压缩新增工具与特性的跨端改动面,彻底消除实时流式状态与刷新页面后历史回放不一致的缺陷。
- [收益] 兼容桥保障了渐进式切换安全,无 Key 回放门禁使会话与 UI 投影回归测试完全摆脱外部模型 API 波动。
- [约束] 工具写入 `tool/result.meta` 的展示元数据必须通过无损 JSON 序列化校验,严禁混入不可序列化的运行期句柄。
