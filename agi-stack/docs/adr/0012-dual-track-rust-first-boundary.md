# ADR-0012 · 双轨演进边界:Rust 核心优先与 Python V2 契约层对齐

- 状态:已接受
- 日期:2026-12
- 关联:[01-portable-core](../architecture/01-portable-core.md)、[10-production-migration](../architecture/10-production-migration.md)、仓库根 `AGENTS.md`

## 背景

当前仓库处于双轨并行阶段:Python/FastAPI 仍是现网完整 Agent 运行时记录系统,而 `agi-stack` 以运行时无关的 `agistack-core` 承载桌面端 Sidecar、云端 Strangler 绞杀服务、移动端 UniFFI 与浏览器 WASM。在对标 DeepSeek Harness (`dsh`) 引入事件溯源 `SessionSurface`、`SpillStore`、双轨 `Inbox`、程序化工具调用 (`PTC`) 及统一子代理树时,若在 Python 与 Rust 双栈同步做全量重构,不仅工作量翻倍,还会加剧 Python 侧 `processor.py` (5,806 行) 的耦合风险。

## 决策

1. **Rust 核心一等公民落地**:新一代智能体 Harness 原语 (`SessionSurface`、`SpillStorePort`、`AgentInbox`、`PtcSeam`、`SubagentSeam`、CAS `TeamTaskSnapshot`) 统一在 `agistack-core` 与 `agistack-plugin-host` 原生实现,严格维持零 `tokio`、零 `std::time` 及 `wasm32-unknown-unknown` 编译通过不变量。
2. **Python 侧功能扩张冻结**:冻结 `plugins/business/agent/engine/processor/processor.py` 与 `react_agent.py` 的新业务特性堆叠,仅执行 Agent First 合规清理、工具描述自治归位与生产缺陷修复。
3. **跨语言持久层契约对齐**:Python 侧仅在 `src/infrastructure/plugins/v2/session_event_log.py` 与共享 Postgres 事件表结构上对齐 `SurfaceOp` 及 `ignorable` 事件信封语义,确保绞杀迁移期跨运行时会话可无损互读。

## 后果

- [收益] 架构演进算力聚焦于四端共享的 `agistack-core`,避免在待替换的 Python 循环上产生沉没成本。
- [收益] 共享 Postgres 事件契约对齐保障了网关逐路由灰度翻转与随时回滚的安全性。
- [约束] 在 P3 云端 Agent 运行时完成网关翻转前,云端存量流量仍受限于 Python 既有能力集;新增高阶能力优先通过桌面端与已翻转的 Rust 切片交付。
