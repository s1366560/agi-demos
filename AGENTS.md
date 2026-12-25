# AGENTS.md

Guidance for AI coding assistants working in this repository.

**AGI Stack** -- Unified Rust Agent Runtime and Memory Cloud Platform. Single Rust workspace + single React 19 SPA (`apps/web`) + thin Electron shell (`apps/desktop`).

> `CLAUDE.md` and `GEMINI.md` are symlinks to this file -- edit here only.

## Working Principles

- **Plan before execute** for non-trivial changes; delegate to specialized agents when useful.
- **TDD and Executable Verification**: write and run unit, integration, recorded snapshot, and compiled benchmark tests alongside code. Do not create or require parity manifests, route inventories, judgment ledgers, source/revision evidence binding, or manual promotion gates.
- **Disk discipline**: inspect `df -h .` and `make disk-usage` before large builds. Default dev/test profiles use reduced debug info (`debug = 1`, `incremental = false`). Never reclaim space by deleting `.cache`, database files, Docker volumes, or unrelated files.
- **Security first**: never paste or commit secrets (API keys, tokens, JWTs, passwords). Redact logs and settings payloads.
- **Code style**: no emojis in code, docs, or commit messages. Prefer immutability and small focused files (200-400 lines typical, 800 max). Commit subjects MUST use Conventional Commit syntax with an optional scope (e.g. `feat(harness): add live steer inbox`, `fix(sandbox): enforce landlock read-only root`).
- **Agent First (top-level architectural rule)**: every subjective decision point -- semantic understanding, intent inference, model routing (`AutoBroker`), loop health evaluation (`LlmSupervisor`), quality assessment, or ambiguity resolution -- MUST be made by an agent via a structured tool-call with audit logging. Deterministic rules are strictly reserved for structural, arithmetic, or protocol facts (allowlists, budget counters, FIFO queues, schema enforcement, timers, and circuit-breaker triggers whose verdict is still agent-judged).

## Quick Start

```bash
make init          # Install pnpm dependencies for the apps, SDKs and plugin packages
make build         # Build the Rust host, execd, browser and CUA MCP sidecars, web SPA and Electron shell
make dev           # Start agistack-host --profile cloud on 127.0.0.1:8000 with configured cloud storage
make dev-web       # Start Vite dev server on :3000 (proxying :8000)
make dev-desktop   # Build Rust host + web bundle and launch thin Electron shell
make headless      # Run a headless CLI turn against local SQLite storage
make test          # Check generated DTOs and run Rust, Web, plugin and QuickJS tests
make lint          # Run rustfmt --check, strict clippy -D warnings, and TS typecheck
make wasm          # Build the wasm32 core, runtime, ABI and SDK, then test the guest in Node and Wasmtime
make bench         # Run compiled latency and RSS benchmarks against hard budgets
make ci            # Run local platform checks, benchmarks and the Web bundle budget
make test-plugin-packages # Run the separate signed suites and offline Tools tests
```

## GitHub Actions

Follow the [CI maintenance guide](docs/ci-performance.md) when changing workflows, Make targets or test suites.

- Place new checks in the existing job with the right dependencies. Keep independent benchmarks and offline Tools tests parallel. Preserve check names, failure propagation, test coverage and budgets.
- Reuse the same run's Host and MCP executables. Share only unsigned checkout packages within a job. Keep each publisher's keys, signatures and verification separate.
- Follow [docs/plugin-version-governance.md](docs/plugin-version-governance.md) (§5.2–5.5) for plugin releases: ordinary PRs MUST NOT manually bump formal versions (`agistack-plugin.toml`, `backend/Cargo.toml`, `ui/package.json`, `Cargo.lock`) for already-published plugins; declare change intent in `.changesets/<unique-id>.json` (brand-new unpublished plugins may set an initial version with `"initial": true`). Only the serialized Unified Release PR allocates formal versions via `market/release-plan.json` / `market/release-state.json` and publishes changed signed packages through `Plugin Market Index` on `main`, reusing unchanged verified releases.
- Compare PR wait time first and summed runner minutes second. Separate PRs with and without market checks, and inspect queue delays, cache hits and reruns before changing parallelism.

