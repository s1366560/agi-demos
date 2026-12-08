# AGI Stack

**AGI Stack** is a unified Rust agent runtime, persistent memory engine, and knowledge-graph control plane designed to run identically across **Cloud**, **Desktop**, **Headless CLI**, and **ACP** profiles from a single compiled binary (`agistack-host`).

## Highlights

- **Single Unified Rust Core**: One workspace covering domain logic, microkernel DI (`agistack-runtime`), native multi-provider streaming LLM adapters (`agistack-llm`: OpenAI, Anthropic, DeepSeek, Gemini, local Ollama, and custom OpenAI-compatible `base_url` endpoints with live model probing and local Vision image blob hydration), unified session harness (`agistack-harness`), full single-file SQLite durability (sessions, zero-copy forks, FTS5 search, local content-addressed blob attachments, runtime settings, plans, todos, deliverables, goals, workflows, and workflow run history) + greenfield 15-table PostgreSQL storage, QuickJS-NG WASM programmatic tool calling (`run_code`), OS-confined sandboxing (`bwrap` + Landlock LSM / Seatbelt with live `sandbox.allow_network` propagation), MCP, LSP, and Axum HTTP/WebSocket RPC.
- **Local-First Developer Workbench**: Automatic workspace project rules (`AGENTS.md`, `CLAUDE.md` symlink-deduped, `.agistack/rules/*.md`) injected statically at `seq 0` for KV-cache stability, Plan Mode (`Execute | Plan` read-only guard + plan approval), live Todo checklists, progressive `SKILL.md` discovery & zero-restart hot-reload, workspace Git diff review & single-file revert, structured deliverables (`present_deliverable`), strictly local content-addressed file/image attachments (`data_dir/blobs/<sha256>` + `LocalImageOffloadAuthority` + inline Vision lightbox), cross-session FTS5 search, session rename/delete/lineage & MD/JSONL export, embedded native PTY terminal over WebSocket, Git Worktrees, unified `agistack-execd` Local/Docker/SSH workspace mounts, and declarative multi-step Workflows (`agent_prompt`, `ptc_script`, `parallel`, `approval_gate`).
- **Portable Wasm32 Core**: `crates/core` and `crates/runtime` compile cleanly to `wasm32-unknown-unknown` with zero OS or async-runtime lock-in.
- **Zero Wire-Contract Drift**: All REST DTOs and the 3 canonical WebSocket frames (`session_event`, `stream_frame`, `projection`) are exported directly from Rust to `apps/web/src/generated/` via `ts-rs` and verified in CI.
- **Single Lightweight Frontend (`apps/web`) + Thin Electron Shell (`apps/desktop`)**: React 19 + Vite + Zustand SPA (~97 KB gzipped JS) with zero-dependency Markdown + code-copy rendering, local image lightbox, expandable tool cards, `@file` workspace autocomplete, `/slash` commands, and `Cmd/Ctrl+K` command palette — shared 1:1 between browser and desktop, backed by a `<300`-line Electron launcher communicating over loopback (`127.0.0.1:0`) with a one-shot CSPRNG `AGISTACK_IPC_SECRET`.
- **Agent-First Architecture**: Subjective routing (`AutoBroker`) and doom-loop supervision (`LlmSupervisor`) execute via structured tool calls with audit logging rather than hardcoded text heuristics.
- **Real Executable Verification**: 26 recorded end-to-end snapshot scenarios (`tests/snapshots`), 10,000-frame frontend streaming stress tests, and compiled latency + Linux `VmRSS` budget benchmarks (`tests/bench`).

## Quick Start

### Prerequisites

- Rust 1.85+ (with `rustfmt`, `clippy`, and `wasm32-unknown-unknown` target)
- Node.js 22+ and `pnpm`

### Local Development

```bash
# Install frontend workspace dependencies
make init

# Run a headless CLI turn (works offline with built-in local echo model, or set API keys)
make headless

# Start the unified HTTP + WebSocket host on http://127.0.0.1:8000
make dev

# In a second terminal, start the Vite frontend on http://localhost:3000
make dev-web

# Build and launch the native Electron desktop shell
make dev-desktop
```

### Cloud Deployment (Docker Compose)

```bash
cp .env.example .env
# Edit .env with your SECRET_KEY and LLM provider key
docker compose up --build
```

Services started: PostgreSQL 16, Redis 7, MinIO (`pgsty/minio`), and `agistack-host --profile cloud` serving both the API and static web console on port `8000`. Enable optional Neo4j graph backing with `docker compose --profile graph up`.

## Verification Commands

```bash
make lint        # rustfmt --check + strict clippy -D warnings + TS typecheck
make wasm        # Verify wasm32-unknown-unknown build for core and runtime
make test        # Full Rust workspace tests (auto-exports ts-rs contracts) + Web Vitest
make bench       # Real compiled 200-turn replay, projection fold, zero-copy fork, and RSS budgets
make ci          # Full CI gate including <500 KB gzipped JS bundle check
```

## Historical Archive

The pre-unification multi-runtime codebase (Python/FastAPI + Ray + dual frontends) is preserved immutably on branch `archive/legacy-main` and under the git tag `archive/pre-rust-unification`.
