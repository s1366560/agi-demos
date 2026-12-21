# Design System: AGI Stack -- Quiet Studio v2 (Dual-Theme 3-Pane Mission Control)

Authoritative visual, token, component styling, and responsive grid specification for **AGI Stack** (`apps/web` + `apps/desktop` and all first-party plugin UIs). It pairs the calm editorial minimalism of a native desktop studio with a zero-privilege, three-column mission-control workbench supporting **Light**, **Dark**, and **System** modes plus full internationalization (`en`, `zh-CN`, and extensible plugin language packs).

> Companion specification: [PRODUCT.md](PRODUCT.md) (symlinked from `.impeccable.md`) is the authoritative source for product goals, information architecture, URL routing, HITL/recovery interaction states, automation semantics, and voice/microcopy rules.

## 1. Visual Theme & Atmosphere

- **Aesthetic Direction**: Quiet Studio Desktop v2 -- ultra-calm, pure neutral achromatic surfaces with generous breathing room, hairline structural dividers, borderless editorial assistant prose, soft rounded user bubbles, collapsible multi-tier agent trajectories, floating pill composer with unified `+` command menu, and a resizable docked right sidebar.
- **Dual-Theme Parity (`Light | Dark | System`)**:
  - **Dark Mode (`data-theme="dark"`)**: Pure neutral dark charcoal (`#171717` left/right sidebars, `#212121` center canvas, `#2F2F2F` floating composer pill, `#2C2C2E` user bubbles, `#141414` recessed code/diff/terminal wells). Zero blue/navy tint, zero neon glow, zero decorative gradients, zero emojis.
  - **Light Mode (`data-theme="light"`)**: Warm paper-alabaster clarity (`#F7F7F8` left/right sidebars, `#FFFFFF` center canvas, `#F1F1F3` floating composer pill, `#EDF3FE` user bubbles, `#F6F7F9` recessed code/diff wells, `#111111` high-contrast primary actions).
  - **System Sync & Electron Startup**: `data-theme-source` tracks `light | dark | system`; the Electron shell persists the resolved theme preference so native window `backgroundColor` matches on launch without light/dark flash.
- **Calm Default, Status Before Process**: Persistent connection, execution-target, and global attention status stays visible in the `48px` header bar without dashboard clutter. Chronological agent turns automatically fold completed intermediate work behind a single elapsed summary row while keeping Files, Changes, Terminal, Preview, Plan, and Live Browser/CUA one click away in the resizable Right Sidebar.
- **Zero Hardcoded Colors**: Every component stylesheet and `.tsx` inline style consumes semantic CSS custom properties from `apps/web/src/styles/tokens.css` exclusively (`--bg-*`, `--border-*`, `--text-*`, `--accent-*`, `--running-accent`, `--link-color`, `--success-*`, `--warning-*`, `--danger-*`, `--violet-*`, `--shadow-*`). Enforced by `make check-arch`.

## 2. Color Palette & Material Tokens

All values below mirror `apps/web/src/styles/tokens.css` (`:root, :root[data-theme='dark']` and `:root[data-theme='light']`).