## Architecture

One Rust core, four runtime profiles (`agistack-host --profile cloud|desktop|headless|acp`), one web SPA shared 1:1 across browser and desktop.

Production cloud storage uses PostgreSQL and S3. The explicit single-node loopback development mode uses SQLite (`make dev DEV_HOST_ARGS="--data-dir .agistack-data"` with no PostgreSQL or S3 configuration). The `agistack-host plugin` CLI provides `init`, `check`, `dev`, `pack`, `keygen`, `sign`, `verify` and `index-gen`.

```
crates/
├── core/              # Pure wasm32-clean domain, SessionLog, LoopDriver, Compaction, ToolPipeline, Projections, TeamTaskBoard
├── runtime/           # Pure wasm32-clean Zero-Privilege Host microkernel (HostKernel, ScopedHostApi, HostEventBus, RouteRegistry, Security/RBAC, Schema v2 manifest)
├── plugin-abi/        # Shared manifests, scopes, event envelopes and guest transport types
├── plugin-sdk/        # Rust plugin API for native modules and wasm32 guests
├── plugin-sdk-macros/ # Rust plugin registration and guest exports
├── contracts/         # Shared platform, wire and session DTOs
├── workspace-policy/  # Workspace authorization, mounted roots and access checks
├── bot-bridge/        # Shared delegation, approval and recovery for both Bot transports
├── llm/               # Native async streaming OpenAI, Anthropic (prompt caching), DeepSeek, Gemini + Agent-First AutoBroker
├── harness/           # Unified HarnessRuntime, SessionActor, EventBusToolHost bridge, LlmSupervisor, PresetCatalog, Goals/Jobs/Schedules
├── storage-sqlite/    # Single-file SQLite (zero-copy segment forks, FTS5, Spill, Memories, Vector cosine, petgraph GraphStore)
├── storage-pg/        # PostgreSQL sessions scoped by tenant, project and session ID, with fenced leases
├── storage-s3/        # S3 / MinIO blob and artifact storage adapter
├── storage-graph/     # Optional Neo4j external knowledge graph adapter
├── sandbox-local/     # OS-level confinement (Linux bwrap + Landlock LSM, macOS Seatbelt, process-group cleanup, env allowlist)
├── sandbox-docker/    # Hardened container sandbox (127.0.0.1 bind, cap_drop ALL, no-new-privileges, pids_limit)
├── tools-builtin/     # Zero-stub first-party tools (read/write/edit/list/glob/grep/patch/bash/worktree/web_fetch/memory/graph + Presenters)
├── mcp/               # Unified concurrent Rust MCP client (stdio, Streamable HTTP, WebSocket, OAuth Bearer, live list_changed resync)
├── lsp/               # Closed 4-operation stdio LSP host (goToDefinition, findReferences, goToImplementation, hover)
├── ptc-wasm/          # Wasmtime guests, QuickJS-NG plugin execution and programmatic tool calling (`run_code`)
├── vault-auth/        # ApplicationCredentialVault (AES-256-GCM, per-installation key, record-key AAD), TenantUserStore, HMAC sessions, RBAC, PKCE S256
├── schedule/          # All 7 civil-time schedule kinds (After, At, Every, Daily, Weekly, Cron, RRule) with DST-safe resolution
├── plugins/           # Zero-Privilege PluginManager, Schema v2 and DSH import, .agipkg verification, runtime mounting, UI assembly, market and FIFO tasks
├── api/               # Pure 5-responsibility Host Axum 0.8 shell: /api/v1/p/{plugin_id}/* dynamic router, Auth/Tenants/RBAC/Events/UI-Assembly, 3-frame WS, ts-rs
├── adapters-mem/      # In-memory test adapters
├── adapters-browser/  # Browser automation adapter
└── adapters-cua/      # Computer-use adapter

apps/
├── host/              # Rust host bootloader, plugin CLI, native factory wiring and privileged system adapters
├── execd/             # Static Rust MCP stdio sandbox execution daemon: agistack-execd
├── browser-mcp/       # agistack-browser-mcp exposes browser automation over MCP stdio
├── cua-mcp/           # agistack-cua-mcp exposes desktop automation over MCP stdio
├── web/               # React host shell, PluginUiSdk adapters, UI assembly and service injection
└── desktop/           # Electron shell spawning agistack-host on 127.0.0.1:0

plugins/<plugin-id>/   # First-party plugin sources grouped by manifest ID
├── backend/           # Plugin implementation
├── contracts/         # Plugin-owned Rust DTOs and generated TypeScript
├── ui/                # Independent frontend package
└── tests/             # Cross-layer plugin tests

packages/              # TypeScript plugin SDKs, shared contracts, UI primitives, bundler and testkit

schemas/               # Canonical JSON Schema Draft 2020-12 contracts (`agistack-plugin.schema.json`)
profiles/              # Declarative YAML runtime profiles (cloud, desktop, headless) and agent presets (presets/builtins.yaml)
tests/
├── snapshots/         # Recorded end-to-end architectural snapshot integration tests (including zero-privilege plugin scenarios)
└── bench/             # Real compiled latency and Linux VmRSS budget benchmarks
```

