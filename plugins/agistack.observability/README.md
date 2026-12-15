# Observability and audit

The packaged host uses the native `ObservabilityFactory`. The same route
implementation builds as a wasm32 guest for integration tests. The Web panel
still lives in [apps/web](../../apps/web/src/components/ObservabilityPanel.tsx).

- [agistack-plugin.toml](agistack-plugin.toml) owns the plugin ID, dependency,
  capabilities, HTTP routes and UI metadata. The SDK macro validates and embeds
  the manifest at compile time.
- [backend](backend/src/lib.rs) forwards `GET /summary` and `GET /audit` through
  the SDK with the host-bound caller. The audit query accepts `limit` and `kind`.
  The Agent Runtime supplies both event handlers. Memory Graph is optional.
- [contracts](contracts/src/lib.rs) owns the public event names and response
  types. Run `make export-ts` from the repository root to update the local
  TypeScript definitions and compatible Web imports.

Run the native integration test and both guest checks from the repository root.

```sh
cargo test -p agistack-observability --features in-host
make wasm
```

The guest imports only `env.__agistack_host_call`. The Node test checks the
ABI and failure propagation. The Wasmtime test uses the real scoped host and
checks tenant isolation, audit, revocation and removal. The host still selects
the native factory for all production profiles.
