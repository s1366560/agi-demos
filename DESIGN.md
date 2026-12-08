# Design System: AGI Stack — Quiet Studio (ChatGPT.app Inspired)

Authoritative UI and visual design specification for **AGI Stack** (`apps/web` + `apps/desktop`), combining the calm, macOS-native editorial minimalism of **ChatGPT.app** with the full power of a local-first Rust Agent Runtime and developer workbench.

## 1. Visual Theme & Atmosphere

- **Aesthetic Direction**: Quiet Studio Desktop — inspired directly by **ChatGPT.app (macOS / Desktop)**. Ultra-calm, achromatic warm-charcoal dark surfaces with generous breathing room, whisper-quiet borders, borderless editorial assistant prose, soft rounded user message bubbles, and a floating pill composer.
- **Surface Lightness & Temperature**: Pure neutral dark charcoal (`#171717` sidebar, `#212121` main canvas, `#2F2F2F` floating composer and user bubbles, `#141414` recessed code/diff/terminal wells). Zero blue/navy tint, zero neon glow, zero decorative gradients, zero emojis.
- **Calm Default, Progressive Depth**: The initial workspace feels serene and conversational rather than an intimidating cockpit. Power controls (Plan/Execute mode, permission tier, model preset, live checklist, HITL approval gates, Git diff, PTY terminal, Team DAG, Memory Graph, Schedules, MCP/Skills) remain one click away with restrained chrome.
- **High-Contrast Achromatic Primary Actions**: Primary send and confirm buttons use crisp `#FFFFFF` fill with `#0D0D0D` ink — creating unmistakable focal hierarchy without introducing loud brand colors across the workspace.

## 2. Color Palette & Roles

### Primary Foundation
- **Sidebar Obsidian (`#171717`)**: Collapsible left navigation rail (`260px`), recessed code block headers, and subtle panel wells.
- **Studio Charcoal (`#212121`)**: Main application canvas, borderless topbar, and assistant reading surface.
- **Elevated Pill (`#2F2F2F`)**: Floating rounded composer (`26px` radius), right-aligned user message bubbles (`20px` radius), elevated cards, and active secondary controls.
- **Subtle Surface (`#1C1C1C`)**: Secondary card container for developer panels (Git diff file list, DAG columns, memory/graph panels, workflow cards, settings cards).
- **Hover Neutral (`rgba(255, 255, 255, 0.06)`)**: Soft rounded hover state for sidebar items, ghost topbar buttons, and list rows.
- **Active Row Neutral (`rgba(255, 255, 255, 0.09)`)**: Active sidebar navigation item and selected session row — clean and borderless without loud colored bars.
- **Terminal / Code Well (`#141414`)**: Recessed monospace viewport for unified Git diffs, embedded PTY terminal output, raw tool arguments, and workflow traces.
- **Whisper Border (`rgba(255, 255, 255, 0.08)`)**: Hairline dividers on cards, inputs, and panels.
- **Control Border (`rgba(255, 255, 255, 0.14)`)**: Crisp `1px` border on focused inputs, floating composer, and interactive selects.

### Accent & Interactive
- **Pure Ink Primary (`#FFFFFF`, hover `#E5E5E5`, text `#0D0D0D`)**: Primary CTA buttons (`Send`, `Steer`, `Approve Once`, `Approve & Execute`, `Create`, `Run`, `Apply Live`) and iconic circular send button.
- **Calm Emerald (`#10A37F`, soft `rgba(16, 163, 127, 0.15)`, text `#34D399`)**: OpenAI-inspired restrained emerald for live connection status, macOS toggle switches when enabled, succeeded tool cards, completed checklist progress, enabled skills/MCP servers, and Git diff additions (`+`).
- **Scoped Violet (`#A78BFA`, soft `rgba(167, 139, 250, 0.13)`)**: Reserved strictly for Knowledge Graph entities, diff hunk headers (`@@`), and Team DAG `write_scopes` metadata.

### Typography & Text Hierarchy
- **Editorial Soft White (`#ECECEC`)**: Primary prose, headings, user bubble text, and active nav items.
- **Neutral Secondary (`#B4B4B4`)**: Supporting descriptions, inactive navigation items, form labels, and diff context lines.
- **Muted Slate (`#8E8E8E`)**: Timestamps, turn/step counters, subtle placeholders, empty hints, and footer telemetry.

