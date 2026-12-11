# Design System: AGI Stack — Quiet Studio v2 (Dual-Theme 3-Pane Workbench)

Authoritative UI and visual design specification for **AGI Stack** (`apps/web` + `apps/desktop`), combining the calm editorial minimalism of a native desktop studio with a zero-privilege, three-column agent workbench supporting both **Dark** and **Light** modes plus full internationalization (`en`, `zh-CN`, and extensible plugin language packs).

## 1. Visual Theme & Atmosphere

- **Aesthetic Direction**: Quiet Studio Desktop v2 — ultra-calm, achromatic surfaces with generous breathing room, hairline structural dividers, borderless editorial assistant prose, soft rounded user bubbles, collapsible multi-tier agent trajectories, floating pill composer with unified `+` command menu, and a resizable docked right sidebar.
- **Dual-Theme Parity (`Light | Dark | System`)**:
  - **Dark Mode (`data-theme="dark"`)**: Pure neutral dark charcoal (`#171717` left/right sidebars, `#212121` center canvas, `#2F2F2F` floating composer and user bubbles, `#141414` recessed code/diff/terminal wells). Zero blue/navy tint, zero neon glow, zero decorative gradients, zero emojis.
  - **Light Mode (`data-theme="light"`)**: Warm paper-alabaster clarity (`#F7F7F8` left/right sidebars, `#FFFFFF` center canvas, `#F1F1F3` floating composer and user bubbles, `#F6F7F9` recessed code/diff wells, `#111111` high-contrast primary actions).
- **Calm Default, Progressive Depth**: Chronological agent turns automatically fold completed intermediate work behind a single elapsed summary row while keeping Files, Diff Review, Document Preview, and PTY Terminals one click away in the resizable Right Sidebar.
- **Zero Hardcoded Colors in Feature CSS**: Every component stylesheet consumes semantic CSS custom properties exclusively (`--bg-*`, `--border-*`, `--text-*`, `--accent-*`, `--success-*`, `--warning-*`, `--danger-*`, `--violet-*`, `--shadow-*`). Enforced by automated static token tests.

## 2. Color Palette & Material Tokens

### Primary Foundation (Dark / Light)
- **Sidebar Surface (`--bg-sidebar`)**: `#171717` (Dark) / `#F7F7F8` (Light) — collapsible left workspace sidebar, right sidebar rail, and diff file lists.
- **Main Canvas (`--bg-canvas`)**: `#212121` (Dark) / `#FFFFFF` (Light) — center agent timeline reading track and borderless session header.
- **Card Surface (`--bg-surface`)**: `#1C1C1C` (Dark) / `#FBFBFC` (Light) — grouped settings cards, inline process groups, and developer panel containers.
- **Sub-Card Surface (`--bg-subcard`)**: `#242424` (Dark) / `#F4F4F5` (Light) — nested rows, checklist items, worktree entries, and compact deliverables.
- **Elevated Pill (`--bg-elevated`)**: `#2F2F2F` (Dark) / `#F1F1F3` (Light) — floating composer pill (`24px` radius), right-aligned user message bubbles (`20px` radius), and active tab fills.
- **Elevated Modal / Popover (`--bg-elevated-card`)**: `#262626` (Dark) / `#FFFFFF` (Light) — centered `824px` Settings modal, `680px` Miller directory browser, `+` command popover, and HITL approval cards.
- **Control Surface (`--bg-control` / `--bg-control-hover`)**: `#2A2A2A` / `#343434` (Dark) and `#EFEFF1` / `#E5E5E8` (Light).
- **Input Surface (`--bg-input`)**: `#1A1A1A` (Dark) / `#FFFFFF` (Light).
- **Code & Diff Well (`--bg-terminal`)**: `#141414` (Dark) / `#F6F7F9` (Light) — recessed monospace viewport for diffs, code preview, and raw payloads.
- **PTY Viewport (`--bg-pty` / `--text-pty`)**: `#111111` / `#D1FAE5` (Dark) and `#FAFAFB` / `#18181B` (Light).
- **Hover / Active Neutral (`--bg-hover` / `--bg-active`)**: `rgba(255,255,255, 0.06 / 0.09)` (Dark) and `rgba(0,0,0, 0.045 / 0.08)` (Light).
- **Structural Borders (`--border-hairline` / `--border-subtle` / `--border-strong`)**: `rgba(255,255,255, 0.06 / 0.09 / 0.16)` (Dark) and `rgba(0,0,0, 0.06 / 0.10 / 0.18)` (Light).

