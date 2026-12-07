# ADR-0016 · 全插件主干收敛:统一至 protocol_v2 Seam、双轨 Inbox 与巨石模块拆解

- 状态:已接受
- 日期:2026-12
- 关联:[07-plugin-runtime-architecture](../architecture/07-plugin-runtime-architecture.md)、[ADR-0006](0006-hot-plug-via-arcswap-and-proxy-wasm-abi.md)、[ADR-0007](0007-capability-registration-plugin-model.md)

## 背景

`agistack-plugin-host` 目前同时存在早期 Spike 的 `HotPlugRegistry` 与跨语言严格契约的 `protocol_v2` (`ContextV2` / `FiberV2` / `RuntimeGenerationV2`);同时桌面端 `sidecar/src/local_runtime/mod.rs` 已膨胀至 22,546 行,前端 `desktop/src/i18n.tsx` 达 8,898 行。参考 DeepSeek Harness 的 Cordis 全插件范式与 Capability Seam 三角色原则,需将第一方核心与业务宿主统一收敛到单一可逆插件主干,并用自动化门禁遏制巨石模块再生。

## 决策

1. **统一收敛至 `protocol_v2` (`ContextV2` / `RuntimeGenerationV2`)**:
   - 合并退役 `HotPlugRegistry`,在 `ContextV2` 上完备支持作用域感知的 `Emit`、`Waterfall` 与 `Serial` 事件分发及可逆 `_EffectStack` Disposer。
   - 所有能力均按 `Service Definition` / `Service Provider` / `Consumer` 三角色建模为标准 Seam (`SessionSeam`、`SystemPromptSeam`、`ToolsSeam`、`InboxSeam`、`AgentLoopSeam`、`SpillSeam`、`CompactionSeam`、`PtcSeam`、`SubagentSeam`、`TeamTaskSeam`)。
2. **持久双轨 `AgentInbox` 与工具管线不变量**:
   - 以会话事件折叠的 `next_turn` 与 `next_step` 双队列收敛全部输入路由,暴露 `followup` (下一轮唤醒)、`steer` (最近步骤边界插队唤醒) 与 `inject` (静默上下文注入) 三原语,替代分散的控制通道轮询。
   - `ToolExecutionPipeline` 在进入 `pre-execute` 前深冻结参数 (禁止钩子改写已记录参数),分离 `PreToolDecision` (`Allow | Deny | Ask | Cancel`) 与单调收窄的 `ToolGuard` (仅能拒绝,不可将拒绝翻转为放行),并基于工具纯函数 `is_concurrency_safe(args)` 执行并发批次与独占屏障调度。
   - 工具描述严格由工具自身 Schema 持有 (对齐 `dsh` Guideline P.1),禁止维护跨模块中心化描述覆写字典;工具分类使用静态元数据声明,严禁用关键词匹配自然语言描述 (遵守 Agent First 铁律)。
3. **巨石拆解与全仓文件行数棘轮门禁**:
   - 将 `local_runtime/mod.rs` 按职责拆解为通过 `ContextV2` 挂载的 `<400` 行独立能力模块,入口组装文件收敛至 `<= 300` 行;`desktop/src/i18n.tsx` 按语言与命名空间分片并校验键值对称。
   - 在 CI 门禁建立全仓文件行数棘轮基线:新建源码文件强制 `<= 800` 行,存量超标文件设定只降不升的水位上限。

## 后果

- [收益] 核心 `AgentLoopDriver` 保持在 `<400` 行纯调度骨架,业务规则通过事件扩展点正交挂载与卸载。
- [收益] 文件行数棘轮门禁在编译/提交前机械阻断巨石文件继续膨胀。
- [约束] 拆解存量万行模块需按子域分步迁移,每次迁移仅移动代码与注册边界,保持行为与契约测试恒绿。
