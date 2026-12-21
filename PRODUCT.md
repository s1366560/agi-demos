# Product & UX Specification: AGI Stack

## Source of truth

- Status: Active
- Last refreshed: 2026-12-21
- Symlink note: `.impeccable.md` is a symlink to this file (`PRODUCT.md`) -- edit `PRODUCT.md` only.
- Split of authority:
  - `PRODUCT.md` (this file) is the authoritative specification for product goals, information architecture, navigation, URL routing, HITL/recovery interaction states, automation command semantics, voice/microcopy, and security/runtime constraints.
  - [DESIGN.md](DESIGN.md) is the companion authoritative specification for Quiet Studio v2 visual tokens (`apps/web/src/styles/tokens.css`), `Light | Dark | System` dual themes, component styling, and the 3-pane responsive grid (`apps/web/src/styles/v2-layout.css`).
- Active codebase references:
  - `DESIGN.md` and `AGENTS.md`
  - `apps/web/src/`, `apps/desktop/electron/`, and `packages/ui-primitives/`
  - `apps/host/src/`, `crates/runtime/src/`, and `plugins/agistack.*/`
- Precedence: Explicit product authority, security, Fail-Closed zero-privilege plugin boundaries, and runtime lifecycle invariants override mock or visual convenience.

## Brand

- Personality: calm mission control, precise, technically credible, restrained, and enterprise-ready.
- Trust signals: explicit scope, authority, revision, environment, evidence, provenance, and next action; secrets and external side effects are never implied or hidden.
- Avoid: chat-first consumer styling, gradients, decorative dashboards, emoji, fake activity, fabricated metrics, opaque success states, decorative pills, and panels without a user decision.

## Product goals

- Goals:
  - Make Work and Code two capability modes of one Task/Conversation/Run model.
  - Let a user identify status, execution location, required input, and latest evidence within three seconds.
  - Keep plans, permissions, changes, sources, checks, and artifacts reviewable next to the action they authorize.
  - Restore authoritative work after restart or disconnection without repeating side effects.
  - Govern Models, Skills, Plugins, Workspaces, and Agents from one searchable, versioned Settings workbench.
- Non-goals:
  - A full IDE, full Git GUI, or general-purpose browser replacement.
  - Exposing model hidden reasoning.
  - Independent Work and Code histories or navigation systems.
  - Treating more panels or metrics as product success.
- Success signals:
  - A completed Task has an authoritative Run state, reviewable evidence, at least one inspectable artifact or change, and an auditable human decision trail.
  - Users can finish primary flows by keyboard at the supported compact viewport.
  - Reconnect, approval, and delivery never rely on optimistic local inference.

## Personas and jobs

- Primary personas:
  - Knowledge worker or product owner producing sourced deliverables.
  - Software engineer working with repositories, environments, diffs, tests, and PRs.
  - Reviewer supervising several concurrent Agent tasks.
  - Enterprise administrator governing models, capabilities, permissions, and budgets.
- User jobs:
  - Create a Work or Code Task from a goal and approved context.
  - Preview and revise an Agent-authored plan before execution.
  - Supervise long-running work and handle the single current decision.
  - Inspect sources, tool activity, changes, checks, and immutable artifact versions.
  - Reattach, resume, retry, or fork recovery while preserving execution identity and audit history.
  - Configure and understand Provider, Skill, Plugin, Sandbox, and Agent relationships.
- Key contexts of use: long-running desktop sessions, compact laptop windows, several parallel tasks, intermittent network/runtime connectivity, edge-cloud hybrid execution, and enterprise tenant/project isolation.

## Information architecture

- **Primary 4-Group Navigation** (driven by `PluginUiViewDto.nav_group`, replacing any collapsed `"More views"` overflow bucket):
  - **Work**: Agent Chat + Project-scoped Workspace -> Session tree (with live per-session status badges `idle | running | awaiting_approval | failed` and pending approval count) + Bot workspaces.
  - **Automations**: Unified Automations & Runs center (`Schedules` across all 7 civil-time kinds, `Goals & Jobs`, `Workflows`, `Subagent Team`, `Remote Tasks`).
  - **Environment**: Devices & Sandboxes (`agistack.cloud-edge`, `agistack.cloud-sandbox`), Skills/Rules & MCP, Live Browser & CUA monitors.
  - **Insights**: Memory & Knowledge Graph, Observability & Traces.
  - **Pinned Footer**: `Plugins` (marketplace, installed lifecycle, permissions) and `Settings` (centered two-pane modal).
