# GitHub Actions 维护指南

修改[工作流](../.github/workflows/ci.yml)、[Make 目标](../Makefile)或端到端测试时，先保证覆盖与失败条件不变，再缩短 PR 等待时间，同时对比 Runner 总分钟数。新增用例优先选用已具备所需依赖的作业。决定拆分前，检查同类 PR 最晚结束的作业、排队时间和重复构建成本。

## 新检查放在哪里

| 变更 | 入口和约束 |
| --- | --- |
| Rust、Wasm 和生成类型 | `rust`（展示名 `Rust Workspace & Wasm32`）运行插件工作区校验、Cargo 脚本单测、批处理 `export-ts --check`、`cargo-nextest` 与 `cargo test --doc` 和生成文件检查；并行的 `rust-lint-wasm` 运行格式、严格 Clippy、`make wasm`、`make test-k8s` 与 QuickJS；发布模式的 `make bench` 在 `bench` 独立运行。 |
| 需要单独编译离线 Guest 的原生测试 | 放进 `make test-plugin-tools-rust`。先按锁文件预取 wasm32 依赖，显式运行被默认忽略的用例。不要让它依赖签名 Host、pnpm 或 clangd。 |
| 签名包 E2E | 把测试加入对应的 `test-plugin-*` 目标。Catalog 覆盖目录、首装和 Profile，Sessions 覆盖会话和数据，Automation 覆盖 Bot 和调度，Tools E2E 覆盖工作区、进程和 MCP。仅 Tools E2E 安装 clangd。按实测耗时平衡分组，迁移后检查用例没有丢失或重复。 |
| Web 与 Electron | 先运行架构检查。安装依赖时跳过不需要的 Electron 二进制下载。工作区类型检查只跑一次，随后执行 `make test-web`、`make test-desktop` 和 `make ci-web-bundle`，保留 JS gzip 总量小于 512000 字节的限制。纯 Desktop 改动（`frontend_scope=desktop_only`）仅运行 `@agistack/desktop` 类型检查与 `make test-desktop`。独立 Web 构建仍需类型检查。 |

保留原有检查名称。`rust-check` 汇总 `rust`、`rust-lint-wasm` 和 `bench`，`tools-check` 汇总 `tools-rust` 和 `tools-e2e`。两个汇总作业都要在上游失败时运行，并依据 `plan` 的输出逐项要求执行作业为 `success`、未触发作业为 `skipped`，避免规划失败、取消或非授权跳过被当作通过。`signed-catalog`、`signed-sessions`、`signed-automation` 共享 `&signed-steps` 锚点并保留各自原检查名称。

## PR 增量规划与全量兜底

