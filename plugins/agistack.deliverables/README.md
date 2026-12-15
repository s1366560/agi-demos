# Changes & Deliverables

The native plugin owns session deliverables and review routes. Desktop reads the active mounts from a directed `workspace.snapshot` request to `agistack.dev-workspace`. Switch, reload and lifecycle events invalidate in-flight reads. They never grant filesystem access. If the provider stops, the desktop review routes return HTTP 503. Cloud review requires a platform superadmin and uses the fixed root selected at startup.

## Reverting a reviewed file

1. Load `GET /api/v1/p/agistack.deliverables/changes`. Keep the exact path, folder root, workspace revision and opaque file version from the same returned entry.
2. On explicit confirmation, send those fields to `POST /api/v1/p/agistack.deliverables/revert`. For a single mount the folder root may be omitted.

```json
{
  "path": "src/lib.rs",
  "folder_root": "/projects/example",
  "revision": 7,
  "file_version": "<opaque token from the reviewed entry>"
}
```

HTTP 409 means the review is stale, incomplete or racing a workspace change. Reload the changes and let the user review the new diff before sending another request. A client sending only the workspace revision must upgrade. Never silently retry a destructive action with fresh versions. A tracked file is restored from Git HEAD. Reverting an untracked file deletes it.

Both operations recheck the active mount and caller authorization. HTTP 403 means access is denied. An ambiguous mount or unsafe relative path returns HTTP 400. If the workspace or Git operation is unavailable, refresh the review before attempting another revert.

## Web UI

The [panel and review tab](ui/src/index.ts) share [diff loading and revert checks](ui/src/useChanges.ts). Active workspace changes invalidate old reviews. Session deliverables remain available when the workspace provider is unavailable.

Run from the workspace root. The build produces `ui/dist/ui/client.mjs` with shared React and SDK imports.

```sh
pnpm --filter @agistack/deliverables-ui typecheck
pnpm --filter @agistack/deliverables-ui test
pnpm --filter @agistack/deliverables-ui build
```
