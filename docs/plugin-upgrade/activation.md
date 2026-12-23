# 独立插件进程与按请求激活（Schema 2.2）

[双版本升级计划](migration.md) · [交付边界](phase-5.md) · [Release 测量记录](activation-release-results.txt)

## 架构目标与隔离不变量

本阶段落地独立插件宿主 `agistack-plugin-host`、私有版本化 stdio 协议（`crates/plugin-host-protocol` v1）、Schema 2.2 `execution = "process"` / `activation = "on_request"` 校验，以及 `agistack.observability` 与 `agistack.rightbar` 两个试点包的按请求进程化执行。

- **最小权限与零隐式降级**：进程模式仅允许经过鉴权的非流式 GET 路由、精确 `route:register:<path>` / `event:request:<topic>` 权限、声明式视图/插槽与可选宿主通知（`optional = ["ui:notify"]` 搭配 `ui.isolation = "sandbox"` 与 `[ui.notifications]`）。通配权限、宿主服务、存储、密钥与后台事件处理一律 fail-closed 拒绝，且 `execution = "process"` 禁止回退到宿主进程内执行。
- **进程与凭据边界**：父进程仅从 `current_exe()` 同级目录解析 `agistack-plugin-host`，以 `.env_clear()`（Windows 仅透传 `SystemRoot`）、关闭 `stderr` 与 `kill_on_drop(true)` 拉起子进程。所有调用方身份、租户与权限复核留在父进程 `ScopedHostApi` 侧；子进程仅持有单份经单快照复验签名与 SHA-256 的不可变模块，且单租户单进程隔离（每进程上限 `MAX_IN_FLIGHT = 16`、单调用回调上限 `MAX_HOST_CALLS = 128`、租户槽位上限 `64`、滑动窗口 5 分钟内最多重启 3 次）。
- **代码缓存安全**：Unix 仅接受私有账号目录 `$HOME/.agistack-plugin-code-v1` 或经完整祖先与 root sticky 校验的 `0o700` 临时目录；子进程侧独立复核绝对路径、拒绝 `..`、校验全部祖先目录、禁用符号链接与硬链接；非 Unix 平台在具备 ACL / reparse point 校验前 fail-closed 禁用磁盘代码缓存（仅内存编译）。
- **双引擎按需启动与后台晋升**：空缓存首调在受限字节码解释器（Wasmi，`EnforcedLimits::strict()`、`QUANTUM = 1_000_000`）上立刻服务，首次调用结束后在独立低优先级线程（Linux `nice +10`）编译原生 Wasmtime 机器码；完成后原子替换新请求使用的 `ProcessModule`、显式释放旧便携实例并向父进程发送一次 `WorkerFrame::Promoted`，绝不重放在途业务请求。

## 验证入口

- `make wasm`：构建真实 Release/Debug `wasm32` Guest（含 `agistack.observability` 与 `agistack.rightbar`）与 `agistack-plugin-host`，运行签名包生命周期快照、多租户隔离、实时撤权、`SIGKILL` 崩溃恢复、3/5m 重启限流与双版本租约排空测试（[Observability 进程测试](../../crates/plugins/tests/wasm_module_guest/process.rs)、[Rightbar 进程测试](../../crates/plugins/tests/wasm_module_guest/rightbar.rs)）。
- `cargo test --locked -p agistack-ptc-wasm -p agistack-plugins -p agistack-runtime -p agistack-plugin-abi -p agistack-plugin-host-protocol`：验证协议帧限长、取消与 `WorkerFrame::Promoted`、代码缓存祖先/符号链接防护、能力绑定请求与 Schema 2.2 权限校验。
- `make test-desktop`：验证 6 平台桌面端打包配置、Linux GLIBC `<= 2.35` 门禁以及 macOS / Windows / Linux 嵌入式 `agistack-host` 与 `agistack-plugin-host` 校验。
- `make bench`：运行 [plugin_process.rs](../../tests/bench/tests/plugin_process.rs) 编译基准。