- [ci-impact.mjs](../scripts/ci-impact.mjs) 与 [ci-graph.mjs](../scripts/lib/ci-graph.mjs) 在 `plan` 作业中用纯 Node.js 解析 Cargo 依赖图（正向与反向闭包）及签名 E2E 映射，无需下载 Rust 工具链即可计算本次 PR 需要执行的作业（含独立的 `run_rust`、`run_rust_lint_wasm` 与 `frontend_scope`）、受影响的 crate 子集、受影响的 wasm32 目标（由 [ci-run-wasm.mjs](../scripts/ci-run-wasm.mjs) 执行）以及受影响的 `ts-rs` 输出目录（由批处理编译的 [export-ts.mjs](../scripts/export-ts.mjs) 执行）。
- **Fail-Closed 与全量兜底**：`push` 到 `main`、`workflow_dispatch`、带 `ci:full` PR 标签、提交信息含 `[ci full]`、改动全局构建或工作流文件（`Cargo.toml`、`Cargo.lock`、`Makefile`、`rust-toolchain.toml`、`.node-version`、`.github/workflows/ci.yml` 及 `scripts/ci-impact.mjs` / `scripts/lib/ci-graph.mjs` / `scripts/plugin-governance/toml.mjs` / `scripts/ci-run-wasm.mjs` / `scripts/export-ts.mjs`）、增删未注册成员 `Cargo.toml`、`git diff` 失败或为空，或出现未归类路径 / 未映射新插件时，自动回退全量 CI；反向受影响 crate 达到 60 个以上时，自动将 `rust_scope` 与 `wasm_plan` 升级为全工作区执行。
- **零测试丢失**：`plan` 作业在每次运行必跑 `scripts/check-arch-constraints.mjs`、`scripts/check-toolchains.mjs`，改动 `scripts/`、`tests/e2e/lib/`、`tests/e2e/cua/window_filter*.mjs`、`Dockerfile*`、`pnpm-lock.yaml`、`pnpm-workspace.yaml`、`packages/plugin-sdk/package.json` 或插件清单/`package.json` 时运行纯 Node 的 `make test-scripts-node`（`Dockerfile*` 同时在 `rust-lint-wasm` 触发 `make test-k8s`）；依赖 `cargo` 的 `scripts/plugin-workspace.test.mjs`、`scripts/export-ts.test.mjs` 与聚合入口 `scripts/plugin-governance.test.mjs`（含 `inventory-deps.test.mjs` 的真实清单、版本一致性与 `pnpm-lock.yaml` 校验）留在 `rust` 作业并在全量或相关脚本、依赖闭包、`pnpm-lock.yaml` / `pnpm-workspace.yaml`（对称覆盖）或插件清单/UI `package.json` 改动时执行（全量模式不再重复跑 `plan` 已完成的纯 Node 单测）；依赖已编译 `agistack-host` 与 `pnpm` 依赖的 `scripts/plugin-governance/policy-parity.test.mjs` 随 `make test-plugin-catalog` 在 `signed-catalog` 与市场验证中真实执行，`scripts/lib/check-market-publication.test.mjs` 与 `scripts/check-market-drift.test.mjs` 由市场工作流 `build-and-verify` 覆盖；[snapshot.js](../crates/adapters-browser/assets/snapshot.js) 改动同时触发 `desktop_only` 前端校验。
- **市场只读 PR 与定时巡检提效**：[plugin-market-index.yml](../.github/workflows/plugin-market-index.yml) 在 `pull_request` 上向 [plugin-programs.yml](../.github/workflows/plugin-programs.yml) 传入 `changed_only=true`，仅在触及 `agistack-browser-mcp` / `agistack-lsp-mcp` 的 5-crate 闭包、`plugins/agistack.{browser,lsp}`、`apps/host/src/plugin_cli`、`crates/plugins/src/program.rs`、`scripts/plugin-programs.mjs` 或市场工作流本身（以及 `ci:full` / `[ci full]`）时才触发 6 平台交叉编译；定时巡检改为每日一次（`15 3 * * *`）并由纯 Node 的 `schedule-preflight`（[check-market-drift.mjs](../scripts/check-market-drift.mjs)）校验线上双索引 Ed25519 签名、兼容性策略、官方清单与 GitHub Releases 资产一致性，确认零漂移时跳过重编与 Pages 重复部署，任何异常或漂移均 Fail-Closed 回退全量发布；主分支推送、`repository_dispatch` 和手动发布始终全量执行。
- **防漂移维护**：新增官方插件、签名 E2E 文件、跨目录脚本助手或 `make wasm` 目标 crate 时，同步更新 [ci-graph.mjs](../scripts/lib/ci-graph.mjs) 与 [ci-impact.mjs](../scripts/ci-impact.mjs)，[ci-impact.test.mjs](../scripts/ci-impact.test.mjs)（含全部 CI 测试套件与 Desktop 壳测试的传递导入闭合守卫）与 [export-ts.test.mjs](../scripts/export-ts.test.mjs) 会自动检测覆盖漂移。本地可用 `make ci-plan` 预览已提交分支相对 `main` 的增量执行计划。
- **Desktop Release 发布提效**：[desktop-release.yml](../.github/workflows/desktop-release.yml) 让 `build-web` 与 `preflight` 并行（`package` 仍强制依赖 `[preflight, build-web]`）；Linux `ubuntu:22.04` 容器通过只读挂载宿主机 `$RUSTUP_HOME` 与 `$CARGO_HOME/bin` 复用 `dtolnay/rust-toolchain@1.100.1` 工具链，消除每次重装 `rustup` 开销并继续执行 `check-glibc --max 2.35`；6 平台桌面 Host（`agistack-host` / `agistack-plugin-host`）的 `cargo build --locked --release` 步骤通过步骤级环境变量 `CARGO_PROFILE_RELEASE_LTO=false` 与 `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16`（配合独立缓存键 `desktop-host-fast-${{ matrix.target }}`）仅关闭跨 crate LTO，自动保留根 [Cargo.toml](../Cargo.toml) `[profile.release]` 的 `opt-level = "z"`、`strip = true`、`panic = "unwind"` 与 `wasmi`/`cranelift-codegen`/`regalloc2` 覆盖；根 `Cargo.toml` 保持零改动，确保 Stage 4B 治理下 28 个插件零 Layer-1 漂移且 24 个已发布官方插件与 MCP 产物字节零变化。本地 Linux x86_64（4 vCPU）微基准实测：`agistack-host` 单二进制 warm relink 为 `39.58s`（对比同机 `lto = "thin"` `367s`），全部 `agistack-bench` 延迟与 `VmRSS < 256 MiB` 硬预算均以 40x+ 余量通过；二进制体积相对 `0.3.0` 正式发布（`run 51714700023`、`[profile.release]` fat LTO）的 Linux x86_64 实测对比为：`agistack-host` `61.83 MiB` -> `94.41 MiB`（`+32.58 MiB` raw，`gzip -6` `34.95 MiB`）、`agistack-plugin-host` `12.50 MiB` -> `17.98 MiB`（`+5.48 MiB` raw，`gzip -6` `5.89 MiB`），两者合计未压缩增量 `+38.06 MiB`（`gzip -6` 合计 `40.84 MiB`）。注意：`39.58s` 仅代表 Linux 本地单二进制热重链微基准，不可直接外推为正式六平台 Desktop Release 全流程墙钟（`0.3.0` 正式六平台基线 `run 51714700023` 含编译、打包、签名、公证、验签与上传共 `51m 11s`，其中 `darwin-x64` `47m 50s`、`darwin-arm64` `45m 32s`）；正式六平台墙钟收益与各平台压缩后安装包（AppImage / DMG / NSIS）最终体积增量须以真实六平台 `dry_run` 或正式发布实测为准。