## Non-Negotiable Architectural Invariants

1. **Wasm32 Portability**: `crates/core` and `crates/runtime` MUST compile cleanly on `wasm32-unknown-unknown` with zero `tokio` or `std::time` dependencies.
2. **Three Canonical Wire Frames**: WebSocket traffic between `crates/api` and `apps/web` uses strictly `session_event`, `stream_frame`, and `projection` (plus terminal `error`), all strictly exported via `ts-rs` to `packages/plugin-contracts/src/generated/` (Web alias `@/generated/*`).
3. **Compaction Safety**: Stage-2 compaction (`select_balanced_compaction_span`) MUST preserve leading `SystemMessage` (`nodes[0]`) and use realistic image token metering (`>= 1200` tokens) plus `AnchoredTokenMeter`.
4. **Tool Pipeline & Recovery**: Every guard denial, cancellation, or error runs through `ToolPresenter` and `post_policies`; aborted or crashed turns synthesize error `ToolResult` entries via `recover_orphaned_tool_calls`; `SupervisorPort::review` always receives real bounded `TranscriptEntry` slices.
5. **Desktop Security**: Local credentials stay exclusively in `ApplicationCredentialVault` (never add OS keychain / `keyring` / Secret Service dependencies). `apps/desktop` spawns `agistack-host --profile desktop --bind 127.0.0.1:0` with a one-shot CSPRNG `AGISTACK_IPC_SECRET` injected strictly via `webRequest.onBeforeSendHeaders`, with `contextIsolation: true`, `nodeIntegration: false`, and `sandbox: true`.
6. **Zero Clippy Exemptions**: `cargo clippy --workspace --all-targets -- -D warnings` MUST pass cleanly with zero `-A clippy::await_holding_lock` or similar suppressions.
7. **Zero-Privilege Plugin Architecture**: No privileged or protected plugins exist. The Host owns strictly 5 platform responsibilities (plugin lifecycle, UI/settings assembly, event-driven inter-plugin communication, isolated `/api/v1/p/{plugin_id}/*` route & WS management, and security/permissions/users/tenants/events). Every plugin (packaged `native_module`, `wasm_js`, `mcp`, or `declarative`) declares a Schema v2 manifest, runs Fail-Closed behind `ScopedHostApi` / `PluginUiSdk`, and can be toggled, permission-scoped, or replaced at runtime subject only to dependency-graph integrity.

## Frontend Rules (`apps/web`)

- Always consume generated platform DTOs from `@/generated/*` in Web and plugin DTOs from their public `@agistack/<name>-contracts/generated/*` packages (`make export-ts` regenerates them from Rust); never hand-duplicate wire interfaces.
- Always wrap Zustand object selectors in `useShallow` (`import { useShallow } from 'zustand/react/shallow'`) to prevent infinite render loops.
- Prefer direct imports over barrel re-exports, and use `import type` for type-only imports.
- Keep gzipped production JS bundle under 500 KB (`make ci` enforces this).
