# Plugin UI SDK

Import hooks and public component types from `@agistack/plugin-ui-sdk`. The host provides one React context and owns credentials, account transitions, network transport, and disposal. Client modules keep the SDK and React as ESM imports.

```tsx
import { usePluginScope, usePluginSdk } from '@agistack/plugin-ui-sdk';
import { Button } from '@agistack/ui-primitives';

export function RefreshButton() {
  const sdk = usePluginSdk();
  const { sessionId } = usePluginScope();
  return (
    <Button disabled={!sessionId} onClick={() => void sdk.routes.fetch('/summary')}>
      Refresh
    </Button>
  );
}
```

- `usePluginScope()` reads a stable snapshot. Root slots omit session state. `usePluginProjection('progress')` reads only the current plugin's local projection.
- `sdk.routes.stream<T>(path, body, { signal })` sends a scoped JSON POST on first iteration and decodes JSON SSE data. Breaking iteration cancels the reader. Abort the signal to interrupt a blocked read.
- `sdk.events.subscribe(topic, handler)` returns an unsubscribe function for effect cleanup. Tenant events require the provider's read grant and client visibility. Inspector access uses the separate management stream.
- `sdk.commands.available(name)` checks an optional provider before rendering its action. Execution checks the binding again. It does not expose a general-purpose route to another plugin.
- `@agistack/plugin-testkit/ui` provides a local test SDK. Only use it in tests.

## Host notifications

Declare `ui.isolation = "sandbox"` for client modules. To publish ordinary notifications, add the optional permission `ui:notify` and declare `[ui.notifications]` with `types = ["notice"]`. Include `actions = ["open_record"]` for record navigation. Installation or upgrade must explicitly grant the permission. Users can silence a granted source individually.

Report ongoing issues through `sdk.ui.publishNotice`. The shell owns the bell, badge, grouping, and recent records. A plugin can also show recovery controls inside the affected view. Background failures must leave the user's workspace and keyboard focus intact.

```ts
const viewId = sdk.pluginId + ':jobs';
sdk.ui.publishNotice?.({
  id: 'jobs-read',
  title: 'Could not load jobs',
  viewId,
  suppressWhenVisible: true,
  action: { id: 'open_record', label: 'View jobs', run: () => sdk.ui.navigate(viewId) },
});
// When a new read succeeds
sdk.ui.withdrawNotice?.('jobs-read', 'resolved');
```

- The host checks the `PluginNotice` fields at runtime. Use a stable, nonempty ID and localized, user-facing text. Omit credentials, paths, logs, and raw errors. Source and placement come from the host. Neither is a plugin option.
- Publishing the same ID on the same SDK updates the issue. Use `sessionId` for session-specific work. Set `suppressWhenVisible` only if the named view presents the issue. For a nested panel, keep `inline` in sync with its visibility.
- Actions run in the current UI instance. Link to the affected record or retry a read. If a write's outcome is unknown, offer a way to verify it before another submission.
- Use `removed` for a retired issue. Resolving retains display text in recent records. Disposing the SDK retires its issues, records, and actions. The host owns installation task receipts across plugin replacement.
- `sdk.ui.notify` publishes a dismissible message through the same permission and preference checks. Use local component state for inline feedback. Use the structured API for background issues.

Pending actions use the separate, authenticated read contract. Declare `action_required`, its supported reasons, `open_record`, and a read-only `pending_source`. The host queries the source, validates each reference and routes the selection through `ui.onPendingNotice`. Publishing a notice with that kind cannot create a pending action. Keep evidence and conclusions inside the plugin. Call `ui.refreshPendingNotices` after recording a conclusion. A read never repeats the original operation.

## Versioned client entries

A signed package can use the same `ui/client.mjs` entry for multiple surfaces. Match each key to its local manifest ID. Keep the descriptor and its components in the same module so that hooks, stores and contexts share one instance.

```tsx
import type { ClientUiContributions, PluginSlotProps } from '@agistack/plugin-ui-sdk';
import { Workspace } from './Workspace';
import { Preferences } from './Preferences';

export const agistackUi = {
  sdkVersion: 1,
  views: { workspace: Workspace },
  settings: { preferences: Preferences },
} satisfies ClientUiContributions;

export function OpenWorkspace({ open }: PluginSlotProps) {
  return <button disabled={!open} onClick={open}>Open workspace</button>;
}
```

The slot declaration sets `export_name = "OpenWorkspace"` and `action_view = "<plugin-id>:workspace"`. The shell binds `open` only for an owned view. A missing named contribution or an incompatible SDK version produces an isolated error. The previous default export convention remains available for modules without a descriptor. Static registrations serve only entries without a module declaration.

When a package is reactivated, the host retires its previous SDK, subscriptions and styles. Release local resources in React effect cleanup. The SDK sends the activation with scoped requests and the host rejects stale requests with HTTP 409. Reload the assembly to acquire a current binding. Never automatically replay a write after a conflict.

`sdk.events.publish(topic, payload)` requires the current user's plugin write permission, a matching UI action and the instance's publish grant for an explicitly declared client-visible topic. The host labels the source `ui:<plugin-id>`. UI refresh notifications are available to ordinary authenticated clients without inspector permissions. They carry no event payload or plugin identity.

The shell still composes Plan, Skills and Workflows through their package providers. These packages currently have no standalone client entry. Run `make test-plugin-clients` for signed-package navigation, update, rollback, loading failures, settings and cleanup in Chrome and Electron.