### Functional States
- **Approval Amber (`#F59E0B`, soft `rgba(245, 158, 11, 0.13)`, text `#FBBF24`)**: Read-only `Plan` mode active pill, Plan Review card, HITL `ApprovalCard`, `awaiting_human` banner, `in_progress` badges, and `blocked_by` DAG callouts.
- **Hazard Red (`#EF4444`, soft `rgba(239, 68, 68, 0.13)`, text `#F87171`)**: Offline badge, failed tool cards, `Stop` cancel turn action, `Deny` / `Request Revision`, single-file Git `Revert`, remove/cancel destructive actions, and Git diff deletions (`-`).

## 3. Typography Rules

- **Primary UI Sans (`-apple-system`, `BlinkMacSystemFont`, `'SF Pro Text'`, `'Inter'`, `'Segoe UI'`, `Roboto`, `sans-serif`)**:
  - **Empty-State Welcome Heading**: `28px` / `36px`, weight `600`, letter-spacing `-0.025em`, color `#ECECEC`.
  - **Topbar Title / Model Selector**: `15px` / `20px`, weight `600`, letter-spacing `-0.015em`.
  - **Section / Card Title**: `14px` / `20px`, weight `600`, letter-spacing `-0.01em`.
  - **Editorial Conversation Prose**: `15px` / `25px` (`1.65`), weight `400`, color `#ECECEC` for effortless long-form reading.
  - **UI Controls & Sidebar Labels**: `13.5px` / `18px`, weight `500`.
  - **Eyebrow Labels**: `11px` / `14px`, weight `600`, uppercase, letter-spacing `0.05em`, color `#8E8E8E`.
- **Code & Telemetry Mono (`'SFMono-Regular'`, `'JetBrains Mono'`, `ui-monospace`, `Menlo`, `Consolas`, `monospace`)**:
  - Uses `font-variant-numeric: tabular-nums` for token usage, line numbers, diff counts, terminal output, and cron schedules (`12.5px` / `19px`).

## 4. Component Stylings

### Core Primitives
- **Primary Buttons (`.btn.primary`)**: Solid `#FFFFFF` fill, `#0D0D0D` ink, weight `600`, `999px` pill or `10px` radius, `32px` height (`34px` in composer). Hover `#E5E5E5`.
- **Secondary Buttons (`.btn`)**: `#2A2A2A` fill, `1px solid rgba(255,255,255,0.10)`, `#ECECEC` text, `10px` radius. Hover `#343434`.
- **Ghost Buttons (`.btn.ghost`)**: Transparent fill/border for topbar actions and sidebar toggles; hover fills `rgba(255,255,255,0.07)`.
- **Danger Buttons (`.btn.danger`)**: `rgba(239, 68, 68, 0.13)` fill, `rgba(239, 68, 68, 0.32)` border, `#F87171` text.
- **macOS Toggle Switch (`.toggle-switch`)**: `36px × 20px` rounded pill track (`#383838` off, `#10A37F` on) with crisp `#FFFFFF` circular thumb.
- **Cards (`.card`)**: `#1C1C1C` surface over `#212121` canvas, `1px solid rgba(255,255,255,0.08)`, `14px` radius, `18px` padding, zero heavy drop shadows.

### Domain Components
- **Collapsible Sidebar (`260px`, `#171717`)**: Top row with collapse button (`PanelLeft`), clean `AGI Stack` brand header, and `New Session` icon button. Recessed rounded search bar (`Search sessions...`), soft rounded navigation rows (`8px` radius, `rgba(255,255,255,0.09)` active fill), `Recents` session history list, and minimal status footer.
- **Borderless Editorial Topbar (`52px`, `#212121`)**: No harsh bottom border on chat view (hairline separator on data panels). Left displays sidebar expand trigger (when collapsed), ChatGPT-style model/preset selector dropdown (`AGI Stack General`), and compact monospace session + token telemetry pill. Right displays quiet `Execute | Plan` pill switch, permission tier selector, `Fork`, and `MD` export.
- **Chat Thread (`max-width: 768px` centered)**:
  - **Empty Home Screen**: Vertically centered greeting (`"What can we build together?"`), subtle runtime subtitle, and 4 rounded starter prompt pills (`#2A2A2A`, `999px` radius) that populate the composer on click.
  - **User Message Bubble**: Right-aligned `#2F2F2F` pill container (`20px` radius, `10px 16px` padding, `max-width: 74%`, zero border).
  - **Assistant Message**: Borderless editorial prose directly on `#212121` with a compact `24px` circular mark, subtle turn metadata, optional muted thinking disclosure block, and compact inline tool cards (`12px` radius, `#1C1C1C`).
