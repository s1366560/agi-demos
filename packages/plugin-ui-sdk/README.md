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
