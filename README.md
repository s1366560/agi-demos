# AGI Stack

**AGI Stack** is a unified Rust agent runtime, persistent memory engine, and knowledge-graph control plane designed to run identically across **Cloud**, **Desktop**, **Headless CLI**, and **ACP** profiles from a single compiled binary (`agistack-host`).

## Highlights

- **Single Unified Rust Core**: One workspace covering domain logic, microkernel DI (`agistack-runtime`), native multi-provider streaming LLM adapters (`agistack-llm`: OpenAI, Anthropic, DeepSeek, Gemini, local Ollama, and custom OpenAI-compatible `base_url` endpoints with live model probing, local Vision image blob hydration, and offline `LocalHashEmbedder` + Ollama/OpenAI HTTP embeddings), unified session harness (`agistack-harness`), full single-file SQLite durability (sessions, zero-copy forks, FTS5 search, cosine vector index, `petgraph` knowledge graph, local content-addressed blob attachments, runtime settings, plans, todos, deliverables, goals, workflows, workflow runs, and Agent-First `audit_events` ledger) + greenfield 15-table PostgreSQL storage, QuickJS-NG WASM programmatic tool calling (`run_code`), dual-backend sandboxing (`local` OS confinement via `bwrap` + Landlock LSM / Seatbelt OR live-switchable hardened `docker` containers), MCP, automatic multi-language LSP detection (`rust-analyzer`, `typescript-language-server`, `pyright-langserver`, `gopls`), on-demand Browser Bridge & Desktop CUA adapters (default OFF for minimal idle RSS), streaming ACP (`--profile acp`), and Axum HTTP/WebSocket RPC.
- **Local-First Developer Workbench & Multi-Workspace Switching**: Live atomic multi-workspace switching (`POST /api/v1/p/agistack.dev-workspace/workspace/switch`) rebinding tools, Git diff/revert, worktrees, PTY terminals, skills, workflows, project rules (`AGENTS.md` / `CLAUDE.md` symlink-deduped / `.agistack/rules/*.md`), and LSP without restarting the host; Plan Mode (`Execute | Plan`), live Todo checklists, progressive `SKILL.md` discovery & zero-restart hot-reload, structured deliverables (`present_deliverable`), strictly local content-addressed attachments (`data_dir/blobs/<sha256>` + inline Vision lightbox), cross-session FTS5 search, session rename/delete/lineage & MD/JSONL export, embedded PTY terminal over WebSocket, Git Worktrees, unified `agistack-execd` Local/Docker/SSH mounts, and declarative multi-step Workflows (`agent_prompt`, `ptc_script`, `parallel`, `approval_gate`).
- **Full Streaming ACP IDE Integration (`--profile acp`)**: Concurrent NDJSON JSON-RPC 2.0 host (`initialize`, `session/new`, `session/load`, `session/set_mode`, streaming `session/prompt` emitting `agent_message_chunk` / `tool_call` / `tool_call_update` / `plan` / `approval_required`, live `session/cancel`, and `session/resolve_approval`) compatible with Zed, JetBrains, and VS Code ACP clients.
- **Agent-First Hybrid Memory, Distillation & Audit/Telemetry Observability**: Hybrid Vector + Keyword RRF recall (`memory_save`, `memory_search`, `graph_upsert`, `graph_query`), Agent-First session distillation (`POST /api/v1/p/agistack.memory-graph/distill/{session_id}` via structured tool calls), durable `audit_events` SQLite ledger across `AutoBroker`, `LlmSupervisor`, memory distillation, workspace switches, and dynamic capabilities, plus KV-cache hit-rate & token telemetry (`GET /api/v1/p/agistack.observability/summary`) rendered in the **Observability & Audit** tab.
- **Portable Wasm32 Core** covers `crates/core`, `crates/runtime`, `crates/plugin-abi` and the guest build of `crates/plugin-sdk`. All four compile for `wasm32-unknown-unknown`.
- **Wire contracts** come from Rust via `ts-rs`. CI checks repeatable exports of the REST DTOs and the three canonical WebSocket frames (`session_event`, `stream_frame`, `projection`). The Web alias `@/generated/*` resolves to `packages/plugin-contracts/src/generated/`. Import business DTOs from their plugin contract packages.
- **Web and desktop** share the React 19, Vite and Zustand SPA in `apps/web`. CI checks that all production JS stays below 512,000 bytes gzipped. The Electron shell in `apps/desktop` supplies a native folder picker, application menu and a loopback IPC connection with a one-shot secret.
- **Verification** includes recorded end-to-end scenarios, Web and plugin tests, streaming stress tests and compiled latency and Linux `VmRSS` benchmarks.

