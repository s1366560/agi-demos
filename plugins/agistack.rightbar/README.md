# Workspace panels

This plugin owns the right sidebar, the bottom panel and floating
windows in the Web and Electron clients. The host allocates space and resolves
the current account, session and enabled contributions. The layout has no
filesystem, terminal, session or network permission. The signed Wasm module
uses only the supplied CSS pixel width on its authenticated read-only
`GET /layout?width=...` route. Wide panels fit up to three columns, and the title shows how many of the available tools are displayed. The guide falls back to a local two-column
layout on wide panels if the recommendation is unavailable.

## Use the panels

Open the sidebar from the session header or with **Cmd/Ctrl+Alt+B**. The
start page lists available tools. The **+** button opens it again. Use the
sliders button to reorder or hide cards, change the row limit, or reset the
page. The bottom panel lists only tools that support that location. Hiding a
card leaves the plugin and existing tabs intact.

- Drag a tab onto another tab to reorder it. Drop it onto an edge of the
  content area to split the panel. Each panel holds up to two panes. Panels
  narrower than 560 px stack the panes vertically. Double-click a divider to
  reset its position.
- Right-click a tab or use the ellipsis menu to move, float or close tabs.
  The menu keeps the ten most recently closed tabs during the current mount.
  Closing the last tab returns to the start page.
- Move a floating window by its title bar. Drag the lower-right corner to
  resize it. The window controls pin, maximize and dock it. Below 768 px,
  one panel or window fills the viewport. Returning to a wide layout restores
  the split and window positions.
- With focus in a panel, **Cmd/Ctrl+Alt+T** opens the start page,
  **Cmd/Ctrl+Alt+S** toggles splitting, **Cmd/Ctrl+Alt+W** closes the active
  tab and **Cmd/Ctrl+Alt+Left/Right** changes tabs. **Cmd/Ctrl+Shift+T**
  reopens the most recently closed available tab when the client forwards
  that shortcut. Text controls and terminal input retain their own shortcuts.

## Contribute a tab

The [layout manifest](agistack-plugin.toml) contributes the two root slots
`workspace.rightbar` and `workspace.bottom`. Other plugins can add tools
through their own Schema 2.1 manifests. A minimal client module requests
`ui:client_module` and `ui:slot:rightbar.tab.body` and declares its UI asset
directory. For example, a notes plugin can declare the following slot.

```toml
[[ui.slots]]
slot = "rightbar.tab.body"
id = "notes"
title = "Notes"
description = "Write notes for this session"
order = 40
renderer = "client_module"
scope = "session"
entry = "ui/client.mjs"
export_name = "Notes"
tab = { locations = ["right", "bottom", "float"], default_location = "right", multiple = false, keep_mounted = true }
```

The named component receives `PluginSlotProps<RightbarTabProps>` through
`@agistack/plugin-ui-sdk`. It runs with its own SDK. Optional
`rightbar.tab.title` and `rightbar.guide` slots use the same local ID and
require their own slot permissions. The layout resolves each tab by the
provider's fully qualified ID. A multi-instance tab can call
`props.update({ contentId: 'guide' })` to make subsequent clicks on its
start card return to this instance. Other content IDs identify resources
within the same provider, entry and session.

A retained tab receives `visible: false` while hidden. Providers should pause
background work then. Changing the dock preserves the mounted body. Disabling
the provider unmounts its body and leaves an unavailable tab that can be closed
or resumed after the provider returns. The layout keeps account-specific
start preferences and session-specific geometry, tab IDs and resource
navigation in local storage. Providers should use non-secret content IDs.
Only `path`, `folderRoot` and `terminalId` are persisted from navigation
parameters. Old unscoped layouts contribute width and open state only.

## Verification

Run these checks from the workspace root.

```sh
pnpm --filter @agistack/rightbar-ui typecheck
pnpm --filter @agistack/rightbar-ui test
pnpm --filter @agistack/rightbar-ui build
```

The package builds `ui/dist/ui/client.mjs` and a scoped stylesheet.
[Client integration tests](../../tests/e2e/plugin_rightbar.mjs) exercise
signed packages in Chrome and Electron.
