# <package name>

## Purpose

<What capability does this package own? What does it explicitly not own? Which kernel surfaces
does it rely on without replacing them?>

## Public contract

| Contribution | Kind | Target | Scope | Permissions |
| --- | --- | --- | --- | --- |
| `<tool/command/page/service/event>` | `<tool/command/page/service/event>` | `<target>` | `<root/tenant/project/session>` | `<permission>` |

List the exact tool names, command ids, page routes, service keys, event names, and config fields.
Link to the generated catalog entry for the exact module ref and contract digest.

## Configuration

| Field | Default | Schema | Editable in instance editor? | Notes |
| --- | --- | --- | --- | --- |
| `<field>` | `<default>` | `<type/constraint>` | `<yes/no>` | `<operational meaning>` |

Secrets belong to the credential/vault seam. Do not put tokens, credentials, private keys, or
tenant data in config.

## Model-visible behavior

<What does the model see? Include prompt sections, tool schemas, injected context, and any
model-visible result rendering. State whether the input is durable and replayable from the
session log.>

## Known limitations

- <Durable consumer-visible gap, its consequence, and any maintainer constraint.>
- <What the package deliberately does not cover.>

This is not a task backlog. Ordinary cleanup and planned work belong in the issue tracker or the
package's own TODO.

## Upgrade, rollback, migration

- Host ABI range: `<compatibility.json range>`
- Package-owned data migrations: `<none | table/version owner>`
- Last-good behavior on failed activation: `<what an operator sees and what keeps serving>`
- Rollback procedure: `<command or operation>`
- Cross-package contracts: `<service/event versions this package requires>`

## Verification

```bash
make plugin-v2-contract-gate
make plugin-docs
<focused unit/integration test command>
```

State what was actually executed and what was not. Do not claim a target or platform was tested
without an executable check or a recorded manual acceptance.