## Recovering interrupted work

Use [operation receipts and recovery](docs/recovery.md) to check delivery, review an uncertain tool result, or recover drafts after reconnecting. See the [fault tests and live verification](docs/recovery-acceptance.md) and the [Grok Bot client study](docs/grok-bot-error-handling.md).

## Personal Bots

Open **Bot** in the upper-right corner of the Web or desktop client to create personal Bots, set up a group coordinator and follow delegated tasks. The Bot runtime can operate with the Agent plugin disabled. See the [workspace and library guide](docs/bots.md), [reply and delegation protocol](docs/bot-coordination.md), [routines and reports](docs/bot-routines.md), [tool permissions](docs/bot-tools.md) and [Agent adapters](docs/bot-bridges.md). The [Grok Bot study](docs/bot-grok-observations.md) distinguishes desktop observations from client protocol analysis.

The [Bot architecture guide](docs/bot-architecture.md) covers reconnects, per-message receipts, file sharing and multi-Host scheduling. It includes a reproducible SQLite experiment and a [static analysis of Grok Bot’s desktop client](docs/bot-architecture/grok.md).

## Quick Start

### Prerequisites

- Rust 1.100.1 (pinned via `rust-toolchain.toml`, with `rustfmt`, `clippy`, and `wasm32-unknown-unknown` target)
- Node.js 26 LTS (26.15.1+, pinned via `.node-version`) and `pnpm` 12 (12.30.1+)

### Local Development

New profiles install the LLM router, Agent runtime and workspace tools.
Cloud and Desktop also install [Workspace panels](plugins/agistack.rightbar/).
Desktop includes the developer workspace for files and terminals. The
Deliverables and Plan plugins contribute additional tabs when enabled.
The host prefers signed packages
in `AGISTACK_SEED_PLUGINS_DIR` and checks the signed official market for missing
archives. Use `make plugin-seeds` to build a matching set from this checkout
and follow the printed commands for isolated development profiles.
`--skip-default-plugins` skips automatic installation. Explicit
`--plugin-package` arguments install only the requested missing packages.
Existing disabled packages stay disabled. See the
[installation guide](docs/plugin-cli.md) and
[implementation notes](docs/plugin-architecture-implementation.md).

```bash
# Install frontend workspace dependencies
make init

# Build and sign two temporary packages and run a local echo turn
make headless

# Start the unified HTTP + WebSocket host on http://127.0.0.1:8000
make dev

# In a second terminal, start the Vite frontend on http://localhost:3000
make dev-web

# Build and launch the native Electron desktop shell
make dev-desktop
```

`make dev` reads Cloud storage, authentication and model settings from the
checkout's optional `.env`. Exported variables take precedence. With no
PostgreSQL or S3 settings, it uses loopback SQLite in `.agistack-data`.
For an isolated SQLite run, use
`make dev DEV_HOST_ARGS="--data-dir .agistack-data/dev"` and unset exported
PostgreSQL and S3 settings. Explicit cloud storage errors stop startup.