## 构建一次，隔离签名

- 同一次运行由 `plugin-host` 编译 Host、独立插件宿主 `agistack-plugin-host` 与 Browser、CUA、LSP 三个 MCP。只对传输副本移除调试信息，归档保留可执行权限。消费方恢复到同一目录并检查五个文件的执行权限，成功后才用 `make -o plugin-test-host`。默认共享构建失败时必须报错。
- 对照实验可将仓库变量 `CI_SHARE_PLUGIN_HOST` 设为 `false`，让每组在自己的 Runner 上构建。比较时计入共享构建、上传、下载、缓存写回与等待 Runner 的时间。实验后恢复原设置。共享与独立构建使用不同的 Cargo 缓存，签名套件中只由 Catalog 写回官方 Guest 缓存（`signed-guests` -> `target/plugin-wasm`），并由 Sessions 在主分支写回离线升级夹具共享的默认 release profile 缓存（`signed-guests-staged` -> `target/plugin-wasm-staged`）。
- [工具链构建器](../apps/host/src/plugin_cli/project/toolchain.rs)在非工作区插件显式设置 `AGISTACK_PLUGIN_WASM_TARGET_DIR` 时复用共享 wasm32 target 目录，并通过 `cargo rustc -- --remap-path-prefix=<dir>=/plugin` 仅重映射最终 `cdylib` 路径，使跨临时目录编译的升级夹具共享完全一致的依赖 `CARGO_ENCODED_RUSTFLAGS` 且保持产物字节级可复现；工作区官方插件与未显式设置的外部用户构建保持原有行为不变。
- [签名助手](../tests/e2e/lib/signed_packages.mjs)只在单个作业的新临时目录 `AGISTACK_E2E_UNSIGNED_CACHE` 里共享官方源码 `pack(id)` 的未签名归档，并用按插件粒度的跨进程锁避免并发 worker 重复冷编译同一官方插件，同时提供有界并发 `packAll` 加速全目录打包。每个发布者复制后独立签名和验签。自定义目录、修改后的测试包和预构建输入各自打包。不要在发布者之间共享私钥、信任配置、已签名副本或可变 Profile。
- 普通源码 `plugin pack` 已执行严格检查。保留 [CLI 负例](../apps/host/tests/plugin_cli.rs)，避免每次打包前再执行一遍 `plugin check --strict`。单独测试检查命令以及 `--prebuilt` 输入时，分别遵循各自的校验流程。
- 多文件 Rust 集成测试优先按 crate 收拢为单一 `tests/integration/main.rs` 入口（显式通过 `--test <name>` 调用的契约/CLI/Wasm/PG 入口除外），在不减少用例数与 `cargo-nextest` 进程级隔离的前提下减少重复链接开销。