### Primary Foundation (Dark / Light)
- **Sidebar Surface (`--bg-sidebar`)**: `#171717` (Dark) / `#F7F7F8` (Light) -- collapsible left mission-control sidebar, right sidebar rail, and diff file lists.
- **Main Canvas (`--bg-canvas`)**: `#212121` (Dark) / `#FFFFFF` (Light) -- center agent timeline reading track and borderless session header.
- **Card Surface (`--bg-surface`)**: `#1C1C1C` (Dark) / `#FBFBFC` (Light) -- grouped settings cards, inline process groups, and automation/environment panels.
- **Sub-Card Surface (`--bg-subcard`)**: `#242424` (Dark) / `#F4F4F5` (Light) -- nested rows, checklist items, worktree entries, and compact deliverables.
- **Elevated Pill (`--bg-elevated`)**: `#2F2F2F` (Dark) / `#F1F1F3` (Light) -- floating composer pill (`24px` radius) and active tab fills.
- **User Message Bubble (`--bg-user-bubble`)**: `#2C2C2E` (Dark) / `#EDF3FE` (Light) -- right-aligned user prompt bubbles (`20px` radius).
- **Elevated Modal / Popover (`--bg-elevated-card`)**: `#262626` (Dark) / `#FFFFFF` (Light) -- centered `980px` Settings modal, `680px` Miller directory browser, native `<dialog>` Command Palette, `+` popover, and HITL approval cards.
- **Control Surface (`--bg-control` / `--bg-control-hover`)**: `#2A2A2A` / `#343434` (Dark) and `#EFEFF1` / `#E5E5E8` (Light).
- **Input Surface (`--bg-input`)**: `#1A1A1A` (Dark) / `#FFFFFF` (Light).
- **Code & Diff Well (`--bg-terminal`)**: `#141414` (Dark) / `#F6F7F9` (Light) -- recessed monospace viewport for diffs, code preview, and raw payloads.
- **PTY Viewport (`--bg-pty` / `--text-pty`)**: `#111111` / `#D1FAE5` (Dark) and `#FAFAFB` / `#18181B` (Light).
- **Hover / Active Neutral (`--bg-hover` / `--bg-active`)**: `rgba(255,255,255, 0.06 / 0.09)` (Dark) and `rgba(0,0,0, 0.045 / 0.08)` (Light).
- **Structural Borders (`--border-hairline` / `--border-subtle` / `--border-control` / `--border-strong`)**: `rgba(255, 255, 255, 0.06)` / `rgba(255, 255, 255, 0.09)` / `rgba(255, 255, 255, 0.11)` / `rgba(255, 255, 255, 0.16)` (Dark); `rgba(0, 0, 0, 0.06)` / `rgba(0, 0, 0, 0.1)` / `rgba(0, 0, 0, 0.12)` / `rgba(0, 0, 0, 0.18)` (Light).
- **Focus Tokens (`--border-focus` / `--focus-ring` / `--focus-glow`)**: `rgba(255, 255, 255, 0.36)` / `rgba(255, 255, 255, 0.42)` / `rgba(255, 255, 255, 0.08)` (Dark); `rgba(0, 0, 0, 0.34)` / `rgba(17, 17, 17, 0.35)` / `rgba(0, 0, 0, 0.06)` (Light) -- color tokens consumed by `border-color: var(--border-focus)`, `outline: 2px solid var(--focus-ring)`, and `box-shadow: 0 0 0 2px var(--focus-glow)`.

### Accent & Interactive (Dark / Light)
- **Achromatic Primary CTA (`--accent` / `--accent-hover` / `--accent-ink`)**: `#FFFFFF` / `#E5E5E5` / `#0D0D0D` (Dark) and `#111111` / `#27272A` / `#FFFFFF` (Light).
- **Running & Link Accent (`--running-accent` / `--link-color`)**: `#93C5FD` (Dark) / `#2563EB` (Light) -- active execution indicators, active stream badges, and inline reference links.
- **Calm Emerald (`--success` / `--success-text` / `--success-soft`)**: `#10A37F` / `#34D399` / `rgba(16,163,127,0.15)` (Dark) and `#059669` / `#047857` / `rgba(5,150,105,0.10)` (Light) -- live connection status, macOS toggles, succeeded tools, and Git additions (`+`).
- **Scoped Violet (`--violet` / `--violet-soft`)**: `#A78BFA` / `rgba(167,139,250,0.13)` (Dark) and `#7C3AED` / `rgba(124,58,237,0.09)` (Light) -- Knowledge Graph entities, diff hunk headers (`@@`), and Team DAG write scopes.

### Typography Hierarchy (Dark / Light)
- **Primary Ink (`--text-primary`)**: `#ECECEC` (Dark) / `#171717` (Light).
- **Secondary Ink (`--text-secondary`)**: `#B4B4B4` (Dark) / `#52525B` (Light).
- **Muted Ink (`--text-muted`)**: `#8E8E8E` (Dark) / `#71717A` (Light).

