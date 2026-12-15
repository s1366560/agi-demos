# Plugin workspace

Use the complete manifest ID as the directory name, for example
`plugins/agistack.plan-todo/`. This is a source layout. Installed packages
continue to live under the active profile's data directory.

- Register each Rust `backend/Cargo.toml` or `contracts/Cargo.toml` explicitly
  in the root Cargo workspace. A QuickJS backend can use `backend/package.json`
  without requiring a Rust crate.
- pnpm discovers `backend`, `contracts` and `ui` packages. Keep public types in
  `contracts`, UI exports in the public `ui` entry point and private code
  in its owner.
  Put Rust integration tests under `backend/tests` and joint Vitest scenarios
  under `tests` in the plugin directory.
- Run `make export-ts` after editing Rust DTOs. Run `make check-plugins` to test
  workspace boundaries and `make test` for the full suite. Build-time checks
  complement runtime permission checks.
- Workspace membership does not activate a plugin. The
  [native host](../apps/host/src/plugins/mod.rs) wires the factories and
  the [Web shell](../apps/web/src/plugins/packages/index.tsx) wires public UI
  entries. Profiles, grants and dependencies determine the active set.
  Cloud omits the management tools factory.

See [the architecture and migration plan](../docs/plugin-architecture-design.md#7-代码结构重构与模块边界).