## 让市场验证复用 Cargo 依赖

- CI 和六平台编译的 Cargo 缓存只在 `main` 写回。PR 生成的合并引用缓存仅供同一 PR 使用，容易挤掉其他 PR 也能恢复的主分支缓存。代价是改动锁文件或工具链的 PR 在合并前多次推送时，可能反复编译新增依赖。保留工具链、平台、编译环境和依赖指纹。
- 只读市场作业使用 CI 的 `plugin-host` 作业 ID 作为 `shared-key`。改名时同步更新两处，保持一致的 Rust 工具链和 `CARGO_TERM_COLOR`。市场作业仍在自己的检出目录执行 `cargo build --locked -p agistack-host -p agistack-plugin-host`，无需等待另一个工作流或下载其可执行文件。
- 只有正式发布需要单独编译并运行 `export_curated`。保留发布专用的 `build-and-verify` 缓存，避免每小时重编导出器的开发依赖。关闭共享 Host 实验时，只读市场作业也从这个缓存恢复。CI 的全目标 Clippy 和工作区测试继续覆盖示例编译。

## 让只读检查与发布分开

CI 和[市场工作流](../.github/workflows/plugin-market-index.yml)分别按 PR 编号取消同一 PR 的过期检查。手动只读运行与正式发布使用不同并发组。只有发布任务共用 `plugin-market-pages`，保留正在运行的发布。GitHub 仍可能替换同组中等待的运行，排查时核对事件和提交。

准备连续提交时，先在本地跑完受影响的检查，再把可分别审查的提交一次推送到 PR。新提交触发取消时，已运行的作业时间仍会计入消耗。若旧提交已运行数分钟，优先减少中间推送，避免给每次 PR 检查增加固定等待。

市场工作流对 PR 和 `main` 使用不同路径过滤。手动验证市场时选择 `read_only=true`，在 `main` 上默认会发布。保留[六平台构建](../.github/workflows/plugin-programs.yml)和[市场签名验证](plugin-market.md)。Browser 与 LSP 构建成功后，签名使用同一作业内已经检查的包。只有定时刷新和 `repository_dispatch` 可在两个已发布包均存在时走复用路径，仍需验签。保留同版本内容一致性校验。

