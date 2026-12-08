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
make init          # Install JS dependencies for apps/web and apps/desktop
make build         # Build agistack-host, agistack-execd, apps/web, and apps/desktop
make dev           # Start agistack-host --profile cloud on 127.0.0.1:8000
make dev-web       # Start Vite dev server on :3000 (proxying :8000)
make dev-desktop   # Build Rust host + web bundle and launch thin Electron shell
make headless      # Run a headless CLI turn against local SQLite storage
make test          # Run full Rust workspace tests (including ts-rs export) + Web tests
make lint          # Run rustfmt --check, strict clippy -D warnings, and TS typecheck
make wasm          # Verify agistack-core and agistack-runtime on wasm32-unknown-unknown
make bench         # Run compiled latency and RSS benchmarks against hard budgets
make ci            # Run complete CI verification gate
```

## Architecture

One Rust core, four runtime profiles (`agistack-host --profile cloud|desktop|headless|acp`), one web SPA shared 1:1 across browser and desktop.

```
crates/
├── core/              # Pure wasm32-clean domain, SessionLog, LoopDriver, Compaction, ToolPipeline, Projections, TeamTaskBoard
├── runtime/           # Pure wasm32-clean Cordis-inspired microkernel (Context, Fiber, EffectStack, Waterfall, Volatile<T>, 12 Seams)
├── llm/               # Native async streaming OpenAI, Anthropic (prompt caching), DeepSeek, Gemini + Agent-First AutoBroker
├── harness/           # Unified HarnessRuntime, SessionActor, CompositeToolHost, LlmSupervisor, PresetCatalog, Goals/Jobs/Schedules
├── storage-sqlite/    # Single-file SQLite (zero-copy segment forks, FTS5, Spill, Memories, Vector cosine, petgraph GraphStore)
├── storage-pg/        # Clean 15-table PostgreSQL schema with composite (tenant_id, project_id, session_id) PK and fenced leases
├── storage-s3/        # S3 / MinIO blob and artifact storage adapter
├── storage-graph/     # Optional Neo4j external knowledge graph adapter
├── sandbox-local/     # OS-level confinement (Linux bwrap + Landlock LSM, macOS Seatbelt, process-group cleanup, env allowlist)
├── sandbox-docker/    # Hardened container sandbox (127.0.0.1 bind, cap_drop ALL, no-new-privileges, pids_limit)
├── tools-builtin/     # Zero-stub first-party tools (read/write/edit/list/glob/grep/patch/bash/worktree/web_fetch/memory/graph + Presenters)
├── mcp/               # Unified concurrent Rust MCP client (stdio, Streamable HTTP, WebSocket, OAuth Bearer, live list_changed resync)
├── lsp/               # Closed 4-operation stdio LSP host (goToDefinition, findReferences, goToImplementation, hover)
├── ptc-wasm/          # Wasmtime + QuickJS-NG WASM programmatic tool calling (`run_code`)
├── vault-auth/        # ApplicationCredentialVault (AES-256-GCM + Argon2id, zero OS keychain deps), HMAC sessions, RBAC, PKCE S256
├── schedule/          # All 7 civil-time schedule kinds (After, At, Every, Daily, Weekly, Cron, RRule) with DST-safe resolution
├── api/               # Axum 0.8 HTTP + multiplexed WebSocket RPC (3 canonical frames) + ts-rs automatic TS contract export
├── adapters-mem/      # In-memory test adapters
├── adapters-browser/  # Browser automation adapter
└── adapters-cua/      # Computer-use adapter

apps/
├── host/              # Single unified Rust binary: agistack-host --profile cloud|desktop|headless|acp
├── execd/             # Static Rust MCP stdio sandbox execution daemon: agistack-execd
├── web/               # Single React 19 + Vite + TypeScript + Zustand SPA (<100 KB gzipped JS)
└── desktop/           # Thin Electron shell (<300 LoC) spawning agistack-host on 127.0.0.1:0

profiles/              # Declarative YAML runtime profiles (cloud, desktop, headless) and agent presets (presets/builtins.yaml)
tests/
├── snapshots/         # Recorded end-to-end architectural snapshot integration tests
└── bench/             # Real compiled latency and Linux VmRSS budget benchmarks
```

## Non-Negotiable Architectural Invariants

1. **Wasm32 Portability**: `crates/core` and `crates/runtime` MUST compile cleanly on `wasm32-unknown-unknown` with zero `tokio` or `std::time` dependencies.
2. **Three Canonical Wire Frames**: WebSocket traffic between `crates/api` and `apps/web` uses strictly `session_event`, `stream_frame`, and `projection` (plus terminal `error`), all strictly exported via `ts-rs` to `apps/web/src/generated/`.
3. **Compaction Safety**: Stage-2 compaction (`select_balanced_compaction_span`) MUST preserve leading `SystemMessage` (`nodes[0]`) and use realistic image token metering (`>= 1200` tokens) plus `AnchoredTokenMeter`.
4. **Tool Pipeline & Recovery**: Every guard denial, cancellation, or error runs through `ToolPresenter` and `post_policies`; aborted or crashed turns synthesize error `ToolResult` entries via `recover_orphaned_tool_calls`; `SupervisorPort::review` always receives real bounded `TranscriptEntry` slices.
5. **Desktop Security**: Local credentials stay exclusively in `ApplicationCredentialVault` (never add OS keychain / `keyring` / Secret Service dependencies). `apps/desktop` spawns `agistack-host --profile desktop --bind 127.0.0.1:0` with a one-shot CSPRNG `AGISTACK_IPC_SECRET` injected strictly via `webRequest.onBeforeSendHeaders`, with `contextIsolation: true`, `nodeIntegration: false`, and `sandbox: true`.
6. **Zero Clippy Exemptions**: `cargo clippy --workspace --all-targets -- -D warnings` MUST pass cleanly with zero `-A clippy::await_holding_lock` or similar suppressions.

## Frontend Rules (`apps/web`)

- Always consume generated DTOs from `@/generated/*` (`make export-ts` regenerates them from Rust); never hand-duplicate wire interfaces.
- Always wrap Zustand object selectors in `useShallow` (`import { useShallow } from 'zustand/react/shallow'`) to prevent infinite render loops.
- Prefer direct imports over barrel re-exports, and use `import type` for type-only imports.
- Keep gzipped production JS bundle under 500 KB (`make ci` enforces this).