## 独立进程 4 场景 Release 基准

在 Linux x86_64 虚机（`rustc 1.100.1`，同一 Release `agistack_observability.wasm`）上按 4 种缓存/引擎场景完整测量（每场景 0 失败；原始输出见 [Release 测量记录](activation-release-results.txt)）：

- 场景 1–3 为 `n=20` 次恢复重启、`n=1,000` 次热请求（每次重启后连续 50 次）。
- 场景 4 在安装并销毁首内核后**清空** `$HOME/.agistack-plugin-code-v1`，以 `restoring = true` 冷启动，确认首次请求前和结束后 `process_native_promotions == 0`（实证走 Wasmi 字节码），显式等待子进程发出 `WorkerFrame::Promoted`（`promotions == 1` 且 `start_count == 1`）确认真实完成 `portable -> native` 切换，再预热 20 次并采样 `n=1,000` 次稳态请求。

| 场景 | 安装含预检 (ms) | 首请求 P50 / P95 / P99 (ms) | 热请求 / 稳态 P50 / P95 / P99 (ms) | 晋升耗时 (ms) | 峰值 Host + Worker RSS (KiB) |
| --- | ---: | --- | --- | ---: | ---: |
| 1. 空缓存（`env -u HOME`，`n=20` / `n=1000`） | 975.27 | 34.92 / 46.49 / 47.52 | 1.50 / 2.36 / 3.24 | - | 24,956 |
| 2. 非空目录未命中（`modules/`，`n=20` / `n=1000`） | - | 87.68 / 92.56 / 94.11 | 1.51 / 2.22 / 9.72 | - | 32,012 |
| 3. 预检缓存命中（新 `HOME`，`n=20` / `n=1000`） | 964.40 | 26.52 / 29.55 / 34.23 | 0.67 / 0.87 / 1.14 | - | 23,132 |
| 4. 实证 `portable -> native` 晋升后稳态（`n=1000`） | - | 35.48（单次 Wasmi 首调） | 0.71 / 1.05 / 1.68 | 1,383.82 | 44,396 |

注：场景 4 的 `44,396 KiB` 真实反映了单工作进程在进程内完成 Cranelift 编译并切换至原生池后的常驻内存（相较预检缓存直接命中的 `23,132 KiB`，无需重新编译时内存更低）。

## 单独复测命令

```bash
set -euo pipefail
cargo build --locked --release -p agistack-observability --no-default-features --target wasm32-unknown-unknown
cargo build --locked --release -p agistack-plugin-host -p agistack-bench \
  --bin agistack-plugin-host --test plugin_process --message-format=json > "${CARGO_TARGET_DIR:-target}/plugin-process-build.jsonl"
output="$(cd "${CARGO_TARGET_DIR:-target}" && pwd)"
bench="$(python3 -c 'import json,sys
print(next(m["executable"] for m in map(json.loads,sys.stdin) if m.get("executable") and m["target"]["name"]=="plugin_process"))' < "$output/plugin-process-build.jsonl")"
export AGISTACK_TEST_GUEST="$output/wasm32-unknown-unknown/release/agistack_observability.wasm"
env -u HOME AGISTACK_BENCH_OBSERVABILITY_MODE=process "$bench" --include-ignored --exact compare_observability_workers --nocapture --test-threads=1
HOME="$(mktemp -d "$output/bench-home-miss-XXXXXX")" AGISTACK_BENCH_OBSERVABILITY_MODE=nonempty_miss "$bench" --include-ignored --exact compare_observability_workers --nocapture --test-threads=1
HOME="$(mktemp -d "$output/bench-home-hit-XXXXXX")" AGISTACK_BENCH_OBSERVABILITY_MODE=process "$bench" --include-ignored --exact compare_observability_workers --nocapture --test-threads=1
HOME="$(mktemp -d "$output/bench-home-steady-XXXXXX")" AGISTACK_BENCH_OBSERVABILITY_MODE=steady "$bench" --include-ignored --exact compare_observability_workers --nocapture --test-threads=1
```
