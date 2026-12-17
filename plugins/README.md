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
  [host](../apps/host/src/plugins/mod.rs) wires scoped Rust services. Fourteen
  Wasm packages opt into a matching service. They require a trusted signer and
  a compatible host build. A service alone exposes no plugin endpoints.
  [Profile startup](../crates/plugins/src/lifecycle/bootstrap.rs) discovers
  installed plugins and activates them in dependency order.
  [First boot](../crates/plugins/src/lifecycle/first_boot.rs) installs
  `default_plugins` on fresh profiles using signed packages. The
  [Web shell](../apps/web/src/plugins/packages/index.tsx) still registers
  first-party UI components alongside dynamically loaded contributions.

Run `make test-plugin-packages` for signed profiles and `make test-plugin-clients`
for Chrome and Electron. See the [implementation notes](../docs/plugin-architecture-implementation.md),
the [architecture audit and recommendations](../docs/plugin-architecture-audit.md)
and the [original migration plan](../docs/plugin-architecture-design.md#7-代码结构重构与模块边界).