### Accent & Interactive (Dark / Light)
- **Achromatic Primary CTA (`--accent` / `--accent-hover` / `--accent-ink`)**: `#FFFFFF` / `#E5E5E5` / `#0D0D0D` (Dark) and `#111111` / `#27272A` / `#FFFFFF` (Light).
- **Calm Emerald (`--success` / `--success-text` / `--success-soft`)**: `#10A37F` / `#34D399` / `rgba(16,163,127,0.15)` (Dark) and `#059669` / `#047857` / `rgba(5,150,105,0.10)` (Light) — live status, macOS toggles, succeeded tools, and Git additions (`+`).
- **Scoped Violet (`--violet` / `--violet-soft`)**: `#A78BFA` / `rgba(167,139,250,0.13)` (Dark) and `#7C3AED` / `rgba(124,58,237,0.09)` (Light) — Knowledge Graph entities, diff hunk headers (`@@`), and Team DAG write scopes.

### Typography Hierarchy (Dark / Light)
- **Primary Ink (`--text-primary`)**: `#ECECEC` (Dark) / `#171717` (Light).
- **Secondary Ink (`--text-secondary`)**: `#B4B4B4` (Dark) / `#52525B` (Light).
- **Muted Ink (`--text-muted`)**: `#8E8E8E` (Dark) / `#71717A` (Light).

### Functional States (Dark / Light)
- **Approval Amber (`--warning` / `--warning-text` / `--warning-soft`)**: `#F59E0B` / `#FBBF24` / `rgba(245,158,11,0.13)` (Dark) and `#D97706` / `#B45309` / `rgba(217,119,6,0.10)` (Light) — Plan mode, Plan Review, and HITL Approval takeovers.
- **Hazard Red (`--danger` / `--danger-text` / `--danger-soft`)**: `#EF4444` / `#F87171` / `rgba(239,68,68,0.13)` (Dark) and `#DC2626` / `#B91C1C` / `rgba(220,38,38,0.09)` (Light) — Offline status, failed tools, Stop/Deny/Revert, and Git deletions (`-`).

## 3. Typography Rules & Roles

Three independent user-configurable font roles persisted across sessions:
- **UI & Editorial Sans (`--font-sans`, `--font-size-text` default `14px`, range `12–18px`)**: `-apple-system, BlinkMacSystemFont, 'SF Pro Text', 'Inter', 'PingFang SC', 'Microsoft YaHei', 'Segoe UI', Roboto, sans-serif`.
  - Welcome Heading: `28px / 36px`, weight `600`, letter-spacing `-0.025em`.
  - Session / Modal Title: `15px / 20px`, weight `600`, letter-spacing `-0.015em`.
  - Editorial Prose: `calc(var(--font-size-text) + 1px)` / `1.65`, weight `400`.
  - Controls & Sidebar Labels: `13px / 18px`, weight `500`.
  - Section Eyebrows: `11px / 14px`, weight `600`, uppercase, letter-spacing `0.05em`.
- **Code Mono (`--font-mono`, `--font-size-code` default `12.5px`, range `11–16px`)**: `'SFMono-Regular', 'JetBrains Mono', ui-monospace, Menlo, Consolas, monospace` with `tabular-nums`.
- **Terminal Mono (`--font-mono`, `--font-size-terminal` default `12.5px`, range `11–16px`)**: dedicated sizing for embedded PTY viewports.

## 4. Component Stylings

### Core Primitives
- **Primary / Secondary / Ghost / Danger Buttons**: Crisp achromatic hierarchy (`--accent` primary pill, `--bg-control` secondary `10px` radius, transparent ghost, `--danger-soft` destructive).
- **macOS Toggle Switch (`.toggle-switch`)**: `36px x 20px` pill track (`--bg-toggle-off` off, `--success` on) with `#FFFFFF` circular thumb.
- **Cards (`.card`)**: `--bg-surface`, `1px solid var(--border-subtle)`, `14px` radius, `18px` padding.