- **Synchronized URL Routes**:
  - `/chat/:sessionId` (session workbench, artifact review, recovery)
  - `/automations/:tab` (`schedules`, `goals`, `workflows`, `team`, `remote`)
  - `/environment/:tab` (`devices`, `skills`, `mcp`, `browser`, `cua`)
  - `/insights/:tab` (`memory`, `observability`)
  - `/plugins/:tab` (`installed`, `market`)
  - `/settings/:cat` (`general`, `models`, `agent-loop`, `workspace`, `network`, promoted plugin sections, `security`, `inspector`, `plugins`)
  - Plus Login / trusted-session recovery and global native `<dialog>` Command Palette (`Cmd/Ctrl+K`).
- **Persistent Status Header Bar (`48px` `.workspace-header`)**:
  - Always visible across workbench views with three semantic pills:
    1. **Connection Pill** (`Live` / `Reconnecting` / `Offline` / `Auth Expired`).
    2. **Execution Target Badge** (`Local Desktop` / `Cloud Remote` / `Device: <name>`).
    3. **Global Attention Queue Pill** (aggregating pending human approvals, plan reviews, workflow gates, bot requests, and background failures across all sessions with count and 1-click jump).
- **Content hierarchy**:
  - `Tenant -> Project -> Workspace -> Conversation -> Task/Run/Artifact` relationships remain explicit.
  - The left sidebar shows Workspaces and Conversations only for the current Project.
  - The center Thread owns intent, explanation, key events, grouped activity, HITL composer takeover, and Steering.
  - The Right Sidebar Canvas owns Files, Changes/Artifacts, Terminal/Sources, Preview, Plan, and Live Browser/CUA verification.
  - Settings owns tenant/project switching and all resource governance.

## Design principles

- Status before process: authoritative state, environment, and required action precede logs.
- Work surface before chat: the Conversation explains; the Canvas proves and delivers.
- One current decision: highlight one human gate in the active composer seat and queue all others in the Global Attention Queue.
- Environment never disappears: Code shows Local/Worktree/Cloud/Device target, branch, and working directory; Work shows project, privacy, and external-data scope.
- Explicit state over semantic inference: UI states derive from structured fields, not text matching.
- Progressive technical depth: default to outcome and evidence; reveal raw calls and identifiers on demand.
- Provider-first model governance: a Credential belongs to one Provider; model selection and workspace routing remain separate operations.
- Tradeoffs: dense desktop information is acceptable when hierarchy is clear; do not trade away identity, authority, or evidence merely to reduce visual density.

## Visual language

Exact token values and component styles are governed by [DESIGN.md](DESIGN.md) and `apps/web/src/styles/tokens.css`:

- **Dual Themes (`Light | Dark | System`)**: Pure neutral charcoal dark (`--bg-sidebar: #171717`, `--bg-canvas: #212121`) and warm alabaster light (`--bg-sidebar: #F7F7F8`, `--bg-canvas: #FFFFFF`), zero blue/navy tint, zero gradients, and persisted Electron startup window background.
- **Semantic Accents**: Achromatic primary CTA (`--accent`: `#FFFFFF` dark / `#111111` light); `--running-accent` / `--link-color` (`#93C5FD` / `#2563EB`) for active runs and links; `--success` emerald (`#10A37F` / `#059669`); `--warning` amber (`#F59E0B` / `#D97706`) for HITL approvals and attention; `--danger` red (`#EF4444` / `#DC2626`) for failures, destructive actions, and kill switches; `--violet` (`#A78BFA` / `#7C3AED`) for Knowledge Graph and Team write scopes.
- **Typography**: Three configurable font roles (`--font-size-text` 14px, `--font-size-code` 12.5px, `--font-size-terminal` 12.5px) with 100% `en` and `zh-CN` i18n dictionary coverage.
- **Layout, Shape & Iconography**: 3-column resizable grid (`260px` default left [`220-380px`], `>=400px` center, `42%` default right [`>=300px`]); `tokens.css` radii (`8px` / `12px` / `14px` cards / `20px` bubbles / `24px` pill composer), pills strictly reserved for status, mode, filters, and primary CTA; short reduced-motion-aware transitions; single Lucide outline icon family; zero emojis.

## Components

- Existing components to reuse:
  - `HostAppShell`, `ChatWorkbench`, `SettingsModal`, `UnifiedSettingsAssembler`, `PluginsPanel`, and `LlmModelsSettingsPanel`.
  - Shared primitives in `@agistack/ui-primitives` (`Button`, `Panel`, `ConfirmDialog`, `Card`, `Badge`, `Tabs`, `Select`, `EmptyState`, `StatusBanner`, `Toast` -- zero `window.confirm()`), tokens in `apps/web/src/styles/tokens.css`, generated DTOs (`@/generated/*`, `@agistack/*-contracts/generated/*`), Web API adapters, and authoritative Rust runtime stores.
