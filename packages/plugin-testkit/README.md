# Testing a QuickJS plugin

Use `createPluginTestHarness` for trusted TypeScript unit tests. Each harness
owns one caller, its grants, an in-memory store and a permission audit. Create a
fresh harness for each test. The plugin and the test run in the same JS process,
so module-level state is shared.

```ts
import { expect, it } from 'vitest';
import { definePlugin } from '@agistack/plugin-sdk';
import { createPluginTestHarness } from '@agistack/plugin-testkit';

it('applies live configuration and revocation', async () => {
  const plugin = definePlugin({
    tools: { echo: (args, config) => String(config.prefix) + String(args.text) },
  });
  const host = createPluginTestHarness(plugin, {
    config: { prefix: 'A' },
    permissions: ['event:handle:tools.invoke.echo', 'event:intercept:tools.catalog'],
  });
  try {
    expect(await host.callTool('echo', { text: '1' })).toBe('A1');
    await host.setConfig({ prefix: 'B' });
    expect(await host.callTool('echo', { text: '2' })).toBe('B2');
    host.setPermissions([]);
    await expect(host.callTool('echo')).rejects.toThrow('event:handle:tools.invoke.echo');
  } finally {
    await host.dispose();
  }
});
```

See [the harness tests](tests/harness.test.ts) for host requests, interceptors
and storage. Run `pnpm --filter @agistack/plugin-testkit test` from the repository
root. Run `make test-quickjs` to build the [SDK example](../plugin-sdk/example)
and exercise it through the Rust host and QuickJS sandbox.

## UI tests

Import `createTestUiSdk` from `@agistack/plugin-testkit/ui`. Pass the plugin ID and optional `scope`, route `fetch`, `commands` and `ui` overrides. Wrap the component in the SDK's `PluginSdkProvider` or pass `sdk` explicitly. The harness exposes `setScope`, `emit` and the current subscribed `topics`. Unconfigured network capabilities fail locally.