### Functional States (Dark / Light)
- **Approval Amber (`--warning` / `--warning-text` / `--warning-soft`)**: `#F59E0B` / `#FBBF24` / `rgba(245,158,11,0.13)` (Dark) and `#D97706` / `#B45309` / `rgba(217,119,6,0.10)` (Light) -- Plan mode, Plan Review, Reconnecting status, and HITL Approval takeovers.
- **Hazard Red (`--danger` / `--danger-text` / `--danger-soft`)**: `#EF4444` / `#F87171` / `rgba(239,68,68,0.13)` (Dark) and `#DC2626` / `#B91C1C` / `rgba(220,38,38,0.09)` (Light) -- Offline/Auth Expired status, failed tools, Stop/Deny/Revert, Browser/CUA **Stop / Take Over** kill switches, and Git deletions (`-`).

### Shape, Radius & Pill Restraint
- **Scale**: `--radius-sm` (`8px`), `--radius-md` (`12px`), `--radius-lg` (`14px` cards), `--radius-xl` (`20px` user bubbles), `24px` floating pill composer, `--radius-pill` (`999px`).
- **Pill Restraint Rule**: Reserve pill geometry (`--radius-pill`) strictly for live status pills, mode/filter chips, and primary CTA buttons. Avoid decorative pill proliferation on metadata or passive tags.

## 3. Typography Rules & Roles

Three independent user-configurable font roles persisted across sessions:
- **UI & Editorial Sans (`--font-sans`, `--font-size-text` default `14px`, range `12-18px`)**: `-apple-system, BlinkMacSystemFont, 'SF Pro Text', 'Inter', 'PingFang SC', 'Microsoft YaHei', 'Segoe UI', Roboto, sans-serif`.
  - Welcome Heading: `28px / 36px`, weight `600`, letter-spacing `-0.025em`.
  - Session / Modal Title: `15px / 20px`, weight `600`, letter-spacing `-0.015em`.
  - Editorial Prose: `calc(var(--font-size-text) + 1px)` / `1.65`, weight `400`.
  - Controls & Sidebar Labels: `13px / 18px`, weight `500`.
  - Section Eyebrows: `11px / 14px`, weight `600`, uppercase, letter-spacing `0.05em`.
- **Code Mono (`--font-mono`, `--font-size-code` default `12.5px`, range `11-16px`)**: `'SFMono-Regular', 'JetBrains Mono', ui-monospace, Menlo, Consolas, monospace` with `tabular-nums`.
- **Terminal Mono (`--font-mono`, `--font-size-terminal` default `12.5px`, range `11-16px`)**: dedicated sizing for embedded PTY viewports.
- **Localization & Microcopy**: 100% `en` and `zh-CN` dictionary coverage across host shell and all first-party UI plugins (zero inline hardcoded strings). All labels follow [PRODUCT.md](PRODUCT.md) concrete verb-object microcopy rules.

## 4. Component Stylings

### Core Primitives (`@agistack/ui-primitives` + `tokens.css`)
- **Primary / Secondary / Ghost / Danger Buttons**: Crisp achromatic hierarchy (`--accent` primary pill, `--bg-control` secondary `10px` radius, transparent ghost, `--danger-soft` destructive).
- **macOS Toggle Switch (`.toggle-track`)**: `34px x 20px` pill track (`--bg-toggle-off` off, `--success` on) with a `16px` `#FFFFFF` circular thumb.
- **Cards (`.card`)**: `--bg-surface`, `1px solid var(--border-subtle)`, `14px` radius, `18px` padding.
- **Shared Surface Primitives**: `ConfirmDialog` (native `<dialog>`, zero `window.confirm()`), `Badge`, `Tabs`, `Select`, `EmptyState`, `StatusBanner`, and `Toast`.