If a trusted local proxy returns synthetic addresses in `198.18.0.0/15`,
run `make dev DEV_MARKET_FAKE_DNS=1` or set `DEV_MARKET_FAKE_DNS=1` in
`.env`. The launcher passes `--dev-market-fake-dns` only for loopback Cloud.
This process-only exception covers HTTPS requests from the plugin market to
`s1366560.github.io`, `github.com` and `release-assets.githubusercontent.com`.
Model, Web Fetch and MCP policies stay independent. Restart with
`make dev DEV_MARKET_FAKE_DNS=0` to disable the exception. Cloud defaults to
strict mode and the Host ignores the launcher variable when run directly.
See [scoped DNS settings and diagnostics](docs/plugin-market.md#cloud-通过可信代理访问市场).

On loopback, a missing or sample `SECRET_KEY` generates a temporary signing
key at each start. Sign in again after restarting, or configure a private
random `SECRET_KEY` with at least 32 non-whitespace characters. For an empty
identity store, set `AGISTACK_BOOTSTRAP_ADMIN_EMAIL` and
`AGISTACK_BOOTSTRAP_ADMIN_PASSWORD` before starting. Existing accounts are
preserved. Stop the running host with Ctrl+C before starting another on port
8000.

### Browser Bridge and LSP in desktop development

Install and enable MCP, Browser Bridge and LSP in the desktop plugin manager.
With the default bridge URL, `make dev-desktop` checks for a compatible bridge
on loopback port 9229. If none answers and Google Chrome is installed, the
development shell provides an authenticated loopback bridge on a random port.
The first browser operation starts sandboxed headless Chrome with a temporary
profile. Personal tabs and cookies stay separate. The profile lasts for the
connection. Custom plugin URLs take precedence. Set
`AGISTACK_DESKTOP_BROWSER_BRIDGE=0` to disable the built-in bridge.

LSP uses the active workspace and starts the language server on demand. For
Rust, run `rustup component add rust-analyzer`, check `rust-analyzer --version`
and open a workspace containing `Cargo.toml`. Initial indexing can take time.
A connected MCP process confirms tool discovery. Verify a symbol with
`goToDefinition` or `hover` to check the language server itself.

### Desktop Computer Use on macOS

On macOS 14 or later with Xcode, run `make plugin-local PLUGIN=agistack.cua`
and `make dev-desktop LOCAL_MARKET=1 CUA=1`. Install the package from the
local market. In Computer Use, check Accessibility and Screen Recording and
grant only the exact bundle IDs of running apps you want the agent to control.
Grants apply across sessions in the current Desktop profile until revoked.
The helper uses background accessibility operations and window-only capture.
See the [macOS test report and limitations](docs/computer-use-macos-report.md).
Run `make test-cua-macos` for isolated AppKit, MCP and Electron tests.
For a billed live run, set `ARK_API_KEY` in the environment and run
`make test-cua-vision`. An isolated Electron profile sends the synthetic
window images, task and tool history to Doubao Seed 2.1 Pro via Volcengine
Ark (up to 36 requests per run). Set `AGISTACK_CUA_ROUNDS` to 1, 2 or 3
(default 3). The live test is excluded from normal tests and CI.

`make test-cua-apps` exercises Chrome for Testing, Finder list view and TextEdit
using temporary data on macOS. Use an available Chrome for Testing installation
in the Playwright cache or set `AGISTACK_TEST_CHROME` to its executable. The
TextEdit test requires that TextEdit is closed before launch.
`make test-cua-deepseek` runs a billed cross-app order from Electron with
`DEEPSEEK_API_KEY` and `deepseek-flash` (up to 36 requests). It sends synthetic
Chrome screenshots and task/tool context to DeepSeek. A test-only window filter
excludes other windows, restricts actions and blocks Finder and TextEdit screenshots.
Use `AGISTACK_CUA_SCENARIO=quote make test-cua-deepseek` to compare two
approved vendor quotes against an ineligible offer in a separate billed session.
Both targets are opt-in.

### Model network security

Open **Settings → Models & Routing → Network security** to diagnose a blocked model endpoint. On a trusted synthetic DNS proxy, confirm the exact provider and HTTPS domain. Saved changes apply to the next Agent and Bot request without restarting the Host. See [model network settings, Cloud administration and verification](docs/model-network.md).

### Cloud Deployment (Docker Compose)

```bash
cp .env.example .env
# Edit .env with your SECRET_KEY and LLM provider key
docker compose up --build
```

Services started: PostgreSQL 16, Redis 7, MinIO (`pgsty/minio`), and `agistack-host --profile cloud` serving both the API and static web console on port `8000`. Enable optional Neo4j graph backing with `docker compose --profile graph up`.

See the [Cloud and Desktop guide](docs/cloud-edge.md) to connect a device,
choose a session target, verify remote tasks, and recover after a disconnect.

## Plugin development

See the [plugin workspace](plugins/README.md) for package discovery, dependency
boundaries, and DTO generation. The 24 first-party packages include 22 Wasm
modules and 2 MCP programs (Browser and LSP). The [upgrade guide](docs/plugin-upgrade/phase-5.md)
explains which changes require a new platform build and how to test a signed
upgrade and rollback with work in flight.
See the [migration plan](docs/plugin-upgrade/migration.md) for the rollout sequence,
the [original audit](docs/plugin-architecture-audit.md) for the first 21 packages
and the [architecture design](docs/plugin-architecture-design.md) for the earlier design.
The [developer CLI guide](docs/plugin-cli.md) walks through all five project
templates, reproducible builds, signing and local installation. Use the
[market guide](docs/plugin-market.md) to generate a static package index.

For a [local development market](docs/plugin-cli.md#通过本地插件市场安装), run
`make dev-desktop LOCAL_MARKET=1` or start `make dev LOCAL_MARKET=1` and
`make dev-web` in separate terminals. Run `make plugin-local PLUGIN=agistack.plan-todo`
after each edit. Refresh the local index in the market, then review and
install or reinstall the package. Each checkout has its own development key
and data directories.

## Verification Commands

```bash
make lint        # rustfmt --check + strict clippy -D warnings + TS typecheck
make wasm        # Build core, runtime, ABI and the guest, then run it in Node and Wasmtime
make test-quickjs # Build and install the TypeScript SDK example in a temporary profile
make test-plugin-cli # Build, sign and install out-of-tree sample plugins
make test-plugin-packages # Exercise signed packages on all four profiles
make test-plugin-clients # Exercise the built SPA with real Chrome and Electron
make test-plugin-delivery # Run standalone, CLI, package, native, client and soak tests
make test-plugin-history # Check historical signed releases from the public index
make test        # Full Rust workspace tests (auto-exports ts-rs contracts) + Web Vitest
make bench       # Real compiled 200-turn replay, projection fold, zero-copy fork, and RSS budgets
make ci          # Local platform checks, benchmarks and <500 KB gzipped JS bundle check
```

### GitHub Actions timing

See the [CI maintenance guide](docs/ci-performance.md) for test placement,
cache and signing boundaries, and how to measure queue delays. The signed
package suites run separately from `make ci` via `make test-plugin-packages`.

The Rust check requires both the workspace and release benchmark jobs. The
Tools check requires both `make test-plugin-tools-rust` and
`make test-plugin-tools-e2e`. Run `make test-plugin-tools` locally for both.
The signed suites download one host and its three sibling programs from the
same run. Set the Actions repository variable `CI_SHARE_PLUGIN_HOST` to
`false` to compare with building them in each suite. Unsigned plugin archives
are reused only in a fresh directory for each job. Each test publisher still
signs and verifies its own copy.

With an authenticated GitHub CLI, run `node scripts/ci-timings.mjs --limit 10`
from the checkout. Use `--since` and `--until` with UTC dates or timestamps
to compare rollout windows. The read-only report pairs successful PR checks
by head SHA and separates runs with and without market validation. It reports
P50 and P90 from the first job start to the last finish, start delays, per-job
durations and summed runner minutes before billing adjustments. A Cargo cache
miss can include a partial restore. Jobs without cache instrumentation report
`null`. Only the latest attempt is counted, so review reruns separately.

## Historical Archive

The pre-unification multi-runtime codebase (Python/FastAPI + Ray + dual frontends) is preserved immutably on branch `archive/legacy-main` and under the git tag `archive/pre-rust-unification`.
