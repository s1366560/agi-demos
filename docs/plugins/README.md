# Plugin Developer Catalog

This directory is the developer-facing entry point for MemStack protocol-v2 plugins. It
describes how the runtime composes modules, which services and events modules declare, and what
a package must document before it can be reviewed or signed.

The four generated files are derived from the protocol-v2 declarations. Do not edit them by
hand.

| File | Contents |
| --- | --- |
| [catalog.md](catalog.md) | Modules by target, package trust/runtime, service/event counts, config fields |
| [services.md](services.md) | Every declared service, its providers, consumers, aliases, and plugin summary |
| [events.md](events.md) | Every declared event, its dispatch mode, emitters, handlers, and plugin summary |
| [dependencies.md](dependencies.md) | Plugin-level dependency edge groups, module hotspots, cross-plugin review aid |

`catalog.md` is the index to start with. It lists exact module refs; `services.md` and
`events.md` use those refs so a reader can follow a contract to the module that owns it.

## Regenerate and check

```bash
make plugin-docs        # regenerate the four files
make plugin-docs-check  # fail when the checked-in files are stale
```

Both commands read the generated artifacts below and write only documentation. `plugin-docs-check`
is a developer convenience; it is not part of the contract gate or an acceptance gate.

## Authoritative sources

| Authority | Path |
| --- | --- |
| Module declarations | `config/plugin-manifests-v2/*.v2.json` |
| Generated module catalog | `shared/catalogs/plugin-module-catalog.v2.json` |
| Service dependency graph | `shared/graphs/plugin-service-dependencies.v2.json` |
| Event graph | `shared/graphs/plugin-events.v2.json` |
| Default ordered composition | `config/plugin-profiles/memstack-default.v2.yaml` |
| Production target composition | `config/plugin-profiles/memstack-production-target-hosts.v2.yaml` |

The manifest is the author input. The catalog and graphs are generated from manifests by
`scripts/generate_plugin_protocol_v2.py`. The documentation generator reads those generated
artifacts, so a manifest change must be followed by protocol regeneration and `make plugin-docs`.

## Coverage

The checked-in catalog covers the builtin composition and its six packages. Installed signed
packages, tenant/project overlays, and per-instance renderer selections are resolved dynamically
and are not represented here. Use the project plugin list/API and the signed package manifest for
those.

## Scope and trust

The catalog is documentation, not permission. A module listed here still has to pass the
contract gate, artifact attestation, signature/permission checks, and runtime preflight for its
target. The non-plugin kernel (authentication, tenant/project authorization, database schema
authority, vault, sandbox/process boundaries, generation leases, publication receipts, and
audit) is described in
[platform-plugin-kernel.md](../architecture/platform-plugin-kernel.md).

Targets are `python`, `rust-server`, `web`, `desktop-sidecar`, and `desktop-renderer`. Trust
levels are `builtin`, `signed`, `tenant-approved`, and `untrusted`; only builtin and verified
signed artifacts may run in their declared target and isolation mode. See
[plugin-capability-inventory.md](../architecture/plugin-capability-inventory.md) for the
boundary rules.

## Authoring

- [Profile inspection](profile-inspection.md): local plan and diff before publishing a generation.
- [authoring.md](authoring.md): manifest, contract, profile, validation, and package README
  contract.
- [template/plugin-template.v2.json.example](template/plugin-template.v2.json.example): a
  starting manifest.
- [template/README.template.md](template/README.template.md): the package README contract.

The rationale and phased improvement plan behind this catalog are in
[deepseek-harness-architecture-review-2026-12-01.md](../../artifacts/deepseek-harness-architecture-review-2026-12-01.md).