- Core product surfaces:
  - **Global Attention Queue & Command Palette**: Persistent header queue plus native `<dialog>` Command Palette (`Cmd/Ctrl+K`) grounded in live data.
  - **HITL Composer Takeover**: Active session pending tool approvals and plan reviews replace the bottom `ComposerDock` seat with amber-edged cards supporting `Enter` (approve once), `Esc` (deny), IME-safe keyboard handling, and optional deny-reason input.
  - **Unified Automations & Runs Center**: Master/detail uses an explicit `Manual | Schedule | Event` Trigger union. Schedule owns all 7 civil-time kinds (`After | At | Every | Daily | Weekly | Cron | RRule`) with timezone, prompt, pause/resume, run-now, and execution history; Environment and Permission profile belong to the definition, not inferred run state. Create, edit, enable/pause, and Run now remain fail-closed unless the server returns the corresponding action capability, revision, and idempotent mutation contract.
  - Every automation mutation enters one `AutomationCommandService`. A Run now intent carries the authenticated Tenant/Project/actor scope, `expected_revision`, and `Idempotency-Key`; one caller-owned database transaction reserves a replayable receipt and writes the queued Run plus fenced `execute_run` operation. The Run ID is also the Agent `message_id`/runtime execution ID, so dispatch retries and terminal projection never correlate by job name, prompt text, or time. Receipt acceptance means queued, not successful. Capabilities remain false until a production worker, real Agent terminal lifecycle persistence, and idempotent terminal projection are all enabled and fault-injection verified.
  - **Models & Context**: Inline `ModelSelector` popover (`Provider / Model / AutoBroker`), `ContextMeter` with `/compact` and cache hit percentage, and Provider Overview/Connection/Models/Routing/Usage Settings tabs.
  - **Live Browser & CUA Canvas**: Right-sidebar `Browser Live` and `CUA Live` preview tabs with explicit `--danger` **Stop / Take Over** kill switch; CUA permissions governed inside Settings.
  - **Recovery & Fork**: Explicit recovery diagnosis with environment-specific Reattach, Resume, Retry, and `at_seq` Fork actions.
- Variants and states: loading, empty, read-only, dirty edit, saving, validation-only, externally probed, connected, attention, revision conflict, disabled, offline, and permission denied.
- Keep a single design system across browser and desktop by extending `apps/web/src/styles/tokens.css` and `@agistack/ui-primitives`.

## Accessibility

- Target standard: WCAG 2.2 AA in both Light and Dark themes.
- Keyboard/focus behavior: every primary flow, tree branch, Canvas tab, decision, plan edit, resource mutation, and modal action is reachable with a visible focus ring. Preserve documented `Cmd/Ctrl` shortcuts.
- Contrast/readability: status always includes text or accessible labels; Diff includes `+`/`-` and text, not only red/green.
- Screen-reader semantics: use landmark regions, real headings, tabs, native `<dialog>` modals, tree semantics where appropriate, and restrained `aria-live` only for phase/attention changes.
- Reduced motion and sensory considerations: honor `prefers-reduced-motion`; never rely on motion or color alone.

## Responsive behavior

- Supported breakpoints/devices: primary baseline `1440x1024`; production minimum `1280x800`; official compact/regression target `1100x800`; narrow/mobile overlay `<768px`.
- Layout adaptations (aligned with `apps/web/src/styles/v2-layout.css` and `apps/web/src/host/layout/columns.ts`):
  - `>= 1280`: Full 3-column workbench (`260px` default left [`220-380px`], `>=400px` center, docked right sidebar [`42%` default, `>=300px`]).
  - `1024-1279` (including `1100x800`): Compact left rail or auto-collapse left when right sidebar opens (`SIDEBAR_AUTO_COLLAPSE = 1024`), retaining mode, environment, status, and primary action with zero page-level horizontal overflow.
  - `< 1024`: Left sidebar auto-collapsed, yielding to the right sidebar on expansion.
  - `< 768`: Left sidebar renders as overlay drawer (`z-index: 71`); right sidebar and Settings promote to full-viewport overlays.
  - Settings modal: centered two-pane native `<dialog>`, `max-width: 980px`, `height: min(760px, calc(100vh - 48px))`, `212px` category rail (full-viewport `<768px`).
- Touch/hover differences: desktop keyboard/mouse is primary; hover supplements but never hides the only label or action.

## Interaction states

- Loading: render Shell and authoritative Header first; name the delayed surface, such as "Loading diff" or "Reconnecting terminal".
- Empty: explain the current job and offer one primary action; never fabricate activity counts.
- Error: show location, last successful checkpoint, side-effect status, and a specific recovery action; diagnostics are copyable and collapsed by default.
- Success: show the server-returned revision/receipt/result; do not infer success from a completed animation.
- Automations: read responses redact credential material and declare action capabilities. A missing durable scheduler/outbox, execution principal, or reconciliation state is a visible unavailable capability, never a client timer or a pre-written successful Run.
- Disabled: explain missing permission, unavailable environment, incomplete configuration, or stale revision next to the control.
- Offline/slow network: distinguish `Reconnecting`, `Disconnected`, `Failed`, `Reattach`, and `Fork` recovery. Retry is not a substitute for recovery semantics.