### Domain Components
- **Workspace -> Sessions Left Sidebar (`260px` default, `220–380px` resizable)**: Collapsible multi-folder workspace rows with Git branch badges, folder-count pills, collapsible mounted-folders tray (with `Primary` badge, set-primary, remove, and click-to-browse), hover `FolderPlus` (add folder) and `+` new-session triggers, pinned session indicators, watermark overflow (`Show more`), FTS5 + local hybrid search, `+ Add workspace...` button, and minimal footer (`status`, `Plugins`, `Settings`).
- **Chronological Agent Timeline (`max-width: 740px` centered)**:
  - **3-Tier Folding**: Whole-Turn summary row (`Completed in Xs · ...`) -> Secondary Process Group (`Edited N files and ran commands`, capped `min(400px, 50vh)` scroll) -> Individual Thinking & Specialized Tool rows (Diff / Terminal / Read / Search / PTC) with one-click deep-links into the Right Sidebar.
  - **Searchable Hidden**: Folded subtrees use `hidden="until-found"` so browser find reveals hidden matches.
  - **Turn Navigator**: Subtle vertical tick rail along the right gutter of the timeline.
- **Floating Composer & Unified `+` Trigger Menu (`max-width: 740px`)**:
  - Top dock: slim collapsible `TodoDock` progress bar.
  - Upward combobox popover for `+` (sectioned `ADD` and `COMMANDS`), `/` (commands + `SKILL.md` skills), and `@` (multi-folder workspace files with folder badges, interactive directory drill-down with breadcrumbs, and session mentions) while keeping keyboard focus inside the editor.
  - Bottom toolbar: `+` button, `Permission` tier pill, active `Plan` chip on left; `Model & Preset` selector and dynamic `Send / Steer / Stop` CTA on right; quiet `ContextMeter` footer below.
  - **HITL Composer Takeover**: Pending tool approvals and plan reviews cleanly replace the bottom composer seat (`conversation.composer` chain slot) with amber-edged confirmation cards supporting `Enter` / `Esc` shortcuts.
- **Resizable Right Sidebar (`42%` default, `>=300px`, max 2 horizontal split panes)**: Unified tab strip (`Files`, `Changes`, `Terminal`, `Preview`, `Plan`, `+` Guide) with inline split, fullscreen, and collapse chrome — zero redundant top header bar. Supports multi-root folder sections in `Files`, per-folder Git diff badges and scoped revert in `Changes`, and a folder target selector in `Terminal`.
- **Centered Two-Pane Settings Modal (`824px x min(760px, 100vh - 48px)`)**: `212px` category rail (`General`, `Models & Routing`, `Agent Loop`, `Workspaces & Sandbox`, `Skills & MCP`, `Plugins`, `Security & RBAC`, `Inspector`) + scrollable grouped preference cards with `Light / Dark / System` visual appearance cards, Language selector, Typography steppers, multi-folder Workspace management card (add, remove, promote primary, switch saved workspaces), and `Overridden` / `Reset` badges.
- **Miller Workspace Directory Browser Modal (`680px x 500px`)**: Environment tabs (`Local Folder | Git Worktree | Remote execd`), clickable Home breadcrumbs, click-to-edit path bar, `Add to list` multi-folder staging tray, `New Folder`, two-column Miller folder list with parent header + item count + `Mounted` badges, detected Git/Skills/Rules summary, and `Show hidden folders` toggle. Supports both creating/opening a multi-folder workspace and adding folders to an existing workspace.

## 5. Layout Principles & Responsive Breakpoints

- **3-Column CSS Grid Shell**: `grid-template-columns: <left>px minmax(<centerMin>px, 1fr) minmax(0px, <rightMax>px)` with 8px pointer-captured resize handles.
- **Viewport Concessions**:
  - `>= 1280px`: Full 3-column workbench (`260px` left + `>=400px` center + `300px..68%` right).
  - `1024px–1279px`: Compact left rail (`240px`) or auto-collapse when right sidebar opens.
  - `< 1024px`: Left sidebar auto-collapses; manual expansion is transient and yields to the right sidebar.
  - `< 768px`: Left sidebar renders as overlay drawer (`z-index: 71`); right sidebar and Settings modal promote to full-viewport overlays.
- **Accessibility**: WCAG 2.2 AA contrast in both Light and Dark themes; visible keyboard focus rings; `prefers-reduced-motion` honored; zero emojis.

## 6. Design System Notes for Stitch Generation

- **Project ID**: `7020733713911377583`
- **Reference Screens**:
  - `ac6d5c4342b64269b95e5fa7942b7146` — 3-Pane Agent Workbench & Plus Menu (Dark, EN)
  - `f5bf83f0057a4eaf85561a7343b2cf25` — 3-Pane Light Mode Workbench & Right Files/Terminal (Light, zh-CN)
  - `ead34c8016244f699cb9fe3d9484a965` — Unified Settings Modal (Theme & i18n)
  - `406aeae038ec4965b33eb933be3ba10d` — Workspace Miller Directory Browser & Switcher