### Domain Components
- **4-Group Left Navigation & Workspace/Session Sidebar (`260px` default, `220-380px` resizable)**:
  - Driven by `PluginUiViewDto.nav_group` with zero collapsed `"More views"` overflow bucket:
    - **Work**: Agent Chat + Project-scoped Workspace -> Session tree with live per-session status badges (`idle | running | awaiting_approval | failed` + pending approval count), Git branch badges, collapsible multi-folder tray, FTS5 + local hybrid search, and Bot workspaces.
    - **Automations**: Unified Automations & Runs center.
    - **Environment**: Devices & Sandboxes (`agistack.cloud-edge`, `agistack.cloud-sandbox`), Skills/Rules & MCP, Live Browser/CUA monitors.
    - **Insights**: Memory & Knowledge Graph, Observability & Traces.
  - **Pinned Footer**: `Plugins` and `Settings`. Synchronized with URL routes (`/chat/:sessionId`, `/automations/:tab`, `/environment/:tab`, `/insights/:tab`, `/plugins/:tab`, `/settings/:cat`).
- **Persistent Status Header Bar (`48px` `.workspace-header`)**:
  - View/session title on left; three semantic Quiet Studio v2 pills + rightbar and `Cmd/Ctrl+K` controls on right:
    1. **Connection Pill**: `Live` (`--success`), `Reconnecting` (`--warning`), `Offline` / `Auth Expired` (`--danger`).
    2. **Execution Target Badge**: `Local Desktop`, `Cloud Remote`, or `Device: <name>` with immediate environment visibility.
    3. **Global Attention Queue Pill**: Aggregates pending cross-session, workflow-gate, and bot approvals plus background failures with count and 1-click jump.
- **Chronological Agent Timeline (`max-width: 740px` centered)**:
  - **3-Tier Folding**: Whole-Turn summary row (`Completed in Xs ...`) -> Secondary Process Group (`Edited N files and ran commands`, capped `min(400px, 50vh)` scroll) -> Individual Thinking & Specialized Tool rows (Diff / Terminal / Read / Search / PTC) with one-click deep-links into the Right Sidebar.
  - **Searchable Hidden**: Folded subtrees use `hidden="until-found"` so browser find reveals hidden matches.
  - **Turn Navigator & Recovery**: Subtle vertical tick rail along the right gutter; failed turns always expose explicit `Resume` / `Retry` and accurate `Fork` at turn `seq`.
- **Floating Composer & HITL Composer Takeover (`max-width: 740px`)**:
  - Top dock: slim collapsible `TodoDock` progress bar.
  - Upward combobox popover for `+` (sectioned `ADD` and `COMMANDS`), `/` (commands + `SKILL.md` skills), and `@` (multi-folder workspace files with folder badges, interactive directory drill-down, and session mentions) while keeping keyboard focus inside the editor.
  - Bottom toolbar: `+` button, `Permission` tier pill, active `Plan` chip on left; inline `ModelSelector` popover (`Provider / Model / AutoBroker`) and dynamic `Send / Steer / Stop` CTA on right; quiet `ContextMeter` footer below with `/compact` trigger and cache hit percentage.
  - **HITL Composer Takeover**: Active session's pending tool approval or plan review cleanly replaces the bottom `ComposerDock` seat (`conversation.composer` chain slot) with an amber-edged confirmation card supporting `Enter` (approve once), `Esc` (deny), IME-safe keyboard handling, and optional deny-reason input.
- **Unified Automations & Runs Center**:
  - Single `Automations` workspace with Quiet Studio sub-tabs: `Schedules` (all 7 civil-time kinds `After | At | Every | Daily | Weekly | Cron | RRule` with timezone, prompt, pause/resume, run-now, history), `Goals & Jobs`, `Workflows` (server-persisted runs + cancel), `Subagent Team` (drill-down + cancel/retry), and `Remote Tasks` (live SSE).
- **Resizable Right Sidebar (`42%` default, `>=300px`, max 2 horizontal split panes)**:
  - Unified tab strip (`Files`, `Changes`, `Terminal`, `Preview`, `Plan`, `Browser Live`, `CUA Live`, `+` Guide) with inline split, fullscreen, and collapse chrome.
  - Supports multi-root folder sections in `Files`, per-folder Git diff badges and scoped revert in `Changes`, folder target selector in `Terminal`, and an explicit `--danger` **Stop / Take Over** kill switch in `Browser Live` and `CUA Live`.
