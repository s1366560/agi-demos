# Copilot Instructions for AGI Stack

**AGI Stack** is a unified Rust Agent Runtime and Memory Cloud Platform. Single Rust workspace (`crates/*`, `apps/host`, `apps/execd`) + single React 19 SPA (`apps/web`) + thin Electron shell (`apps/desktop`).

See `AGENTS.md` for the full set of working principles and architectural invariants.

## Commands

### Development
```bash
make init          # Install JS dependencies for apps/web and apps/desktop
make build         # Build agistack-host, agistack-execd, apps/web, and apps/desktop
make dev           # Start agistack-host --profile cloud on 127.0.0.1:8000
make dev-web       # Start Vite dev server on :3000 (proxying :8000)
make dev-desktop   # Build Rust host + web bundle and launch thin Electron shell
make headless      # Run a headless CLI turn against local SQLite storage
```

### Verification
```bash
make lint          # cargo fmt --check, strict clippy -D warnings, and TS typecheck
make wasm          # Verify agistack-core and agistack-runtime on wasm32-unknown-unknown
make test          # Full Rust workspace tests (with ts-rs export) + Web Vitest
make bench         # Compiled latency and Linux VmRSS budget benchmarks
make ci            # Local platform checks, benchmarks and the Web bundle budget
make test-plugin-packages # Separate signed suites and offline Tools tests
```

Use the [CI maintenance guide](../docs/ci-performance.md) for job placement, build reuse, signing boundaries and performance comparisons.

## Architecture

- **Rust Core (`crates/*`)**: `core` + `runtime` (both `wasm32-unknown-unknown` clean), `llm`, `harness`, `storage-sqlite`, `storage-pg`, `storage-s3`, `storage-graph`, `sandbox-local`, `sandbox-docker`, `tools-builtin`, `mcp`, `lsp`, `ptc-wasm`, `vault-auth`, `schedule`, `api`, `adapters-{mem,browser,cua}`.
- **Binaries**: `apps/host` (`agistack-host --profile cloud|desktop|headless|acp`) and `apps/execd` (`agistack-execd` static MCP stdio sandbox daemon).
- **Frontend (`apps/web`)**: Single React 19 + Vite + Zustand SPA consuming `ts-rs` generated DTOs from `@/generated/*` and streaming over the 3 canonical WebSocket frames (`session_event`, `stream_frame`, `projection`).
- **Desktop Shell (`apps/desktop`)**: Thin Electron shell spawning `agistack-host --profile desktop --bind 127.0.0.1:0` with a one-shot CSPRNG `AGISTACK_IPC_SECRET` injected via `webRequest.onBeforeSendHeaders`.

## Key Conventions

- **Agent First**: Subjective routing (`AutoBroker`) and loop supervision (`LlmSupervisor`) must use structured tool calls with audit logging, never regex/keyword heuristics.
- **Zero Clippy Exemptions**: `cargo clippy --workspace --all-targets -- -D warnings` must pass without `-A clippy::await_holding_lock` or similar suppressions.
- **Desktop Security**: Store local credentials strictly in `ApplicationCredentialVault` (never add OS keychain / `keyring` dependencies).
- **API Keys**: Format `as_sk_` + 64 lowercase hex chars, stored as SHA-256 hash.
- **Zustand Selectors**: Always wrap object selectors in `useShallow` (`import { useShallow } from 'zustand/react/shallow'`) and avoid creating fresh `[]`/`{}` literals inside selectors.
- **Style**: No emojis in code, docs, or commit messages. Use Conventional Commit subjects (`feat(...)`, `fix(...)`, `refactor(...)`, `chore(...)`).
