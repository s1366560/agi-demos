# Developer workspace

The desktop profile mounts this plugin. Its [manifest](agistack-plugin.toml)
declares the workspace, file, Git and terminal capabilities. The host embeds
the native manifest through the Rust SDK and applies the desktop profile check
before binding a handler. A package directory alone never enables a plugin.

## Folder state

- [The registry](backend/src/registry.rs) owns workspace IDs, folder order,
  primary-folder promotion, recent workspaces, persistence and revisions.
  A primary-folder change preserves the workspace ID. A collision with another
  workspace fails without modifying either entry.
- [The HTTP handlers](backend/src/routes.rs) and [snapshot transactions](backend/src/routes/snapshot.rs)
  share the same state and write lock with the file and terminal adapters.
  Pass the observed `revision` in the JSON body for changes and in the query
  string for deletes. On HTTP 409, refresh the workspace before retrying.
  Switching returns `WorkspaceInfoDto`. Reload returns `WorkspaceReloadNotificationDto`
  with `root`, `roots` and the number of listeners notified.
- [Review and revert](backend/src/routes/review.rs) accept requests from
  Deliverables for an authorized desktop caller. A review must still match
  the active workspace, revision, roots and file version. A concurrent switch
  returns a conflict. All operations recheck authorization at the point of use.
- [Public contracts](contracts/src/) are exported from Rust with `make export-ts`.
  The older aggregate switch and reload response types remain available for
  clients that combine multiple status sources.
- [The UI](ui/src/) owns the folder switcher, settings card, folder tray,
  file tree, terminal and request lifecycle. A provider change retires the
  previous state. The host supplies the SDK, directory picker, workspace listeners and desktop bridge.

## Terminal lifecycle

The [terminal pool](backend/src/terminals.rs) groups PTYs by authenticated tenant,
user and conversation. Send `session_id` in the request body for `POST /terminals`
and as a query parameter on `GET /terminals`, `DELETE /terminals/{id}` and
`/ws/terminals/{id}`. Omitting the ID selects a separate desktop pool for use
without a conversation. A session-bound request must pass Agent Runtime
authorization before the terminal is looked up or any output is replayed.
Pinned sessions use their authorized directory. Other terminals follow the
current desktop mounts.

The bottom panel and the standalone terminal view offer explicit selection
and creation. Hiding or closing a tab detaches its socket. Reopening a bound
tab replays the live PTY's scrollback. A missing process stays offline until
the user starts or selects a terminal. Ending a process, deleting its session
or unloading the workspace plugin closes the associated PTYs.

## Migration boundary

The `in-host` feature enables the scoped handlers. The standalone crate can test
the registry and Git review without loading a host. The
[desktop adapter](../../apps/host/src/plugins/dev_workspace_registry.rs)
validates folders, rechecks mounted paths and provides authorized Git branch
labels. The [host factory](../../apps/host/src/plugins/dev_workspace.rs)
supplies system permissions to the plugin. The [desktop handlers](backend/src/desktop/),
[file operations](backend/src/filesystem.rs) and [terminal](backend/src/terminal_ws.rs)
live alongside the registry and its public contracts.

## Verification

```sh
cargo test -p agistack-dev-workspace --no-default-features
cargo test -p agistack-dev-workspace --features in-host
cargo test -p agistack-host --bin agistack-host -- workspace
pnpm --filter @agistack/dev-workspace-ui test
pnpm --filter @agistack/dev-workspace-ui build
cargo build --locked -p agistack-host
node --test tests/e2e/plugin_workspace.mjs
node --test --test-name-pattern=T1-MICRO-08 tests/e2e/tiers/tier1_sec_micro.test.mjs
make test-plugin-clients
```

The HTTP scenario submits two changes at one revision and checks the retained
folder order after restart. The Electron scenario restores a second folder,
removes it from settings and verifies that it remains on disk.