- **Centered Two-Pane Settings Modal (`max-width: 980px`, `height: min(760px, calc(100vh - 48px))`)**:
  - Native `<dialog>` overlay (`apps/web/src/styles/v2-layout.css`), `18px` radius, `212px` category rail (`General`, `Models & Routing`, `Agent Loop`, `Workspaces & Sandbox`, `Network & Security Policy`, promoted plugin sections [`Cloud Edge`, `Cloud Sandbox`, `Computer Use`], `Security & RBAC`, `Inspector`, `Plugins`), scrollable grouped preference cards with `Light | Dark | System` visual cards, Language selector, Typography steppers, multi-folder Workspace management, and `Overridden` / `Reset` badges.
- **Native `<dialog>` Command Palette (`Cmd/Ctrl+K`)**:
  - Focus-trapped, localized modal indexing sessions, plugin views, settings categories, and commands with keyboard navigation and `scrollIntoView`.
- **Miller Workspace Directory Browser Modal (`680px x 500px`)**:
  - Environment tabs (`Local Folder | Git Worktree | Remote execd`), clickable Home breadcrumbs, click-to-edit path bar, `Add to list` multi-folder staging tray, `New Folder`, two-column Miller folder list with parent header + item count + `Mounted` badges, detected Git/Skills/Rules summary, and `Show hidden folders` toggle.

## 5. Layout Principles, Responsive Breakpoints & QA Gates

- **3-Column CSS Grid Shell**: `grid-template-columns: <left>px minmax(<centerMin>px, 1fr) minmax(0px, <rightMax>px)` with `8px` pointer-captured resize handles (`CENTER_MIN = 400`, `SIDEBAR_MIN = 220`, `SIDEBAR_MAX = 380`, `SIDEBAR_DEFAULT = 260`, `SIDEBAR_AUTO_COLLAPSE = 1024`, `SIDEBAR_DRAWER_BREAKPOINT = 768`, `RIGHTBAR_MIN = 300`, `RIGHTBAR_DEFAULT_RATIO = 0.42`, `RIGHTBAR_MAX_RATIO = 0.68`).
- **Viewport Breakpoints**:
  - `>= 1280px` (`1440x1024` primary baseline; `1280x800` production minimum): Full 3-column workbench (`260px` left + `>=400px` center + `300px..68%` right).
  - `1024px-1279px` (`1100x800` compact/regression target): Compact left rail or auto-collapse left when right sidebar opens, guaranteeing `>=400px` center and zero horizontal overflow.
  - `< 1024px`: Left sidebar auto-collapses (`SIDEBAR_AUTO_COLLAPSE = 1024`); manual expansion is transient and yields to the right sidebar.
  - `< 768px`: Left sidebar renders as overlay drawer (`z-index: 71`); right sidebar and Settings modal promote to full-viewport overlays (`100% x 100%`).
- **Accessibility & Automated QA Gates**:
  - WCAG 2.2 AA contrast in both Light and Dark themes; visible keyboard focus rings; `prefers-reduced-motion` honored; zero emojis.
  - Executable CI verification: `make check-arch` (CSS token hygiene across `.css` and `.tsx`, `<=800` LoC/file, zero emojis, DTO parity), `< 500 KB` gzipped production SPA JS budget (`make ci`), automated Playwright responsive checks (`1440x1024`, `1280x800`, `1100x800`, `<768px`), and `auditDocsAndSymlinks` (`T1-WEBDESK-06`, `T2-WEBDESK-05`, `T4-SCEN-06`).

## 6. Design System Notes for Stitch Generation

- **Project ID**: `7020733713911377583`
- **Reference Screens**:
  - `ac6d5c4342b64269b95e5fa7942b7146` -- 3-Pane Agent Workbench & Plus Menu (Dark, EN)
  - `f5bf83f0057a4eaf85561a7343b2cf25` -- 3-Pane Light Mode Workbench & Right Files/Terminal (Light, zh-CN)
  - `ead34c8016244f699cb9fe3d9484a965` -- Unified Settings Modal (Theme & i18n)
  - `406aeae038ec4965b33eb933be3ba10d` -- Workspace Miller Directory Browser & Switcher