## Content voice

- Tone: concise, factual, calm, and action-oriented.
- Terminology: Task is the user goal; Conversation is the collaboration stream; Run is one authoritative execution; Workspace is a Project-scoped collaboration container; Artifact Version is immutable.
- Microcopy rules:
  - Use concrete verbs and objects: "Approve 6 file changes", "Deliver approved version", "Validate configuration".
  - Avoid "Continue", "Proceed", "Working", and unqualified "Thinking".
  - State who or what is waiting: "Needs your input", "Paused by you".
  - Preserve technical identifiers, paths, model names, authored content, and code across locales.
  - Local Provider validation with `probed: false` must never say connected or healthy.

## Implementation constraints

- Browser and Electron share the React 19, TypeScript, and Vite application in `apps/web`. It uses Zustand (with `useShallow` on object selectors), Lucide icons, CSS custom properties, `@agistack/ui-primitives`, and generated DTOs (`@/generated/*`, `@agistack/*-contracts/generated/*`) with direct imports.
- The Rust `agistack-host` serves the same Axum API across `cloud`, `desktop`, `headless`, and `acp` profiles. Desktop runs local `agistack-host --profile desktop` (thin Electron shell; Edge-Cloud hybrid stays decoupled via the `agistack.cloud-edge` plugin) with SQLite and `ApplicationCredentialVault`. Production cloud deployments use PostgreSQL, S3-compatible spill and attachment storage, and `agistack.cloud-sandbox` (CubeSandbox default with automatic circuit-breaker fallback to hardened Docker). Each bundled plugin owns its manifest and backend in `plugins/<plugin-id>/`, together with any public contracts and UI.
- Extend the existing `--bg-*`, `--text-*`, `--border-*`, and `--accent` tokens in `apps/web/src/styles/tokens.css` for new surfaces; keep gzipped production SPA JS strictly under 500 KB.
- Performance constraints: cold Shell p95 <= 3s; readable Task switch p95 <= 1s; reconnect state p95 <= 3s; large lists incrementally loaded or virtualized.
- macOS and Windows are primary desktop platforms; Linux is P1. Local and cloud API differences belong in `apps/web/src/services/` and the host's `PluginUiSdk` adapter.
- Security constraints: never persist plaintext session tokens, Provider credentials, or environment secrets; every tenant/project/resource/run mutation is scope-checked and revision-guarded; all plugins execute Fail-Closed under zero-privilege host boundaries.
- Architecture constraints (Agent First): subjective risk, routing, loop-health, or quality judgments come from structured Agent tool calls with audit logging. Deterministic UI and host code only presents structured decisions and protocol facts.
- Executable verification expectations:
  - Add pure model, API, Rust, and Vitest tests for every new authority or state transition.
  - Pass `make check-arch` (CSS token hygiene across `.css` and `.tsx`, `<=800` LoC/file, zero clippy exemptions, zero emojis, DTO parity), `make check-plugins`, `make check-export-ts`, `make lint`, `make wasm`, `make test`, and `make ci` (`< 500 KB` gzipped SPA JS).
  - Run automated Playwright responsive and UI verification at `1440x1024`, `1280x800`, `1100x800`, and `<768px`, plus `auditDocsAndSymlinks` (`T1-WEBDESK-06`, `T2-WEBDESK-05`, `T4-SCEN-06`).

## Open questions

- [x] Desktop uses `ApplicationCredentialVault` for local credentials. It stores AES-256-GCM ciphertext in SQLite and keeps a random per-installation key in a separate user-private file. The desktop platform team owns restart recovery and NFR-011.
- [x] Responsive viewport policy: `1280x800` is the 3-column production minimum; `1100x800` is an official compact/regression target supported cleanly via `SIDEBAR_AUTO_COLLAPSE = 1024` with zero horizontal overflow.
- [ ] Define the supported local Provider discovery/probe contract, including timeouts and network permission; owner: runtime; impact: Models Connection and discovery states.
- [ ] Define Cloud environment provisioning and remote terminal lifecycle; owner: platform; impact: Code environment selector and recovery.
- [ ] Define governed configuration version/audit event schemas shared by Skills, Plugins, Agents, and routing policies; owner: product/backend; impact: publish/edit histories.
- [ ] Complete packaged macOS and Windows assistive-technology validation; owner: QA; impact: final WCAG sign-off.
