# AGI Stack 插件版本治理与自动化 Release PR 设计文档

- **状态**: Stage 1 设计提案（仅文档，待评审与协调确认）
- **审计基线**: `origin/main` @ `53cf498ea`（`#256` 合并提交）；失败运行 [Plugin Market Index #51275718691](https://github.com/s1366560/agi-stack/actions/runs/51275718691)
- **适用范围**: `s1366560/agi-stack` 全部 24 个第一方插件（`plugins/agistack.*`）、4 个内置精选插件（`crates/plugins/src/builtin_catalog.rs`，导出 7 个历史/演示归档）、共享 SDK/契约/工具链与 GitHub Releases / GitHub Pages 静态市场发布链路
- **文档落位说明**: 独立放置于 `docs/plugin-version-governance.md`，刻意不修改 `docs/rfcs/README.md` 及 `docs/rfcs/0001..0002`，避免与在途 RFC PR `#261` 产生索引文件冲突；待 `#261` 合并后可按需补充交叉链接。

---

## 1. 背景与目标

### 1.1 问题触发点与根本矛盾

`#256` 合并至 `main`（`53cf498ea`）后，主线 [Plugin Market Index #51275718691](https://github.com/s1366560/agi-stack/actions/runs/51275718691) 在打包并验签 `agistack.agent-runtime@0.3.13` 时触发发布门禁失败：

```text
Verified agistack.agent-runtime@0.3.13 trusted publisher=59bd41e38fbcfd96a988853575e5a3e8 sha256=15a74b2d...
Error: Custom { kind: Other, error: "published payload or signer differs; increment the package version" }
```

该门禁（`agistack-host plugin verify --same-payload-as`）**行为完全正确**，不可关闭或放宽：

1. `#256` 修改了共享 crate（`crates/plugin-abi`、`crates/plugin-sdk`、`Cargo.lock`），同时仅递增了 `agistack.observability`（`0.3.5 -> 0.3.6`）和 `agistack.rightbar`（`0.3.4 -> 0.3.5`）。
2. `crates/plugin-abi` 与 `crates/plugin-sdk` 被静态编译进全部 22 个 `wasm_module` 插件的 `backend/plugin.wasm`，因此其余 20 个未递增版本的插件产物字节均发生变化，其中按字母序排在首位的 `agistack.agent-runtime@0.3.13` 立即触发同版本不可变性拒绝。
3. PR 阶段的 [Plugin Market Index #51271807001](https://github.com/s1366560/agi-stack/actions/runs/51271807001) 以 `PUBLISH=false` 运行，跳过了非 MCP 插件的打包与 `--same-payload-as` 比对，导致问题直到合入 `main` 后才暴露。
4. 与此同时，在途 PR `#254`（`feat/opensky-pr-candidate`）已在分支内提前占用候选版本 `agistack.agent-runtime@0.3.14`（以及 `cua@0.3.9`、`llm-router@0.3.7`、`cloud-edge@0.2.11`、`ptc-wasm@0.3.6`），PR `#253` 已提前占用 `agistack.bot@0.4.0`。当 `#256` 紧急修复需要再次递增 `agistack.agent-runtime` 时，立即产生并行 PR 抢占同一版本号的结构性冲突。

### 1.2 目标、非目标与红线

| 维度 | 具体定义 |
| :--- | :--- |
| **核心目标** | 1. 确立**唯一版本分配归属**：开发 PR 只声明变更意图（变更等级），严禁抢占正式版本号；只有统一 Release PR 与串行发布流程分配真实版本。<br>2. 建立**基于可复现输入图 + 规范化制品内容**的双层变更识别与规划：未变化插件默认复用既有已验证制品，消除重建噪声与无意义版本膨胀。<br>3. 构建**事务式、幂等、可恢复的串行发布状态机**：所有构建、签名与不可变性预检全部通过后再执行外部 Release 创建，失败/取消可安全续跑。 |
| **非目标** | 1. 本阶段（Stage 1）不接手 `#256` 紧急修复，不修改 `#253` / `#254` / `#260` / `#261` 分支或占用其版本号。<br>2. 不修改现有 `agipkg` 签名协议、信任模型、不可变性校验逻辑或 `crates/plugins` 运行时安装安全边界。<br>3. 不引入需要自建外部数据库或独立发布服务器的重型基础设施；完全基于仓库文件、GitHub Actions、GitHub Releases 与 GitHub Pages。 |
| **安全红线** | 严禁：强推（`git push --force`）、覆写或删除已发布 GitHub Release/资产、跳过 `--same-payload-as` 不可变性校验、降低 Ed25519 签名或可信发布者校验、将重建噪声或签名异常当作自动升级理由、扩充 CI 权限或向 PR 流程暴露签名私钥、未经用户明确批准触发真实市场发布或修改正式工作流切换。 |

---

## 2. 现状全链路审计

### 2.1 工作流与校验脚本审计

| 组件 | 路径 | 当前职责 | 审计发现的结构性缺陷 |
| :--- | :--- | :--- | :--- |
| 市场索引与官方发布工作流 | [plugin-market-index.yml](../.github/workflows/plugin-market-index.yml) | `push(main)`、`pull_request`、每小时 `schedule`、`repository_dispatch(plugin-released)`、`workflow_dispatch`；编译 Host、可选编译 6 平台 MCP、运行 `export_curated` 与全部 24 个插件的打包/签名/发布、生成并签名 `site/index.json` 并部署 Pages | 1. **PR 路径盲区**：`pull_request.paths` 缺少 `crates/plugin-abi/**`、`crates/plugin-sdk/**`、`crates/plugin-sdk-macros/**`、`crates/core/**`、`packages/**`、`Cargo.lock`、`Cargo.toml`、`rust-toolchain.toml`、`.node-version`、`builtin_catalog.rs` 及 21 个第一方插件目录；且 `PUBLISH=false` 跳过全量打包与 `--same-payload-as`。<br>2. **非事务部分发布**：在 `for manifest in plugins/agistack.*/agistack-plugin.toml` 字母序循环中边打边发；前序插件若已 `gh release create`，后续插件遇不可变性冲突或网络重置即中止，留下半发布状态且 Pages 未更新。<br>3. **首错掩盖**：字母序首个插件 `agistack.agent-runtime` 失败即退出，遮蔽其余 20 个同样受影响的插件。<br>4. **全量重编与重签噪声**：每次 `main` 推送无差别重建 7 个精选包 + 24 个官方包 + 6 平台 MCP（`reuse_published` 仅对 `schedule`/`repository_dispatch` 开启），用新 UTC 时间戳重新签名并重新下载已发布资产做比对，放大网络重置与原生 Runner 漂移风险。<br>5. **开发提交与发布耦合**：普通功能 PR 合并至 `main` 立即触发正式发布，强迫开发 PR 提前写死版本号。 |
| 单包手动发布工作流 | [plugin-release.yml](../.github/workflows/plugin-release.yml) | `workflow_dispatch` 手动指定 `plugin_dir`、`release_tag`、可选 `oci_target` 与 `market_repo`，打包签名并上传 GitHub Release，随后派发 `plugin-released` | 1. **双头发布归属冲突**：可从任意分支或旧标签绕过 `main` 直接发布官方插件（实证：运行 `50705330254` 从分支发布 `agistack.rightbar@0.3.0` 后，立即导致 `main` 触发的 `50706133448` 因 `main` 清单仍为 `0.2.4` 而失败）。<br>2. **缺少护栏**：无 `concurrency` 串行组；未校验 `release_tag == <id>@<version>`；未按 SemVer 预发布标识传 `--prerelease`。 |
| 六平台原生 MCP 编译工作流 | [plugin-programs.yml](../.github/workflows/plugin-programs.yml) | 6 个 Runner（Linux/macOS/Windows x x86_64/aarch64）交叉/原生编译 `agistack-browser-mcp` 与 `agistack-lsp-mcp` | 1. **全有或全无复用**：`reuse_published` 同时检查 `browser` 和 `lsp`，任一缺失即全量编译两者；`push(main)` 永不复用。<br>2. **可复现性缺口**：Windows 启用了 `RUSTFLAGS="-C link-arg=/Brepro"`，但 Linux/macOS 未传递 `--remap-path-prefix` 或可复现链接参数，Runner 镜像（Xcode/ld64/glibc）或检出目录名变化可引入原生二进制噪声。 |
| 发布门禁脚本 | [check-market-publication.mjs](../scripts/check-market-publication.mjs) | 1. `keys`：发布前强制确认 `PLUGIN_SIGNING_KEY_B64` 与 `MARKET_SIGNING_KEY_B64` 均存在。<br>2. `verify`：执行 `agistack-host plugin index-verify --trusted-keys`，并核对 `plugins/agistack.*` 清单版本与 `site/index.json` 中稳定版主条目及下载项一致。 | 1. `officialPlugins()` 仅扫描 `plugins/agistack.*`，未核对 `builtin_catalog.rs` 导出的 4 个精选插件。<br>2. `checkVersions()` 严格要求 `plugins/agistack.*` 中每个非 prerelease 清单版本等于 `index.json` 的 `entry.version`（最高稳定版）——这要求：`main` 上尚未发布的新插件或回退场景必须有显式发布状态元数据隔离，不能把未发布开发清单直接当作已发布清单校验。 |
| 静态市场在线验收工作流 | [plugin-online.yml](../.github/workflows/plugin-online.yml) | 手动在 `main` 上验证公开签名索引与所有第一方源码版本匹配，并在空白 Desktop/Cloud 配置下执行首装与升级验收 | `tests/e2e/plugin_online_packages.mjs` 直接复用 `checkVersions` 和 `officialPlugins('plugins')`。只要 `main` 上已发布插件的 `agistack-plugin.toml` 在 Release PR 合并前保持为**当前已发布版本**，`plugin-online.yml` 在整个开发窗口期均保持绿色。 |

### 2.2 实际导出、打包、签名与索引入口审计

| 环节 | 源码入口 | 决定产物字节的关键机制 |
| :--- | :--- | :--- |
| 精选包导出 | [export_curated.rs](../crates/plugins/examples/export_curated.rs)、[builtin_catalog.rs](../crates/plugins/src/builtin_catalog.rs) | 导出 4 个精选插件，并为所有 `2.0.0` 条目自动克隆一份 `2.0.1` 补丁版，共 7 个归档：`agistack-plugin-json-tools@2.0.0/2.0.1`、`agistack-plugin-text-metrics@2.0.0/2.0.1`、`agistack-plugin-release-pack@2.0.0/2.0.1`、`agistack-plugin-nextgen-preview@9.0.0-alpha.1`。其中前两者的 `wasm_js` 会在 `pack --prebuilt` 时编译 `backend/entry.qjsc` 字节码。 |
| CLI 构建与检查 | [plugin_cli.rs](../apps/host/src/plugin_cli.rs)、[project.rs](../apps/host/src/plugin_cli/project.rs)、[check.rs](../apps/host/src/plugin_cli/project/check.rs)、[toolchain.rs](../apps/host/src/plugin_cli/project/toolchain.rs)、[build.mjs](../apps/host/src/plugin_cli/project/build.mjs) | 1. **资产白名单**：仅打包 `locale`、`docs`、`skills`、`workflows`、`rules`、`icon.svg`、`README.md`、`LICENSE` 及编译产物（`backend/*`、`ui/*`）；`tests/` 与单元测试文件**不进入** `.agipkg`。<br>2. **版本一致性检查缺口**：`check_version_parity`（校验 `agistack-plugin.toml` 与 `backend/Cargo.toml`、`ui/package.json` 版本一致）仅在 `plugin check --strict` 时开启（`!packing && strict_flag`），`plugin pack` 默认不启用。<br>3. **Wasm 编译**：执行 `cargo build --lib --release --no-default-features --target wasm32-unknown-unknown`（未显式传 `--locked`，但使用工作区 `Cargo.lock`），通过 `--remap-path-prefix=<sdk>=/sdk` 剥离宿主机绝对路径。<br>4. **UI 编译**：Vite + `@agistack/plugin-bundler` 生成 `ui/client.mjs`、`ui/client.mjs.map`、`ui/assets/*`；`normalizeMaps` 将 `sourceRoot` 规范化为 `agistack-plugin://<id>@<version>/`；[shared.mjs](../packages/plugin-bundler/src/shared.mjs) 将 `react`、`react-dom`、`zustand`、`@agistack/plugin-ui-sdk`、`@agistack/ui-primitives` 设为外部依赖（不打入 bundle）。<br>5. **`wasm_js` 字节码**：`prepare_bytecode` 调用 `agistack_plugins::wasm_host::plugin_driver` + `WasmtimePtcRuntime::compile_plugin_bytecode` 生成 `backend/entry.qjsc`。 |
| 原生 MCP 组装 | [plugin-programs.mjs](../scripts/plugin-programs.mjs)、[program.rs](../crates/plugins/src/program.rs) | 校验 6 平台 ELF/Mach-O/PE 魔数与架构、单文件 <= 48 MiB、总计 < 64 MiB；`stage_program` 将各平台二进制按 12 MiB 分片至 `backend/programs/<platform>/<name>/<idx>.part`，并将 `bytes` 与 `sha256` 写入 `agistack-plugin.json` 的 `runtime.mcp_servers[*].program_variants`。 |
| 归档编码与不可变比对 | [agipkg/mod.rs](../crates/plugins/src/agipkg/mod.rs)、[codec.rs](../crates/plugins/src/agipkg/codec.rs)、[signature.rs](../crates/plugins/src/agipkg/signature.rs) | 1. **确定性封装**：`agistack-plugin.json` 注入 `sdk_api_version`（来自 `AGISTACK_PLUGIN_API_VERSION = env!("CARGO_PKG_VERSION")`）与 `artifact_hashes`，经 RFC 8785 JCS 规范化；USTAR/PAX 头固定 `uid=0, gid=0, mtime=0, mode=0644`，Gzip 固定 `mtime=0, os=255`。<br>2. **签名时间戳噪声**：`SIGNATURE.ed25519` 包含 `created_at_utc: Utc::now()`，因此每次重新签名都会改变外层 `.agipkg` 文件 SHA-256，但不改变 `CHECKSUMS.sha256`。<br>3. **不可变性判据**：`verify --same-payload-as` 比对的是 `prior.signer_key_id == current.signer_key_id`、双端受信状态及 `prior.files["CHECKSUMS.sha256"] == verified.files["CHECKSUMS.sha256"]`。 |
| 市场索引生成 | [market_index/mod.rs](../crates/plugins/src/market_index/mod.rs)、[sources.rs](../crates/plugins/src/market_index/sources.rs)、[output.rs](../crates/plugins/src/market_index/output.rs) | 从 [market/sources.yaml](../market/sources.yaml)（`https://api.github.com/repos/s1366560/agi-stack/releases?per_page=100`）拉取全部非草稿 Release，按 `MAX_PAGES = 10`（上限 **1,000** 条 Release）翻页，以并发度 4 逐包下载并验签，校验标签 `<id>@<version>` 与包内清单一致，同版本字节冲突直接中止。主条目取最高稳定版，全部历史版本按 SemVer 降序写入 `versions[]`。 |

### 2.3 插件清单、现存版本来源与 Seed / Profile / Catalog / 依赖约束盘点

#### 现存版本来源全表（截至 `53cf498ea`）

| 版本来源 | 数量 / 位置 | 实际状态与耦合点 |
| :--- | :--- | :--- |
| 第一方插件主清单 | 24 份 `plugins/agistack.*/agistack-plugin.toml` | 22 个 `wasm_module`（2 个 Schema `2.2` 进程隔离：`observability@0.3.6`、`rightbar@0.3.5`；20 个 Schema `2.1`），2 个 `mcp`（`browser@0.3.10`、`lsp@0.3.6`）。当前与已发布 Release 的差异仅在 `#256` 未发布完的 `observability@0.3.6`、`rightbar@0.3.5`（线上为 `0.3.5`、`0.3.4`）。 |
| 插件后端 Cargo 清单 | 24 份 `plugins/agistack.*/backend/Cargo.toml` | 当前全部与对应 `agistack-plugin.toml` 版本一致。`agistack.bot-acp`（`acp.rs:345`）与 `agistack.cloud-edge`（`tunnel_client.rs:140`）将 `env!("CARGO_PKG_VERSION")` 编入代码。注意 `browser` 与 `lsp` 的 `backend/Cargo.toml` 仅用于 `in-host` 适配，但仍受 `check_version_parity` 约束。 |
| 插件 UI 包清单 | 18 份 `plugins/agistack.*/ui/package.json` | 当前全部与对应 `agistack-plugin.toml` 版本一致；`pnpm-lock.yaml` 以 `workspace:*` / `link:` 引用，修改 UI `version` 不改 `pnpm-lock.yaml`。 |
| 插件契约子包 | 17 份 `contracts/Cargo.toml` + 16 份 `contracts/package.json` | **已存在版本漂移**：全部 17 份 `contracts/Cargo.toml` 均为 `0.2.0`；14 份 `contracts/package.json` 为 `0.2.0`，但 `agistack.cloud-edge/contracts/package.json` 为 `0.2.10`、`agistack.cloud-sandbox/contracts/package.json` 为 `0.2.1`。 |
| 根锁文件 | `Cargo.lock` | 记录全部 24 个 `plugins/*/backend` workspace crate 的版本号；任何开发 PR 修改任一插件 `backend/Cargo.toml` 版本都会改写 `Cargo.lock`，极易造成并行 PR 合并冲突并触发全市场重建。 |
| 平台与 MCP 工具版本 | 根 `Cargo.toml` `[workspace.package].version = "0.2.0"`、`apps/browser-mcp`、`apps/lsp-mcp`、`packages/*/package.json` | 均为 `0.2.0`。`crates/plugins/src/compat.rs:11` 将其作为 `AGISTACK_PLUGIN_API_VERSION` 写入每个 `.agipkg` 的 `sdk_api_version`，并参与 `compatibility.host_api = "^0.2.0"` 校验。改动 `workspace.package.version` 会使全部 31 个归档载荷变化。 |
| 精选目录源码 | `crates/plugins/src/builtin_catalog.rs` + `export_curated.rs` | 硬编码 4 个精选插件版本（`2.0.0` + 自动克隆 `2.0.1`，以及 `9.0.0-alpha.1`），共 7 个已发布资产。 |
| 外部已发布真值 | GitHub Releases（当前 **266** 条：260 插件 + 6 宿主标签 `v0.0.1..v0.0.6`）与 GitHub Pages 签名索引 `index.json` + `index.json.sig` | 受信发布者公钥 ID 固定为 `59bd41e38fbcfd96a988853575e5a3e8`（`market/trusted-publishers.json` 及 `DEFAULT_OFFICIAL_PUBLISHER_KEY`）。**容量预警**：当前已消耗 266 / 1,000 分页配额（26.6%）；按当前每次共享改动递增 22 个包的速度，仅需约 33 次共享改动即触达 `MAX_PAGES = 10` 硬上限并导致 `index-gen` 全面失败。 |

#### Seed / Profile / Catalog / 依赖约束盘点

- **Profiles（无版本硬编码）**：`profiles/cloud.yaml`（7 项）、`profiles/desktop.yaml`（7 项）、`profiles/headless.yaml`（4 项）仅声明未带版本号的 `default_plugins` ID 列表。
- **Official Packs（无版本硬编码）**：[market_packs.rs](../crates/plugins/src/market_packs.rs) 的 4 个组合包（`core-agent`、`developer-workstation`、`memory-and-workflows`、`automation-and-bots`）仅声明插件 ID；[official_remote](../crates/plugins/src/market_packs.rs#L24-L60) 显式拒绝 prerelease 且强校 `signer_key_id` 与 `sha256`。
- **First-Boot Seed 选择**：[first_boot.rs](../crates/plugins/src/lifecycle/first_boot.rs#L79-L103) 的 `find_seed_archive` 按文件名 `<id>-<semver>.agipkg` 选取最高**稳定版**（过滤 prerelease）。[scripts/plugin-seeds.mjs](../scripts/plugin-seeds.mjs) 与 [scripts/plugin-local.mjs](../scripts/plugin-local.mjs) 均从本地源码即时打包，不写死版本号（注：`plugin-seeds.mjs` 硬编码了 7 个插件 ID，未包含 `cloud.yaml` 新增的 `cloud-sandbox`、`cloud-edge`、`skills-rules`，属于独立可改进点，不阻塞版本治理）。
- **依赖版本约束（运行时支持但清单尚未填写）**：`agistack-plugin.schema.json`、`market_packs/plan.rs:148` 与 `lifecycle/install/parallel.rs:509` 均支持 `dependencies[*].version_range`（SemVer 范围校验），当前 24 份官方清单均未填写 `version_range`（全部依赖 `capability:*` 或未限版本的 `agistack.mcp` / `agistack.dev-workspace`）。未来引入 `version_range` 后，Release PR 事务必须同步校验所有上游/下游范围兼容性。
- **历史基线与测试引用**：[public_upgrade_catalog.mjs](../tests/e2e/lib/public_upgrade_catalog.mjs) 固定了旧基线 `baseVersion`（`0.2.3`/`0.2.6`/`0.3.0`/`0.3.2`）和 `compatibleSince`（`cua@0.3.7`、`workflows@0.3.6`）并断言当前版本大于基线；`apps/web/src/plugins/packages/translations.ts` 仅保留 `agent-runtime@0.2.4..0.2.6` 历史翻译兜底。单调递增的新版本天然兼容这些历史锚点。
- **GitHub 分支保护现状**：经 GitHub API 核查，`s1366560/agi-stack` 的 `main` 当前未开启传统 branch protection（HTTP 404），Ruleset `26828444` 处于 `enforcement: disabled` 状态，**尚未启用 GitHub Merge Queue**。因此设计必须原生兼容无 Merge Queue 的单主线串行并发协调，同时预留 `merge_group` 接入能力。

---

## 3. 历史失败类型实证分析（2026-12-16 至 2026-12-23，共 26 次失败）

对 `Plugin Market Index` 最近 26 次失败运行的日志和关联修复提交进行逐一分类：

| 失败类型 | 实证 Run ID 与提交/PR | 报错表象 | 根因与现有流程缺陷 | 新治理架构如何根治 |
| :--- | :--- | :--- | :--- | :--- |
| **F1: 共享 Rust SDK/ABI 或依赖锁变更未传递递增** | `51275718691` (`#256`)、`50804696712` (`#232` -> `#233`)、`50779392453` (`#224` -> `#228`)、`50746341234` (`#217` -> `#218`)、`50251304647` (`#205`)、`50244515799`、`50224566169`、`49979335311` | 首个受影响插件（常为字母序第一的 `agistack.agent-runtime`）报 `published payload or signer differs` | 开发者手工推断影响面，遗漏共享 crate（`plugin-abi`/`plugin-sdk`/`core`/`contracts`）或 `Cargo.lock` 传递影响；PR 检查未跑传递影响分析与载荷比对 | 依赖图闭包 + 规范化制品比对自动发现全部真实载荷变化的插件；统一 Release PR 原子递增所有受影响项，不靠人肉猜清单 |
| **F2: 工具链或 Runner 环境升级引发产物字节变化** | `50796584231` (`#229` Rust 1.100.1 / Node 26.15.1 -> `#231` 补增 `browser@0.3.7`)、`50704645159` (`#209`) | 6 平台原生 MCP 包（`agistack.browser@0.3.6`）报 `published payload or signer differs` | 工具链显式升级改变编译器输出，但 PR 未纳入全部原生变体影响规划；且未区分“显式工具链升级”与“无输入变化的 Runner 噪声” | `rust-toolchain.toml` / `.node-version` 纳入显式可复现输入指纹；显式工具链升级由 Release PR 统一评估并仅递增实际字节变化的包；无输入变化时的重建差异定性为噪声阻断而非自动升版 |
| **F3: 精选包（`builtin_catalog.rs`）元数据被误改** | `51011883310` (`#247` 仓库更名 -> `#248` 回退 `homepage`) | `agistack-plugin-json-tools@2.0.0` 报 `published payload or signer differs` | 批量搜索替换改动了冻结的历史精选包清单字段，PR 阶段未校验 `export_curated` | 将 4 个精选插件（7 个归档）纳入只读变更检测；无显式精选包升级意图时，PR 阶段即阻断对冻结历史载荷的任何改动 |
| **F4: 双头发布（`plugin-release.yml` 越过 `main` 抢发）** | `50706133448` (`repository_dispatch`, 紧随 `plugin-release.yml` `50705330254`) | `Missing or conflicting signed releases in market index: agistack.rightbar@0.2.4` | `plugin-release.yml` 先发布了 `agistack.rightbar@0.3.0`，但 `main` 清单仍停留在 `0.2.4`，导致索引最高稳定版与 `main` 清单分裂 | 确立唯一发布归属：官方 `agistack.*` 插件只能通过 `main` 的统一 Release PR 状态机发布；`plugin-release.yml` 仅限第三方/显式受控场景，禁止绕过主线状态 |
| **F5: 并行 PR 抢占同一候选版本（结构性冲突）** | `#256` 紧急修复 vs `#254`（候选 `agent-runtime@0.3.14`）vs `#253`（候选 `bot@0.4.0`） | 合并顺序决定谁的版本号作废、产生 `Cargo.lock` 与清单冲突及二次补丁 PR | 版本分配权下放到每个并行开发 PR，先合入者抢占 `0.3.14`，后合入者必须重写多文件并重跑全部 CI | 开发 PR 零版本编辑，仅提交独立 changeset 文件；版本号延迟到 `main` 上串行的 Release PR 统一计算与分配 |
| **F6: 瞬时网络/外部依赖故障与重复定时失败放大** | `51031847045` (`schedule`, `connection reset by peer`)、`50788495732`、`50750268033`、`49966307755` (`SSRF_DENIED`) | 下载已发布包重试失败，或主线未修前每小时定时任务重复失败告警 | 未变化的已发布包在每次运行中仍被反复重建、重签、重新下载比对；且发布流程不可分段续跑 | 未变化包直接复用既有已验证索引/资产元数据；下载与校验引入有界退避重试；主线未合并新 Release PR 时定时任务仅做只读索引同步/巡检 |
| **F7: PR 期真实构建/清单缺陷** | `51225647571` (`#254`)、`50808564676`、`50264665655`、`49962719319` | `plugin check --strict` 或 UI/测试夹具失败 | 真实代码缺陷（应继续在 PR 期阻断） | 保留并增强 PR 只读预检，绝不削弱任何源码、Schema、权限或严格校验 |

---

## 4. 共享依赖、构建输入与实际产物变化关系矩阵

以下依赖矩阵基于当前 `53cf498ea` 实际执行的 `cargo tree --locked --no-default-features --target wasm32-unknown-unknown -e normal`、原生 MCP `cargo tree` 及 18 份 `plugins/*/ui/package.json` 解析结果实测得出（**关键区分**：插件后端默认启用 `in-host` feature，但真正打包进 `.agipkg` 的是 `--no-default-features --target wasm32-unknown-unknown` 构建产物，因此 `in-host` 专属依赖如 `crates/harness`、`crates/sandbox-docker`、`crates/bot-runtime` **不会**进入 `.wasm` 产物）：

### 4.1 共享输入 -> 实际产物影响半径矩阵

| 输入层 | 具体路径 / 来源 | 实际受影响的打包插件数 | 具体影响对象与进入归档的产物 |
| :--- | :--- | ---: | :--- |
| **全局平台 API 版本** | `Cargo.toml` `[workspace.package].version`（`AGISTACK_PLUGIN_API_VERSION`） | **31 / 31**（24 官方 + 7 精选） | 全部 `.agipkg` 的 `agistack-plugin.json`（`sdk_api_version` 字段） |
| **归档打包器与 CLI** | `crates/plugins/src/agipkg/{mod,codec}.rs`、`crates/plugins/src/program.rs`、`apps/host/src/plugin_cli.rs`、`project.rs`、`toolchain.rs` | **24 ~ 31**（视改动模块） | 归档规范化布局、JCS 清单、source map 归一化、分片与字节码生成 |
| **Rust 工具链与 Release Profile** | `rust-toolchain.toml`、根 `Cargo.toml` `[profile.release]` | **24 / 24** | 22 个 `backend/plugin.wasm` + 2 个 6 平台原生 MCP 二进制 |
| **共享 Guest SDK / ABI / 宏** | `crates/plugin-abi`、`crates/plugin-sdk`、`crates/plugin-sdk-macros` | **22 / 24** | 全部 22 个 `wasm_module` 插件的 `backend/plugin.wasm` |
| **共享 UI 打包器与前端工具链** | `packages/plugin-bundler/**`、`apps/host/src/plugin_cli/project/build.mjs`、`.node-version`、`pnpm-lock.yaml`（Vite/Rollup/esbuild/PostCSS 子图） | **18 / 24** | 全部 18 个含 `ui/` 插件的 `ui/client.mjs`、`ui/client.mjs.map`、`ui/assets/*` |
| **跨插件 Rust 契约（高频）** | `plugins/agistack.agent-runtime/contracts` | **8 / 24** | `agent-runtime`、`deliverables`、`memory-graph`、`orchestration`、`plan-todo`、`ptc-wasm`、`subagent-team`、`workflows` 的 `backend/plugin.wasm` |
| **共享核心域 crate** | `crates/core` | **5 / 24** | `llm-router`、`ptc-wasm`、`subagent-team`（wasm32）+ `browser`、`lsp`（6 平台原生 MCP 二进制） |
| **跨插件契约（低频）** | `plugins/agistack.dev-workspace/contracts`（wasm: `deliverables`；UI 类型: `agent-runtime`/`deliverables`/`dev-workspace`）、`mcp/contracts`（UI: `dev-workspace`/`mcp`）、`skills-rules/contracts`（UI: `agent-runtime`/`skills-rules`） | **1 ~ 3 / 24** | 对应消费方的 `backend/plugin.wasm` 或 UI 产物（注：纯 TS `import type` 编译期擦除，不产生 JS 字节变化，由二层载荷比对过滤） |
| **专属领域 crate 与 MCP 应用** | `crates/runtime` -> `subagent-team`；`crates/llm` -> `llm-router`；`crates/skill-core` -> `skills-rules`；`crates/adapters-browser` + `apps/browser-mcp` -> `browser`；`crates/lsp` + `apps/lsp-mcp` -> `lsp` | **1 / 24** | 各自对应的单一插件 `backend/plugin.wasm` 或 6 平台 `backend/programs/*` |
| **精选包与 QuickJS 字节码链** | `crates/plugins/src/builtin_catalog.rs`、`export_curated.rs`、`crates/plugins/src/execution/wasm_host.rs`（`plugin_host.js`/`plugin_driver.js`）、`crates/ptc-wasm` | **4 精选 ID（7 归档）** | 精选包的 `agistack-plugin.json`、`backend/index.js`、`backend/entry.qjsc`、`ui/index.html`、`skills/*` |
| **锁文件精准子图** | `Cargo.lock` 中落入某插件 `--no-default-features --target wasm32-unknown-unknown`（31~47 个外部 crate）或 MCP 二进制（`browser-mcp` 123 个、`lsp-mcp` 73 个）解析图的条目 | **精准匹配集合**（0 ~ 24） | 仅影响实际链接该外部 crate 的插件；改动 `apps/operator` / `crates/storage-pg` / `kube` / `sqlx` 等无关锁项影响 **0 个插件** |
| **非打包输入（零影响）** | `plugins/<id>/tests/**`、`ui/src/**/*.test.*`、仅 `in-host` feature 代码、`packages/plugin-ui-sdk` & `packages/ui-primitives`（被 Rollup externalize，除非影响导入语法/签名） | **0 / 24**（经二层载荷校验确认） | 不进入 `.agipkg`，不应触发版本递增 |

### 4.2 输入指纹 vs 实际载荷的双层判定规则

为彻底分离**真实变更**、**无实质变化（注释/测试/无关锁项）**、**正常重建噪声**与**安全/完整性异常**，所有识别和规划遵循下表唯一判定矩阵：

| # | Changeset | 层 1：可复现输入指纹变化 | 层 2：规范化载荷比对（`CHECKSUMS.sha256`） | 已发布基线验签与完整性 | 判定结果与动作 |
| :-: | :---: | :---: | :---: | :---: | :--- |
| 1 | 无 | 未变化 | （默认免重建） | 通过 | **`REUSE_PUBLISHED`**：直接复用既有已验证制品，不重建、不递增。 |
| 2 | 无 | 变化（如注释/测试/类型擦除） | **全部目标变体**（单产物插件 1/1，多平台 MCP 插件 6/6）均与已发布规范化载荷完全一致 | 通过 | **`REUSE_NOOP_DIFF`**：输入路径触碰但全部目标产物零变化，复用已发布制品，不递增。 |
| 3 | 无 | 变化（多平台 MCP 插件，如 `crates/lsp/src/client.rs` 的 `#[cfg(unix)]` 分支） | 仅比对部分平台（如当前宿主一致，其余 5 平台尚未比对） | 通过 | **`PENDING_MATRIX_VERIFY`**：**禁止**凭单宿主一致直接归类为 `REUSE_NOOP_DIFF`；PR/单机报告标记待 6 平台核验，Phase B 必须先完成该 MCP 的 6 平台矩阵全量比对（或保守纳入候选矩阵）后方可落盘复用或分配版本。 |
| 4 | 有（`patch`/`minor`/`major`/`prerelease`） | 变化 | 至少 1 个目标变体与已发布载荷不同 | 通过 | **`PLAN_BUMP`**：按 changeset 聚合最高等级计算新版本并纳入发布计划。 |
| 5 | 有 | 仅元数据/文档或声明级变更 | 全部目标变体与已发布载荷相同（除版本号外） | 通过 | **PR 期告警 / 计划期策略**：若 changeset 为 `none` 则忽略；若声明了显式升级但除版本号外无任何内容变化，默认要求确认或拒绝空版本递增（防止空刷版本）。 |
| 6 | 无 | 变化（共享 SDK/锁/工具链） | 至少 1 个目标变体与已发布载荷**确实不同** | 通过 | **`PLAN_TRANSITIVE_PATCH`**：自动规划 `patch` 递增并标注触发源（如 `transitive:crates/plugin-abi`）；若变动发生在插件自有源码目录而非共享依赖，PR 预检提示/要求补充 changeset。 |
| 7 | 无 | **未变化**（强制核验重建时） | 与已发布载荷不同 | 通过 | **`BLOCK_REBUILD_NOISE`**：归类为构建不确定性/Runner 漂移噪声，**严禁当作升版理由**；阻断并输出逐文件 diff 供排查可复现性。 |
| 8 | 任意 | 任意 | 同版本新产物与已发布载荷不同（在发布执行期） | 通过 | **`BLOCK_IMMUTABILITY_VIOLATION`**：同版本不可变性门禁触发，**硬阻断**，绝不覆写。 |
| 9 | 任意 | 任意 | 任意 | 签名者 key_id 不匹配 / 非受信公钥 | **`BLOCK_SIGNER_MISMATCH`**：**硬阻断**，绝不借升版绕过或覆盖信任异常。 |
| 10 | 任意 | 任意 | 任意 | 已发布归档损坏 / 截断 / `CHECKSUMS.sha256` 或 `artifact_hashes` 校验失败 | **`BLOCK_CORRUPTED_BASELINE`**：**硬阻断**，必须人工审计事故原因，绝不静默跳过或自动升版。 |

---

## 5. 唯一版本分配归属与目标架构

### 5.1 架构总览：权责彻底分离

```mermaid
flowchart LR
    subgraph DevPR["阶段 A: 并行开发 PR (无签名密钥 / 只读权限)"]
        P1["PR #A: 修改 plugin-abi + .changesets/pr-a.json"]
        P2["PR #B: 修改 agent-runtime + .changesets/pr-b.json"]
        Pre["只读预检: 依赖图 + 载荷比对 + 预估报告 (不抢正式版本)"]
        P1 --> Pre
        P2 --> Pre
    end

    Pre -->|"独立合并至 main (零版本文件冲突)"| Main["main 分支 (清单维持上一已发布版本)"]

    subgraph ReleasePR["阶段 B: 统一 Release PR 规划 (唯一版本分配者 / 无签名密钥)"]
        Plan["Release Planner: 校验受信已发布真值 + 聚合 changesets + 双层变更检测"]
        Tx["事务式同步: manifests + backend/Cargo.toml + ui/package.json + Cargo.lock + 依赖约束 + market/release-plan.json + 归档 changesets"]
        RPR["唯一 Release PR: release/plugins/plan-xxx -> main (无强推, 绑定 base_source_sha)"]
        Main --> Plan --> Tx --> RPR
    end

    RPR -->|"CI 复核 plan 未过期 + 人工/协调审批合并"| MainRel["main 发布提交"]

    subgraph PublishSM["阶段 C: 串行可恢复发布状态机 (既有可信签名路径 / 零权限扩充)"]
        Gate["全量预检: 仅构变更项 + 复用未变项 + 全量验签与 --same-payload-as"]
        Rel["仅发布新增/未完成项至 GitHub Releases (幂等续跑, 不覆写)"]
        Idx["index-gen --sign-key + check-market-publication verify + Pages 部署"]
        MainRel --> Gate --> Rel --> Idx
    end
```

### 5.2 唯一版本分配归属规则

1. **谁能改正式版本号**：**唯有统一 Release PR**（以及经协调者特批的紧急 break-glass 热修，需显式标记）允许修改以下文件的正式版本号：
   - `plugins/agistack.*/agistack-plugin.toml` 的 `version`
   - `plugins/agistack.*/backend/Cargo.toml` 的 `[package].version`
   - `plugins/agistack.*/ui/package.json` 的 `version`
   - `Cargo.lock` 中对应第一方插件包的版本段
   - `market/release-state.json` 与 `market/release-plan.json`
2. **开发 PR 做什么**：
   - 保持上述版本文件与 `origin/main` 完全一致（维持上一已发布版本）。
   - 在 `.changesets/<unique-id>.json` 中新增**独立文件**声明变更等级与摘要（因文件名按 PR/分支/时间唯一，并行 PR 之间 100% 零文件冲突）。
   - 若为**全新插件**（尚未出现在 `market/release-state.json` 与 GitHub Releases 中），开发 PR 可在其新建的 `agistack-plugin.toml` 中设置初始候选版本（如 `0.1.0` 或 `0.1.0-alpha.1`），并在 changeset 中标记 `"initial": true`，由 Release PR 校验未占用后正式分配并纳入已发布基线。为避免未首次发布的新插件在开发窗口期内导致在线校验失败，Stage 4B 切换时同步更新 `scripts/check-market-publication.mjs`（`officialPlugins`）以及 `tests/e2e/plugin_online_packages.mjs`、`tests/e2e/plugin_online.mjs`、`tests/e2e/lib/public_upgrade_catalog.mjs`：在线发布校验仅断言已登记在 `market/release-state.json` 中的已发布插件集合，而 PR 期源码严格检查与离线签名包测试仍覆盖新插件。
3. **契约子包版本归属**：
   - `plugins/*/contracts/Cargo.toml` 与 `plugins/*/contracts/package.json` 归属**契约 API 版本**（当前 workspace 统一 `0.2.0`），不随插件常规 patch 发布联动滚动，避免无谓污染消费方依赖；历史遗留的 `cloud-edge/contracts/package.json`（`0.2.10`）与 `cloud-sandbox/contracts/package.json`（`0.2.1`）在迁移后保持稳定不回退、不强制同步。

### 5.3 Changeset、Release State 与 Release Plan 契约

#### 1) Changeset 文件格式（`.changesets/<id>.json`）

```json
{
  "schema_version": 1,
  "id": "20261223-process-worker-pilots",
  "summary": "Enable Schema 2.2 isolated process execution for observability and rightbar",
  "changes": [
    {
      "plugin_id": "agistack.observability",
      "bump": "minor",
      "prerelease_tag": null,
      "reason": "Adopt Schema 2.2 on_request process worker execution"
    },
    {
      "plugin_id": "agistack.rightbar",
      "bump": "minor",
      "prerelease_tag": null,
      "reason": "Adopt Schema 2.2 on_request process worker execution"
    }
  ]
}
```

- `bump` 枚举：`patch` | `minor` | `major` | `prerelease` | `graduate`（从 prerelease 毕业为稳定版）| `none`。
- 同一插件若在单次发布周期内积累了多份 changeset，取**最高优先级的稳定升级等级**（`major > minor > patch`），并自动合并所有摘要进入 Release Notes。

#### 2) 已发布基线账本（`market/release-state.json`）

记录每个已发布官方插件与精选插件的受审计基线（每次 Release PR 更新，发布前必须与在线/离线受信 GitHub Releases 与签名索引交叉核验，以受信外部真值为准）：

- `schema_version`: `1`
- `last_release_source_sha`: 上次成功规划/发布对应的源提交 SHA
- `trusted_publisher_key_id`: 预期官方发布者公钥 ID（`59bd41e38fbcfd96a988853575e5a3e8`）
- `packages[id]`:
  - `kind`: `"official"` | `"curated"`
  - `latest_stable_version`: 最新已发布稳定版（允许 `null` 如仅预发布）
  - `latest_prerelease_version`: 最新已发布预发布版（允许 `null`）
  - `source_sha`: 该版本发布时的源提交 SHA
  - `input_digest`: 可复现输入图 SHA-256（含各分层子摘要：own/wasm/mcp/ui/toolchain/lock）
  - `checksums_sha256`: 已发布 `.agipkg` 内 `CHECKSUMS.sha256` 的 SHA-256（剥离签名时间戳噪声）
  - `archive_sha256`: 已发布 `.agipkg` 外层归档 SHA-256
  - `signer_key_id`: 实际验签通过的发布者 key_id
  - `release_tag`: GitHub Release 标签 `<id>@<version>`

#### 3) 内容寻址的发布计划（`market/release-plan.json`）

由 Release PR 事务式写入，作为 Phase C 发布状态机的唯一输入。**严格遵循 `AGENTS.md` 的可执行校验原则**：计划的有效性由可执行的输入指纹、清单一致性和受信发布基线实时重算决定，绝不将 git SHA 作为跳过可执行校验的静态证据；`base_source_sha` 仅作为并发协调与重复规划去重的游标元数据：

- `schema_version`: `1`
- `plan_id`: 内容寻址的确定性标识（基于规范化计划内容摘要 `plan_sha256` 前缀）
- `base_source_sha`: 规划发起时的 `main` 提交 SHA（并发协调与幂等去重游标，非静态放行证据）
- `plan_sha256`: 规范化计划内容（仅包含插件动作、版本分配、输入指纹、消费 changeset 摘要，不含动态时间戳与 commit SHA）的 SHA-256
- `consumed_changesets`: 本次消费的 changeset 文件名与内容 SHA-256 列表
- `items[]`: 按 `plugin_id` 字典序排列，每项包含 `action`（`publish` | `reuse`）、`from_version`、`to_version`、`bump_source`（`changeset` | `transitive` | `initial` | `revert` | `none`）、`prerelease`（boolean）、`input_digest`、`expected_checksums_sha256`（可选，在本地/CI 预构建验证后填充）、`trigger_reasons[]`、`dependency_checks[]`。

#### 4) 多平台原生 MCP 变体（`agistack.browser` / `agistack.lsp`）与精选包冻结策略

- **多平台 MCP 变体（6 平台按需编排与防漏判约束）**：
  - 层 1 依赖图先精确判断 `agistack.browser`（`apps/browser-mcp`、`crates/adapters-browser`、`crates/core` 及 123 个锁项）或 `agistack.lsp`（`apps/lsp-mcp`、`crates/lsp`、`crates/core` 及 73 个锁项）的 `input_digest` 是否变化；**仅当 `input_digest` 未变化时**，方可直接判定 `REUSE_PUBLISHED` 并跳过全部 6 平台构建。
  - 若 `input_digest` 已变化：PR 只读预检与本机运行阶段可先编译当前宿主平台变体并与已发布 `program_variants[current_platform].sha256` 比对。若当前宿主字节已变化，可提前确认需升版；若当前宿主字节未变（例如改动仅位于 `crates/lsp/src/client.rs` 或 `crates/adapters-browser/src/facade_*.rs` 的 `#[cfg(unix)]` 分支而在 Windows 宿主验证），**绝不可**按单宿主结果提前判定为 `REUSE_NOOP_DIFF`，必须保持 `PENDING_MATRIX_VERIFY` 状态并标记其余 5 平台为 `platform_matrix_required`。
  - 在 Phase B（Release Planner 最终定稿 `market/release-plan.json` 之前），任何处于 `PENDING_MATRIX_VERIFY` 的 MCP 插件必须先触发按插件定向的 6 平台比对矩阵（仅编该受影响 MCP，不波及未变化项），将全部 6 项 `program_variants[target].sha256` 与已发布基线比对完毕后再决断：仅 6/6 全一致时方可收敛为 `REUSE_NOOP_DIFF`；任一平台存在真实载荷变化则纳入 `plan.publish` 分配版本并在 Phase C 完成签名发布。若运行环境离线或无 6 平台矩阵可用，则按 fail-safe 策略保持 `PENDING_MATRIX_VERIFY` / 保守纳入候选发布矩阵，严禁静默降级为复用。
- **内置精选包（`builtin_catalog.rs` / `export_curated.rs`）冻结策略**：
  - 已发布的 7 个精选归档（`2.0.0`、`2.0.1`、`9.0.0-alpha.1`）默认视为**冻结历史基线**，发布阶段直接复用既有已验签 GitHub Release，不再每轮重导重签。
  - 若某 PR 改动了 `builtin_catalog.rs`、`export_curated.rs`、`crates/plugins/src/execution/wasm_host.rs`（`plugin_driver`）、`crates/ptc-wasm` 或 `AGISTACK_PLUGIN_API_VERSION` 导致任一已发布精选版本规范化载荷变化，PR 只读预检立即报 `BLOCK_FROZEN_CURATED_DRIFT`；仅当存在显式精选包升级 changeset 且分配新版本（不再篡改旧 `2.0.0`/`2.0.1`）时方允许放行。

### 5.4 版本计算、幂等、Prerelease、回退与兼容性策略

1. **递增基准公式**：
   - 稳定轨道基准：`floor_stable(P) = max_semver(trusted_published_stable(P), source_manifest_stable(P))`。
   - 新稳定版严格大于 `floor_stable(P)`；若当前 `source_manifest_version(P)` 为预发布版（如 `0.4.0-rc.2`）且执行 `graduate`，目标版本为 `0.4.0`（前提是 `0.4.0` 未被发布）。
   - 若外部受信 Release 存在高于 `source_manifest` 的已发布版本（例如曾有经批准的热修），`floor_stable(P)` 自动抬升至外部已发布版本之上，并记录漂移告警，绝不回撞已存在版本。
2. **同一源提交幂等性**：
   - 输入 `(base_source_sha, changesets, trusted_published_index)` 相同 -> 产出的 `plan_sha256` 与每个插件的 `to_version` 完全一致。
   - 若 `base_source_sha` 的所有改动已发布（`CHECKSUMS.sha256` 匹配且无剩余 changeset），重复规划输出 `NO_CHANGES`，**绝不重复递增**。
3. **Prerelease / Stable 双轨规则**：
   - 合法预发布格式严格限定为 `X.Y.Z-(alpha|beta|rc).<N>`（`N >= 1`），与 [compat.rs](../crates/plugins/src/compat.rs#L64-L71) 的数值预发布排序完全一致。
   - 预发布包在 GitHub Releases 必须带 `--prerelease` 标志；`index.json` 仍以最高稳定版作为默认安装项，预发布版进入 `versions[]` 供显式 `<id>@<pre>` 安装；`find_seed_archive` 与 `OFFICIAL_PACKS` 自动跳过预发布版。
   - 当插件同时存在 `latest_stable = 0.3.13` 与 `latest_prerelease = 0.4.0-rc.1` 时：`main` 清单处于 `0.4.0-rc.1`（`checkVersions` 仅校验其出现在 `versions[]` 而不要求替换 `entry.version = 0.3.13`），后续预发布演进走 `0.4.0-rc.2 -> 0.4.0`；若在此期间确需对 `0.3.x` 线发稳定热修 `0.3.14`，须在独立维护分支（如 `release/0.3.x`）切出并通过显式轨道声明发布，双轨版本号永不碰撞。
4. **回退策略（Forward-Only 发布，显式运行期降级）**：
   - **绝不删除、覆写或重打已发布的 GitHub Release 标签/资产**。
   - **运行期紧急止血**：操作员/宿主使用既有 `allow_downgrade=true` 机制回切至历史已签名旧版本（`index.json` 保留全部已签名历史版本）。
   - **代码与市场回滚**：在 `main` 上合入标准 `git revert` PR 并附 `patch` changeset；Release Planner 识别回滚后载荷与最新已发布版（如 `0.3.14`）不同，单调递增分配 **`0.3.15`**。这保证 `checkVersions()` 恒定通过，且所有在线客户端无需手动降级即可自动升级到修复后的 `0.3.15`。
5. **版本与依赖兼容性约束**：
   - 每次规划自动检查：
     - `compatibility.host_api` 与当前 `AGISTACK_PLUGIN_API_VERSION` 匹配（`compat.rs` 规则）。
     - 若某插件 `schema_version` 升级（如 `2.1 -> 2.2`）或发生 `major` 升级，要求 changeset 至少声明 `minor` / `major` 并校验所有声明了 `dependencies[*].version_range` 的消费方插件是否仍然满足新版本；若破坏消费方范围，阻断计划直至事务内同步更新或调整等级。
     - 同步校验 `agistack-plugin.toml`、`backend/Cargo.toml`、`ui/package.json` 三层版本严格一致（并在 Stage 3 推进 `plugin pack` 或预检补齐该检查）。
   - **历史分页配额治理**：监控 GitHub Releases 总量（当前 266 / 1,000），在达到 700 条前提前预警；通过“未变包复用 + 批量合并 Release PR”大幅降低 Release 增速，并把 `market_index/sources.rs` 的分页扩展或分片索引列为后续独立容量项。

### 5.5 统一 Release PR 协调与串行可恢复发布状态机

```mermaid
stateDiagram-v2
    [*] --> IDLE
    IDLE --> PREFLIGHT: Release PR 合并至 main / 手动 resume
    PREFLIGHT --> FAILED_BLOCKED: 缺密钥 / plan_sha256 不匹配 / 清单不一致 / 受信基线损坏或签名者不匹配
    PREFLIGHT --> BUILD_PLANNED: 仅编译 plan.publish 中变更项 (MCP 按需编译)
    BUILD_PLANNED --> VERIFY_ALL: 本地签名 + 验签 + 全量 --same-payload-as 与复用项核验
    VERIFY_ALL --> FAILED_BLOCKED: 同版本内容冲突 / 签名异常 / 产物校验失败 (零外部写入)
    VERIFY_ALL --> PUBLISH_RELEASES: 全部预检通过 (进入外部写入阶段)
    PUBLISH_RELEASES --> PUBLISH_RELEASES: 逐项幂等发布 (已存在且同载荷则跳过, 瞬时网络错误重试)
    PUBLISH_RELEASES --> FAILED_RETRYABLE: 外部 API 故障或作业取消 (重跑同提交可安全续跑)
    PUBLISH_RELEASES --> INDEX_AND_VERIFY: index-gen --sign-key + check-market-publication verify
    INDEX_AND_VERIFY --> FAILED_RETRYABLE: 索引生成或网络超时
    INDEX_AND_VERIFY --> FAILED_BLOCKED: 索引验签或版本门禁失败
    INDEX_AND_VERIFY --> DEPLOY_PAGES: upload-pages-artifact + deploy-pages
    DEPLOY_PAGES --> COMPLETED: 输出不可变发布回执 (receipt.json)
    FAILED_RETRYABLE --> PREFLIGHT: 同一 Release 提交重跑 (幂等续跑)
    COMPLETED --> [*]
```

#### 关键并发、无强推与原子性保障

1. **无强推（Zero Force-Push）分支策略**：
   - 每次生成新 Release PR 时创建独立单调分支 `release/plugins/<short-base-sha>-<seq>`（常规 `git push`，绝不使用 `--force` / `--force-with-lease`）。
   - 若已存在旧的未合并 Release PR 且 `main` 新增了影响插件的提交或新 changeset：关闭旧 Release PR（附指向新 PR 的说明），基于最新 `main` 创建新 Release PR。
2. **并发计划重校验（独立的事务后校验模式 `verify-release-plan`，不重复分配版本）**：
   - Release PR 上的 `verify-release-plan` 明确与“分配新版本”的规划模式分离（避免对已写入目标版本且已归档 changeset 的 Release PR 树再次触发二次递增）：它在当前合并树（`merge(main, release-pr)`）与在线受信发布基线上执行**事务后可执行校验**：
     - 重新计算已提交 `market/release-plan.json` 的内容摘要，验证 `plan_sha256` 未被手工篡改；
     - 断言当前合并树中不再残留未消费的 `.changesets/*.json`（若并发合入的 `main` 提交新增了 changeset，直接返回 `STALE_PLAN_REPLAN_REQUIRED`）；
     - 逐插件重算剥离自身版本字段后的 `content_digest`，核对与 `release-plan.json` 中 `item.content_digest` 完全一致（若并发合入的 `main` 提交改动了任一插件源码、共享依赖或关联锁项，即刻返回 `STALE_PLAN_REPLAN_REQUIRED`；若 `main` 仅合入了与插件完全无关的文档提交，则可执行校验保持通过，不产生无意义的 SHA 误阻断）；
     - 核对当前 `agistack-plugin.toml`、`backend/Cargo.toml`、`ui/package.json`、`Cargo.lock` 与 `item.to_version` 严格一致，并重验 `host_api` 与跨插件 `dependencies[*].version_range` 约束；
     - 核对在线受信 GitHub Releases：对 `action = publish` 项确认线上已发布版本仍严格低于 `item.to_version`（且与 `item.from_version` 一致，或新插件尚未发布），对 `action = reuse` 项确认线上存在且签名受信完整；若线上出现计划外新版本 -> 返回 `PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED`，阻断合入并要求重算。
   - 当仓库后续经用户批准启用 GitHub Merge Queue 后，只需在同一工作流增加 `merge_group:` 触发器即可无缝适配入队复检，无需重构状态机。
3. **All-or-Nothing 预检门禁**：
   - `VERIFY_ALL` 阶段必须在**任何一次** `gh release create` 执行前完成全部变更包的编译、签名、验签、已有资产 `--same-payload-as` 检查以及全部复用包的受信核验。
   - 因此任何构建失败、不可变性冲突、签名者不匹配或基线损坏都在零外部副作用前被拦截。
4. **安全续跑（Idempotent Resume）**：
   - 若作业在 `PUBLISH_RELEASES` 中途因取消或网络故障中断，重跑**同一 Release 提交**时：
     - 已上传的包触发“已存在 Release -> 下载 -> `--same-payload-as` 核对一致 -> `IDEMPOTENT_ALREADY_PUBLISHED` 跳过”；
     - 未上传的包继续完成创建；
     - 随后生成并签名 `site/index.json` 并部署 Pages。
   - 全程不递增版本号、不覆写既有资产、不删除 Release。

---

## 6. 方案对比与选型结论

| 维度 | 方案 A：继续由开发 PR 手工改版本 + 补充 PR 检查 | 方案 B：引入外部 Changesets/Release-Please 全托管工具 | **方案 C（推荐）：仓库原生轻量 Changeset + 双层检测 Planner + 统一 Release PR 与串行状态机** |
| :--- | :--- | :--- | :--- |
| 消除并行 PR 抢版本 | **否**（`#254`/`#256` 合并顺序仍必然碰撞） | 部分解决（标准 npm/Cargo 工具无法理解 `.agipkg`、`wasm32` 子图、6 平台 MCP 与 `builtin_catalog`） | **是**（开发 PR 零版本改动，唯一 Release PR 串行分配） |
| 共享依赖/锁文件精准识别 | 弱（易漏判或过度全量递增） | 差（不感知 `--no-default-features --target wasm32-unknown-unknown` 与 Rollup external 规则） | **强**（直接基于 `cargo tree`/`Cargo.lock`/打包输入闭包 + `CHECKSUMS.sha256` 二层校验） |
| 未变包复用与防噪声 | 无 | 无 | **原生支持**（输入指纹门禁 + 复用既有已验证资产 + 噪声/异常显式分类阻断） |
| 权限与安全模型 | 维持现状但主线频繁损坏 | 往往要求第三方 App/PAT 或改写发布链 | **零新增密钥/权限**（PR 与规划完全无密钥，复用既有受批准的签名发布路径） |
| 与现存工具链兼容 | 高 | 中（需引入额外生态与维护适配层） | **最高**（纯 Node ESM 零外部重依赖 + 直接复用 `agistack-host plugin` CLI 与 `node:test`） |

**推荐选型：方案 C**。它直接围绕 AGI Stack 独有的 `agipkg` 确定性归档、双层（`wasm32` / `ui` / 6 平台 `mcp` / `curated`）产物结构与零特权签名模型定制，无需放宽任何安全门禁或扩充 CI 凭据。

---

## 7. 兼容迁移路线、分阶段 PR 边界与协调约束

### 7.1 与在途 PR 的零重叠边界

| 在途任务 / PR | 涉及区域与占用版本 | 本治理任务的处理边界 |
| :--- | :--- | :--- |
| `#256` 紧急修复（原 Agent） | `main` `53cf498ea` 市场发布修复与受影响插件版本递增 | 不接手、不修改；所有修改现有工作流与版本文件的切换**必须等待 `#256/main` 修复绿灯及协调确认** |
| `#254`（`feat/opensky-pr-candidate`） | 候选 `agent-runtime@0.3.14` 等与新插件 `opensky` | 绝不占用其版本号或修改其分支/文件 |
| `#253`（`feat/bot-ds-upgrade`） | `agistack.bot@0.4.0` 与 bot 运行时/UI | 绝不修改其分支、文件或版本号 |
| `#260`（`apple_windows_signing`） | `desktop-release.yml` 与桌面签名脚本 | 绝不触碰桌面签名脚本与工作流 |
| `#261`（`docs/rfc-0002-cubesandbox-native-workspace`） | `docs/rfcs/README.md`、`0001`、`0002` | Stage 1 独立放置于 `docs/plugin-version-governance.md`，**零冲突** |

### 7.2 分阶段 PR 交付规划

| 阶段 | 独立 PR 范围（准确文件范围） | 前置门禁 | 权限与发布行为 |
| :--- | :--- | :--- | :--- |
| **Stage 1（本 PR）** | 新增 `docs/plugin-version-governance.md`（仅 1 个文档文件） | 无（基于 `origin/main` `53cf498ea`） | 纯文档；零代码、零工作流、零版本改动 |
| **Stage 2（独立只读规划模块）** | 新增 `scripts/plugin-governance/{inventory,dependency-graph,change-detector,version-planner,cli}.mjs` 及合成 fixtures 与 `node:test` 测试集 | Stage 1 评审通过；可与 `#256` 修复并行，**不改任何现有文件** | 只读分析 + 合成 fixtures + 本仓只读 dry-run 报告；零密钥、零写操作 |
| **Stage 3（Release PR 与串行状态机源码及离线测试）** | 新增 `scripts/plugin-governance/{release-pr,plan-validator,publish-state-machine,tx-sync}.mjs` 及离线 mock/临时仓库测试集；文档化 dry-run CLI 入口 | Stage 2 合入；仍**不改动**现有 `.github/workflows/plugin-*.yml` 与现存版本文件 | 仅在隔离临时 git 仓库与离线 mock 市场/Release 服务上验证 dry-run 与恢复逻辑；不触碰真实凭据、不触发真实发布 |
| **Stage 4A（合成防御验收与 Shadow 试运行）** | 补齐完整防御性验收套件（全部 10 类合成场景）；可选在**用户明确批准**后以只读 Shadow 作业接入 PR 报告（不阻断、不发布） | `#256/main` 修复完成、协调者确认 `#253/#254/#260` 窗口并明确批准工作流变更 | 只读 Shadow / Dry-Run，不改真实发布路径 |
| **Stage 4B（正式切换，须另行经用户批准）** | 1. 生成初始 `market/release-state.json` 基线（从当时绿色的已发布索引初始化）。<br>2. 切换 `plugin-market-index.yml` 消费 `market/release-plan.json`（仅发变更包、复用未变包、全量预检门禁），并更新 `scripts/check-market-publication.mjs` 与 `tests/e2e/plugin_online*.mjs` / `public_upgrade_catalog.mjs` 按 `market/release-state.json` 区分已发布插件与未首发的全新插件。<br>3. 收敛 `plugin-release.yml` 禁止绕过 `main` 抢发官方插件。<br>4. 启用非 Release PR 禁止手改正式版本的门禁检查；可选按用户决策启用 Merge Queue。 | **必须另行经用户明确批准**（涉及真实发布行为、审批/分支策略与正式部署切换） | 沿用既有 `PLUGIN_SIGNING_KEY_B64` / `MARKET_SIGNING_KEY_B64` 与既有权限，零权限扩充 |

### 7.3 兼容过渡期策略（处理已在途 PR）

在 Stage 4B 正式切换前，已在途的 `#253`、`#254` 等按旧流程手工写过版本的 PR 如何平滑过渡：

1. **优先合入窗口**：在 `#256` 紧急修复与 `#253`/`#254` 按协调顺序合入并完成一次绿色发布后，再初始化 `market/release-state.json` 并开启严格门禁，避免中途强迫在途大 PR 返工。
2. **若切换时仍有带手工版本号的旧分支**：PR 预检先运行 **Warn-Only（宽限期）** 提示将版本改动迁移为 `.changesets/*.json` 并还原版本文件，确认无未迁旧 PR 后再开启 Hard-Fail 门禁。

### 7.4 Stage 4B 正式切换运行手册与旧分支迁移步骤

Stage 4B 切换后，`market/release-state.json` 记录当前已签名发布的受审计基线，PR 与主线按以下闭环运行：

1. **普通开发 PR（零版本编辑）**：
   - 修改已有插件自有源码时，保持 `plugins/agistack.*/agistack-plugin.toml`、`backend/Cargo.toml`、`ui/package.json`、`Cargo.lock` 与 `origin/main` 一致，并新增独立 `.changesets/<unique-id>.json` 声明变更等级（`patch`/`minor`/`major`/`prerelease`/`graduate`）。
   - `CI` 的 `pr-gate --pr-merge` 自动校验 changeset 合法性、禁止对已发布插件手工改版本、要求直接插件源码改动声明 changeset，并执行契约连续性审计（无签名密钥、不发包）。
   - 已有手工预填版本号的旧分支迁移命令：
     ```bash
     git checkout origin/main -- plugins/<plugin-id>/agistack-plugin.toml plugins/<plugin-id>/backend/Cargo.toml plugins/<plugin-id>/ui/package.json Cargo.lock
     # 新增 .changesets/<unique-id>.json 后本地校验：
     node scripts/plugin-governance/cli.mjs pr-gate --base-ref origin/main
     ```
2. **统一 Release PR（唯一正式版本分配，计划与已发布状态严格分离）**：
   - 基于最新绿色 `main` 运行 `plan` 生成计划（在 bootstrap 无历史摘要基线上必须显式传入 `--base-ref <ref>`、`--changed-files <list>` 或 Layer-2 payload 校验，缺变更影响证据时 fail-closed 阻断 `BLOCK_MISSING_CHANGE_IMPACT_EVIDENCE`，避免共享依赖修改被静默复用）；随后执行 `apply-plan --plan <file> --write` 事务式同步清单、`Cargo.lock`、归档已消费 changeset，并**仅写入 `market/release-plan.json`**；在真实签名发布并部署上线前，**绝不预修改 `market/release-state.json`** 或清空既有真实 `archive_sha256`/历史回执。
   - `pr-gate --pr-merge` 与 `Plugin Market Index` 预检按 `HEAD^1:market/release-state.json` 及线上受信签名 `v2/index.json` + `.sig` 校验计划完整性、`content_digest`（在拼装生成 MCP 二进制前的干净检出树上）、版本一致性、计划/状态分离约束与 Client-First 门禁。
3. **主线串行发布、未变复用与发布后账本刷新 PR**：
   - 仅 `Plugin Market Index`（`main` 上）拥有官方插件发布归属；`plugin-release.yml` 硬拒绝绕过 `main` 抢发 `agistack.*` 官方插件。
   - `plugin-programs.yml` 与 `plugin-market-index.yml` 共用同一份校验 `v2/index.json` + `v2/index.json.sig` 与 GitHub Releases 的 `publish-dispatch`：`INDEX_ONLY_REUSE_PUBLISHED` / `PLAN_ALREADY_FULFILLED_INDEX_ONLY`（`publish_targets = []`，不重打包、不覆写既有 Release，同时允许在不可变 GitHub Release 资产完好时仅修复索引）；`EXECUTE_RELEASE_PLAN` 仅打包签名尚未完成上线的计划项，并通过 Phase 1 `--same-payload-as` 全量验签后再执行 Phase 2 写入与原子双索引 Pages 部署。
   - 发布上线后，通过独立**发布后账本刷新 PR**（仅更新 `market/release-state.json` 及可选移除已完成的 `market/release-plan.json`）执行 `init-release-state --v2-index ... --v2-sig ... --out market/release-state.json`：自动继承本次已完成计划中已发布包的 `content_digest`（不吞并发布后新合入开发 PR 的未发布源码改动），并原样保留未发布包的既有/空来源摘要与历史 `version_digests`；`pr-gate` 以 `ledger_refresh_pr` 路径校验已合入计划授权、未变包 `archive_sha256` 与历史来源摘要不可变，`Plugin Market Index` 预检则用真实 Ed25519 签名线上 `v2/index.json` 逐版本核对 `archive_sha256`/`version_digests`（含稳定版与预发布并存场景），未发布伪造摘要或错位版本均 fail-closed 阻断。
4. **仅 `in-host` 插件后端改动的 L1 判定与 Host/Desktop 交付追踪**：
   - `wasm_module` 插件打包进 `.agipkg` 的后端产物通过 `cargo build --lib --release --no-default-features --target wasm32-unknown-unknown` 编译。`scripts/plugin-governance/rust-wasm-reachability.mjs`、`rust-wasm-trust.mjs` 与 `rust-lexer.mjs` 在 `(baseRef, HEAD)` 双侧严格以 fail-closed 静态可达性分析识别仅归属 `#[cfg(...)] == false`（如 `#[cfg(feature = "in-host")]`）模块子树的 `.rs` 文件：任何语法/词法错误、未知 `cfg` 谓词、未知宏/属性/derive、`include!`、`#[path]` 越界或跨模块引用（如 `agistack.bot-acp/backend/src/policy.rs` 的 `#[path = "plugin/acp/cursor.rs"]`）、`build.rs`、孤立 `.rs` 文件、非 `.rs` 文件、局部导入或受信任命名空间遮蔽/重命名、或缺失 `baseRef` 均保守回退为全量 `backend/**` 影响，绝不放宽门禁或使用硬编码插件白名单。
   - **已核证 Host-Only 交付待办登记**：
     - **`#311` (`48affdaf4`) — Pre-dispatch local input `ToolRejected` classification**：修改 `crates/harness`、`crates/tools-builtin` 及 4 个插件后端的 6 个 `#[cfg(feature = "in-host")]` 专属文件（`agistack.memory-graph/backend/src/plugin.rs`、`agistack.orchestration/backend/src/{plugin,service}.rs`、`agistack.plan-todo/backend/src/{handlers,tools}.rs`、`agistack.tools-workspace/backend/src/plugin.rs`）。
     - **独立标准打包实证**：Ubuntu `24.04 x86_64` 只读核验 Run `51875587632`（attempt 1，Job `160382660263`，`rustc 1.100.1`，checkout `d4b77841d0ac21470ec7036a8338ca34606d0868`，且 `d4b77841..8b256cdc` 对上述 4 包输入零变更）独立重建 4 个插件并与现行线上签名发布逐字节比对，结果 **`4/4 MATCH`**：
       - `agistack.memory-graph@0.3.6`: `CHECKSUMS.sha256` = `896bea4e1a6d1ba9f68ebf4bfddfc5e04dcc13c0121d9eb9127f8d55d3e66e82`, `backend/plugin.wasm` = `170e7f2bd87d758f21a5e0e2313db279ee32e3d38175e14c757362ee292bdf0c`
       - `agistack.orchestration@0.3.8`: `CHECKSUMS.sha256` = `8a0c0ddc8116649e03c0f2500aa64feb4f48da8af5e94ee549a4be158b72868c`, `backend/plugin.wasm` = `5262f5ad9ddcf1e8f1b16cb9f831c8025185d6bf2a82c311a57725939fcc0fec`
       - `agistack.plan-todo@0.3.7`: `CHECKSUMS.sha256` = `769cfd1aeb9f755f6c482148182314df432a6c7bd92ef8196bf99eff71b8d477`, `backend/plugin.wasm` = `fb07e5b62bdfb9e82080f312e7f28cf1688e44fc87a2816176e328d610961646`
       - `agistack.tools-workspace@0.3.5`: `CHECKSUMS.sha256` = `9a64388b4f60fc20c82b57519ca100099001eccfc466bd8855105dd9015514d6`, `backend/plugin.wasm` = `ae6d1c17d2de746c31d4dedd70d29f8a6562b36777edd092b41aeda1ade6efbc`
     - **交付归属**：原市场意图文件 `.changesets/20261225-b1-tool-rejected-local-input.json`（SHA-256 `040eda33af29fedb1581314f613b9ca7fdd798a7f10fea1a13eeeb0625e05695`）据此退役，不触发 4 个市场 `.agipkg` 空升版；`#311` 变更随下一版 **Host / Desktop 发布**统一交付。

---

## 8. Stage 4 合成防御验收矩阵（规划）

Stage 2–4 将以离线合成夹具与临时 Git/Mock 市场环境逐项自动化验收以下场景，确保**正常协作冲突可预防**且**真实完整性/信任异常仍硬阻断**：

| 编号 | 合成场景 | 预期行为 | 类别 |
| :--- | :--- | :--- | :--- |
| **S1** | 两个并行 PR 同时修改同一插件（如 `agistack.agent-runtime`），各自提交独立 changeset、不改版本号 | 零合并冲突；统一 Release PR 合并两者 changeset，按最高等级仅递增一次（如 `0.3.13 -> 0.3.14` 或 `0.4.0`） | 正常碰撞预防 |
| **S2** | 共享依赖与平台变体变更（修改 `crates/plugin-abi` 有效逻辑 vs 仅改注释/测试；修改 `Cargo.lock` 仅影响 `apps/operator` vs 影响 `wasm32` 子图；修改 `crates/lsp` 平台专属 `#[cfg(unix)]` 分支且当前宿主载荷未变） | 有效共享改动精准识别受影响子集并自动规划 `patch`；注释/测试与无关锁改动在全变体核验一致后产出 `REUSE_NOOP_DIFF`（0 个插件递增）；非宿主平台专属改动保持 `PENDING_MATRIX_VERIFY` 不得误判为复用，完成 6 平台比对后准确纳入发布 | 精准影响半径 |
| **S3** | 无变化重试 / 同一 `source_sha` 重复运行规划器 | 幂等输出 `NO_CHANGES`（或完全一致的 `plan_sha256`），绝不产生二次版本递增 | 幂等性 |
| **S4** | 发布状态机在 `PUBLISH_RELEASES` 中途取消或遇瞬时网络重置（如 5 个包已发 2 个）后重跑同提交 | 已发 2 包通过 `--same-payload-as` 识别为 `IDEMPOTENT_ALREADY_PUBLISHED` 跳过；剩余 3 包补齐上传并完成签名索引更新 | 可恢复性 |
| **S5** | 同版本不同内容（模拟已有 `agistack.agent-runtime@0.3.13` 资产与新构建载荷不同） | 在 `VERIFY_ALL` 阶段硬阻断 `BLOCK_IMMUTABILITY_VIOLATION`，零外部 Release 创建、绝不覆写 | 真实异常阻断 |
| **S6** | 签名者不匹配 / 非受信公钥（已发布包或候选包由未知私钥签名） | 硬阻断 `BLOCK_SIGNER_MISMATCH`，**严禁**当作升版理由 | 真实异常阻断 |
| **S7** | 旧制品损坏/截断/被篡改（`CHECKSUMS.sha256` 或 `artifact_hashes` 校验失败） | 硬阻断 `BLOCK_CORRUPTED_BASELINE`，**严禁**跳过或借升版掩盖 | 真实异常阻断 |
| **S8** | 正常重建噪声（输入指纹零变化但人为注入构建时间戳/路径差异） | 诊断输出 `BLOCK_REBUILD_NOISE` 与逐文件差异，**严禁**自动触发版本升级 | 噪声隔离 |
| **S9** | 并发主线前进 / 外部已发布版本漂移导致旧 Release PR 过时 | `verify-release-plan` 返回 `STALE_PLAN_REPLAN_REQUIRED` / `PUBLISHED_VERSION_DRIFT_REPLAN_REQUIRED` 阻断合入，并无强推生成新计划分支 | 并发一致性 |
| **S10** | Prerelease 演进与毕业（`0.3.13 -> 0.4.0-rc.1 -> 0.4.0-rc.2 -> 0.4.0`）、回退前滚（revert `0.3.14` -> `0.3.15`）及跨插件 `version_range` 冲突 | 严格遵循 SemVer 排序与 `--prerelease` 标记；revert 走单调前滚；破坏消费方 `version_range` 时阻断计划 | 生命周期与兼容 |

---

## 9. 审计与验证边界说明

- **本阶段已实测核验**：
  - 仓库全部工作流（`plugin-market-index.yml`、`plugin-release.yml`、`plugin-programs.yml`、`plugin-online.yml`、`ci.yml`）、脚本（`check-market-publication.mjs`、`plugin-programs.mjs`、`plugin-seeds.mjs`、`plugin-local.mjs`、`plugin-workspace.mjs`、`check-toolchains.mjs`、`check-arch-constraints.mjs`）及 Rust 源码（`export_curated.rs`、`builtin_catalog.rs`、`plugin_cli.rs`、`project.rs`、`check.rs`、`toolchain.rs`、`agipkg/*`、`market_index/*`、`program.rs`、`compat.rs`、`first_boot.rs`、`market_packs*`、`install.rs`）。
  - 通过 `cargo tree --locked --no-default-features --target wasm32-unknown-unknown` 实测全部 22 个 `wasm_module` 插件与 2 个原生 MCP 程序的精准工作区及外部依赖闭包；通过解析全部 24 份 `agistack-plugin.toml` 与 18 份 `ui/package.json` 核验现存版本与漂移点。
  - 通过 GitHub CLI 实查 `s1366560/agi-stack` 全部 266 条历史 Releases、26 次 `Plugin Market Index` 历史失败日志（含 `#51275718691`、`#51011883310`、`#50796584231`、`#50706133448`、`#51031847045` 等）及主分支保护规则现状。
- **本阶段刻意未执行 / 留待后续阶段验证**：
  - Stage 1 为纯设计文档 PR，未实现或运行 Stage 2/3 的新脚本与合成测试，未改动任何现有工作流、Rust/TS 代码或插件清单，未触碰任何真实签名密钥或执行真实市场发布。
  - 真实 GitHub Pages 部署、真实 Ed25519 私钥签名与 Merge Queue 规则切换属于受审批生产变更，留待 Stage 4B 经用户另行批准后验证。
