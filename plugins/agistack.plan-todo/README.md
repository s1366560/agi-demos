# Plan and todo

The native plugin owns plan mode, plan approval, todo lists and tool policy.
The [manifest](agistack-plugin.toml) declares the existing routes, events,
permissions and composer contribution. The SDK validates it at compile time.

- [Contracts](contracts/src/lib.rs) contain execution modes, plan and todo
  records, HTTP DTOs and public event names. Run `make export-ts` to refresh
  the TypeScript files consumed via `@agistack/plan-todo-contracts/generated/*`.
- [Routes](backend/src/routes.rs) ask the Agent runtime to authorize a session.
  Approval resumes an existing session through `agent.command.send_message`.
- [Services](backend/src/service.rs) use the active profile’s plan and todo
  port. The host [adapter](../../apps/host/src/plugins/plan_todo.rs) delegates
  tenant-checked writes to the underlying storage transaction.
- [Tool policy](backend/src/policies.rs) applies to both standalone tool calls
  and the native `tools.pipeline` interceptor.
- [ACP](../../crates/harness/src/acp.rs) requests mode and plan data through
  events and rejects plan mode if the plugin is disabled. A standalone
  ACP connection without an event bus keeps per-session modes in memory.

Run the native plugin, ACP and restart checks from the workspace root.

```sh
cargo test -p agistack-plan-todo --features in-host
cargo test -p agistack-plan-todo-contracts
cargo test -p agistack-harness --lib acp
cargo test -p agistack-host plan_todo
cargo test -p agistack-snapshots --test phase4_usability_scenarios snapshot_23
```

The default build contains the standalone services, tools and policy. The
host explicitly enables `in-host` for the native adapter.

## Web UI

The [provider](ui/src/provider.tsx) owns the active plan, mode and checklist. It refreshes the affected records after tool completion and on plugin-scoped events. The [composer](ui/src/composer.tsx) and [review tab](ui/src/PlanPreviewTab.tsx) share the same state and approval route.

Run from the workspace root. The build produces `ui/dist/ui/client.mjs` with shared React and SDK imports.

```sh
pnpm --filter @agistack/plan-todo-ui typecheck
pnpm --filter @agistack/plan-todo-ui test
pnpm --filter @agistack/plan-todo-ui build
```
