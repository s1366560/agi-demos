# ADR-0014 · 程序化工具调用 (PTC):JS/TS 异步脚本与 WASM 配额沙箱

- 状态:已接受
- 日期:2026-12
- 关联:[02-extensibility](../architecture/02-extensibility.md)、[ADR-0002](0002-untrusted-plugins-wasm-only.md)、[ADR-0003](0003-plugin-host-as-hexagonal-port.md)

## 背景

在批量文件扫描、多源检索聚合或结构化数据过滤场景下,传统逐轮 ReAct 工具调用需要往返数十次模型推理,带来高昂的首字延迟与重复上下文 Token 消耗。参考 DeepSeek Harness 的 `ptc-runtime` (`run_code`),需要让模型能在单步内编写轻量代码编排多个工具,同时满足 `agi-stack` 的四端可移植与 iOS 无 JIT 安全合规要求。

## 决策

1. **JS/TS 异步函数体契约**:引入 `PtcSeam` (`PtcRuntimePort`) 与 PTC 根注册表模式 (`run_code` 工具)。向模型暴露标准 ES2023 `async` JavaScript 语法 (`await Promise.all(...)`、循环与 JSON 处理),最大化大模型的零样本代码生成准确率。
2. **QuickJS-in-WASM 跨端同构执行**:将无外部系统导入的 QuickJS 引擎编译为确定性 `.wasm` 载荷:
   - 云端与桌面端通过既有的 `agistack-adapters-wasmtime` 执行,强制施加 Fuel 指令上限、Epoch 超时中断与线性内存上限。
   - 移动端 (iOS 无 JIT) 与浏览器端通过 `wasmi` 解释器执行同一份载荷,保持四端语义完全一致。
3. **零环境逃逸与流水线穿透**:PTC 沙箱不挂载任何宿主文件系统、网络或环境变量能力;仅将当步捕获的 `ToolStep` 工具集绑定为异步宿主回调 `tools.<name>(args)`。每次子调用均携带父级不透明令牌 `parent_token` 经过完整的 `ToolExecutionPipeline` (参数校验、权限检查、单调 `ToolGuard` 与 Spill 策略),并记录 `tool/ptc-dispatch` 审计事件。

## 后果

- [收益] 复杂多步检索与批处理任务从十余轮 LLM 往返压缩为单轮 `run_code` 执行,显著降低延迟与上下文膨胀。
- [收益] 完全复用 [ADR-0002](0002-untrusted-plugins-wasm-only.md) 建立的 WASM 信任边界,无新增原生进程逃逸面,且天然兼容移动端。
- [约束] 每次子调用跨越宿主异步边界存在微秒至毫秒级序列化开销,仅面向 I/O 型工具编排而非重型数值计算。
- [实现状态] 已落地基于上游 `quickjs-ng v0.18.0` 编译的零环境权限 WASI Reactor 镜像 `agi-stack/crates/adapters-wasmtime/assets/quickjs-ng-ptc.wasm`（构建脚本见 `ptc-guest/build-quickjs-ng-wasm.sh`），由 `WasmtimePtcRuntime` 托管执行完整 ES2023 异步语法、并发 `Promise.all` 工具调度（`env.host_start_tool` + `env.host_poll_tools`）、Fuel/Epoch/Memory 三重硬限与 fail-closed 允许列表；早期的手写解释器 `PortableJsPtcRuntime` 已彻底移除。