- **Floating Pill Composer (`#2F2F2F`, `26px` radius, `max-width: 768px`)**: Floats cleanly at the bottom of the `#212121` canvas with `1px solid rgba(255,255,255,0.10)` and soft ambient shadow `0 6px 24px rgba(0,0,0,0.28)`. Top holds staged local attachment chips with thumbnail preview and dismiss button; middle holds borderless auto-growing textarea; bottom action row places `+`/Paperclip attach and active mode chip (`Plan Mode` amber pill) on the left, and `Stop` + high-contrast white `#FFFFFF` `Send` / `Steer` pill on the right.
- **HITL Approval & Plan Review Cards**: Rounded `16px` `#262626` elevated card with `1px solid rgba(245,158,11,0.35)`, crisp amber `APPROVAL REQUIRED` / `PENDING APPROVAL` pill, `#141414` recessed monospace payload well, optional feedback input, and clear CTA hierarchy (solid white `Approve Once` / `Approve & Execute`, neutral `Approve Session`, soft red `Deny` / `Request Revision`).

## 5. Layout Principles

- **Application Shell**: `100vh` two-column layout (`260px` collapsible `#171717` sidebar + `minmax(0, 1fr)` `#212121` main canvas; sidebar smoothly collapses to `0px` on toggle for distraction-free focus).
- **Editorial vs Analytical Widths**:
  - `Agent Workbench` thread, HITL gates, plan review, checklist, tool cards, and floating pill composer align on a centered `768px` ChatGPT-style reading column.
  - Analytical developer panels (`Changes & Deliverables`, `Terminal & Workspaces`, `Team DAG Board`, `Memory & Graph`, `Schedules & Workflows`, `Skills, MCP & Settings`) expand cleanly up to `1360px` over `#212121` with `14px` rounded `#1C1C1C` cards and `16px` grid gutters.
- **Breakpoints & Accessibility**:
  - Desktop baseline `1440x900` and `1280x800`; clean responsive degradation down to `960px` with zero horizontal overflow.
  - WCAG 2.2 AA contrast across `#ECECEC` / `#B4B4B4` text on `#212121` / `#171717` / `#2F2F2F`; visible focus rings (`rgba(255,255,255,0.45)`); honors `prefers-reduced-motion`.

## 6. Design System Notes for Stitch Generation

- **Atmosphere Keywords**: ChatGPT.app macOS desktop aesthetic, Quiet Studio dark minimalism, warm neutral charcoal (`#171717` sidebar, `#212121` canvas, `#2F2F2F` floating `26px` pill composer and `20px` user message bubbles), borderless editorial assistant prose, crisp `#FFFFFF` primary CTA buttons with `#0D0D0D` ink, calm `#10A37F` emerald status and macOS toggle switches, subtle `#F59E0B` amber HITL approval cards, SF Pro / Inter UI typography paired with SF Mono / JetBrains Mono code wells. Zero neon cyan, zero gradients, zero emojis.
- **Canonical Component Prompts**:
  - **ChatGPT-style Sidebar & Floating Pill Composer**: `#171717` collapsible `260px` sidebar with sidebar toggle, `AGI Stack` mark, `New` button, recessed search pill, soft hover nav list, and `Recents` session rows; `#212121` main area with borderless topbar, centered `768px` reading column (right-aligned `#2F2F2F` rounded user bubble, borderless assistant prose with inline `#1C1C1C` tool cards, elevated amber-edged HITL approval card with white `Approve Once` button), and a floating `26px`-rounded `#2F2F2F` bottom composer pill with attach button on the left and a high-contrast white `Send` pill on the right.
  - **Quiet Studio Developer Panels**: `#212121` canvas with `14px`-rounded `#1C1C1C` cards and `rgba(255,255,255,0.08)` hairline borders — split-pane `#141414` Git diff viewer (`#10A37F` additions / `#EF4444` deletions), `#111111` embedded PTY terminal with `#2F2F2F` active tabs, 4-column Team DAG Kanban lanes, two-column Memories & Knowledge Graph ledger, 3-column Schedules & Workflows cards, and macOS `#10A37F` toggle switches for Progressive Skills & Settings.