**发布失败先看出错步骤。** PR 只读验证不执行正式发布时的 `--same-payload-as` 比较。修改插件后端、UI 或共享依赖时，检查哪些已发布包的实际内容会变化，并同步更新相关清单的版本。若发布日志提示 `published payload or signer differs`，先定位报错前的插件和版本，再按[签名和验证](plugin-cli.md#签名和验证)核对可信发布者和包内文件。内容或签名者改变需要新版本，不要盲目重跑、覆盖已有制品或跳过验证。

## 如何验证改动

从仓库根目录按变更选择检查。以下命令展示工作流、测试分组、报告和缓存的快速检查。

```sh
actionlint
make -n test-plugin-packages
make ci-plan
node --test scripts/ci-impact.test.mjs scripts/export-ts.test.mjs scripts/ci-timings.test.mjs scripts/signed-packages.test.mjs
```

`make -n` 只展示命令。实际运行受影响的目标，例如 `make test-plugin-tools` 同时覆盖原生测试和 Tools E2E。`make ci` 覆盖本地平台检查、编译基准和 Web 构建，四组签名测试另跑 `make test-plugin-packages`。修改工作流后查看 GitHub 上真实的作业依赖、失败传播和执行耗时。

## 判断是否提效

用已登录的 GitHub CLI 和[统计脚本](../scripts/ci-timings.mjs)读取 PR 样本。以下 UTC 窗口分别查询 #223 优化前的基线与合入后的最新样本。

```sh
node scripts/ci-timings.mjs --until 2026-12-21T08:55:01Z --limit 10
node scripts/ci-timings.mjs --since 2026-12-21T10:06:39Z --limit 10
node scripts/ci-timings.mjs --since 2026-12-21T10:06:39Z --until 2026-12-21T12:31:00Z --limit 30 --cancelled
```

1. 比较其他改动时将分界点改为对应的 UTC 时间。按 PR 去重并用提交 SHA 配对 CI 与市场检查。查看 `withMarket` 和 `ciOnly` 两组，核对样本是否使用了目标工作流。单独统计主分支推送、定时发布和重跑。
2. 等待时间从首个作业开始算到最后一个结束，包含作业之间的排队。首次启动延迟另看 `ciStartDelaySeconds` 和 `marketStartDelaySeconds`。Runner 分钟数为各执行作业时长之和，未经计费取整或平台倍率调整。
3. 同时报告样本数、等待时间 P50/P90 和 Runner 分钟数。检查 `excluded`、`ciAttempt` 和 `marketAttempt`。报告只取最后一次尝试，失败、取消、局部重跑与已被替换的提交要另查。缓存字段 `false` 可能包含部分恢复，`null` 表示没有测量。
4. 如果等待变长，先看最后结束的作业。下游开始时间减去最后一个依赖的结束时间，即为调度和排队耗时。若排队主导，先检查并发竞争，再考虑加分片。若总分钟数增加，排查重复编译、制品传输和缓存写入。用多个可比样本确认趋势，保留原有断言、超时和性能预算。

第三条命令还会分别统计窗口内创建、首次运行即取消且未重跑的 PR 检查。查看 `cancelled.ci` 和 `cancelled.market`。它们按运行 ID 去重，覆盖已失去 PR 关联的旧提交，不受 `--limit` 影响，也不进入成功样本的中位数。未分配 Runner 的取消运行计为零分钟。重跑可能继承先前的作业，最新一次仍取消的只计入 `excludedReruns`，重跑成功的历史取消成本需另查。

这个窗口中，#226 和 #227 的旧提交有 3 次 CI 和 2 次市场检查被取消，分别消耗 118.55 和 26.30 Runner 分钟。排查其他窗口时，先核对同一 PR 的后续提交，取消也可能由人工操作触发。

用报告里的 `ci` 和 `ciAttempt` 查询各作业的时间。检查市场工作流时换成 `market` 和 `marketAttempt`。

```sh
run=50773554720
attempt=1
gh api "repos/{owner}/{repo}/actions/runs/$run/attempts/$attempt/jobs?per_page=100" \
  --jq '.jobs[] | select(.conclusion != "skipped") | [.name,.started_at,.completed_at] | @tsv'
```

### 首次上线观察

以下数据取自 2026-12-21 的 GitHub Actions 作业时间，用作排查示例。每组只有五个历史样本，P90 此时等于该组最大值。后续优化应重新取近期基线。

| PR 样本 | 数量 | 等待 P50 | 等待 P90 | Runner 分钟 P50 |
| --- | ---: | ---: | ---: | ---: |
| #212–221，含市场验证 | 5 | 16 分 02 秒 | 19 分 01 秒 | 79.07 |
| #212–221，仅 CI | 5 | 16 分 11 秒 | 16 分 59 秒 | 66.07 |

[#223 的 CI](https://github.com/s1366560/agi-demos/actions/runs/50773554720) 与[市场验证](https://github.com/s1366560/agi-demos/actions/runs/50773554676)合计用时 17 分 32 秒、74.10 Runner 分钟。相对同类 PR，Runner 分钟减少 6.3%，等待增加 90 秒。最后完成的是 Automation，耗时可拆为共享构建 5 分 26 秒、排队 5 分 57 秒、套件执行 6 分 09 秒。只看套件执行时间会漏掉大部分等待。

### 市场验证最晚结束时

#223 合入后，按每个 PR 最新提交的全部检查完成时间排序，最先成功的五个新流程样本为 #226、#228、#229、#227、#231。#226 只改文档，仅运行 CI。其余四个含市场验证，等待 P50 为 15 分 14 秒，Runner 分钟 P50 为 74.56。与上表同组相比，分别下降 5.0% 和 5.7%。样本少，#229 还更换了工具链，不能据此推断长期收益。

先看每个样本的 `marketTiming.afterCiSeconds`。市场早于 CI 结束时该值为零，未触发市场检查时 `marketTiming` 为 `null`。若 `build-and-verify` 最晚完成，查看市场作业自身的 `cargoCacheHit`。打开 `Cache Cargo artifacts` 日志，区分 `No cache found` 和通过 `restore-key` 恢复。分别比较 `hostSeconds` 与 `indexSeconds`，旧流程的 `hostAndExporterSeconds` 还包括导出器。报告省略跳过或缺少计时的步骤。

例如 [#231 的 CI](https://github.com/s1366560/agi-demos/actions/runs/50801066731) 共享 Host 精确命中缓存，[市场作业](https://github.com/s1366560/agi-demos/actions/runs/50801066695/job/156776623851)却没有找到 Cargo 缓存。六平台编译结束后仅等待 8 秒，构建 Host 和导出器用时 402 秒，生成并验证索引用时 437 秒。另三个市场样本恢复了部分缓存，构建用时 110–141 秒。市场作业比 CI 晚结束的 176 秒是两个工作流的结束时间差，不能全部归因于冷缓存。

若耗时集中在索引步骤，先核对历史版本数量、网络重试和限流。[Git 来源](plugin-market.md#git-releases)最多同时下载 4 个包，已完成但等待处理的包也占用名额。每个包最多 64 MiB，调高并发前检查峰值内存。保留完整分页和逐包验签，不能只读取每个插件的最新版。运行 `cargo test --locked -p agistack-plugins --lib market_index::`，验证乱序返回时的索引一致性和失败时的原文件保护。

### 主分支对照

按 `push` 事件单独比较 `CI` 工作流，排除市场发布和定时任务。#212–221 对应的 10 次推送中，9 次首次成功，另一次有重跑。用这 9 次作为基线，对比优化后连续 3 次首次成功的推送。

| 主分支 CI | 耗时 | Runner 分钟 | 最后结束的检查 |
| --- | ---: | ---: | --- |
| 优化前中位数 | 14 分 47 秒 | 61.75 | |
| [#223](https://github.com/s1366560/agi-demos/actions/runs/50776725873) | 13 分 43 秒 | 58.77 | Sessions |
| [#225](https://github.com/s1366560/agi-demos/actions/runs/50778681219) | 14 分 47 秒 | 54.17 | Rust 汇总 |
| [#224](https://github.com/s1366560/agi-demos/actions/runs/50779392503) | 13 分 32 秒 | 48.45 | Rust 汇总 |

这三次的中位数为 13 分 43 秒和 54.17 Runner 分钟，分别下降 7.2% 和 12.3%。其中 #223 的四组签名测试在共享构建完成后 6 到 14 秒内开始，PR 上的最长等待接近 6 分钟。#225 的 Rust 作业精确命中缓存，#224 改动了依赖锁文件，仍可能部分恢复缓存。待验证的改动、排队和缓存状态均不同，PR 提效仍需用后续同类 PR 判断。

同时检查独立的发布结果。[#223 的市场发布](https://github.com/s1366560/agi-demos/actions/runs/50776725723)完成了索引验证和 Pages 部署。[#224 的市场发布](https://github.com/s1366560/agi-demos/actions/runs/50779392453)在 `agistack.agent-runtime@0.3.6` 的同版本比较处失败。主 CI 通过只能说明表中对应的检查完成。
