# Authoring a Protocol-V2 Module

This guide is the short path from a new capability to a reviewable, contract-checked module. It
describes the builtin repository path; signed external packages use the same contract vocabulary
plus the package, ABI, signature, and permission rules in the plugin documentation.

Read [README.md](README.md) first for the catalog and trust scope.

## 1. Choose the target and ownership

A module belongs to exactly one package and at least one target:

| Target | Runtime | Typical module |
| --- | --- | --- |
| `python` | FastAPI, Agent loop, background tasks | service, tool, route contribution, lifecycle hook |
| `rust-server` | Rust server | server-side capability or generation host |
| `web` | Web renderer | renderer contribution or host bootstrap |
| `desktop-sidecar` | Electron sidecar | device capability or local runtime |
| `desktop-renderer` | Desktop renderer | renderer contribution or host bootstrap |

Keep the kernel boundary intact. Authentication, tenant/project authorization, database schema
authority, vault/credential grants, sandbox and process enforcement, generation leases,
publication receipts, and audit are not plugin capabilities. A module may observe or adapt those
surfaces, but it cannot replace their enforcement.

## 2. Write the module

A Python V2 module exports an `apply` callable with this shape. Rust, sidecar, and renderer
targets use the same manifest contract with target-specific entrypoints; see their package
READMEs for the native entrypoint form.

```python
from collections.abc import Mapping
from typing import Any

from src.infrastructure.plugins.v2.runtime_context import ContextV2


def apply_example_v2(context: ContextV2, config: Mapping[str, Any]) -> None:
    # Register effects through context.provide/require/on. Every registration is disposed
    # with the owning fiber; do not keep process-global registries.
    context.provide("service:example.capability", ExampleCapability(), label="example")
```

Rules for module authors. The runtime and contract gate enforce the contract, provider, and
lifecycle rules; the cross-package import rule is review-enforced until an import gate lands.

- Registrations are effects. Use `context.provide`, `context.require`, `context.on`, and the
  documented `ContextV2` extension points; return or register a disposer for everything.
- A module may only provide services and handle events declared in its contract. An undeclared
  provide is rejected before activation.
- A required service must have exactly one visible provider for its `(service, version, scope,
  isolation)` identity. Missing or ambiguous providers fail the candidate generation.
- `inject` is an alias-to-service map on the profile entry. Every declared requirement must have
  an alias; every alias must point at the exact required service. There is no optional service
  injection; model optional behavior as a separate profile entry instead.
- Use `isolate` only for services the contract declares. It selects a private provider realm for
  that service.
- The event dispatch mode is part of the contract. `waterfall` listeners delegate through the
  event pipeline; `serial`/`bail` listeners are decision points; `emit` listeners must not assume
  a return value.
- Do not import another package's `src.*` internals. Cross-module communication goes through a
  declared service or event.

## 3. Declare the manifest module

Add the module to the owning `config/plugin-manifests-v2/<plugin>.v2.json`:

```json
{
  "module_ref": "builtin://example-plugin/example-module",
  "entrypoint": "example_plugin.module:apply_example_v2",
  "artifact": {
    "digest": "sha256:<generated>",
    "source": "repo+python://example_plugin/module.py"
  },
  "targets": ["python"],
  "contract": {
    "services": {
      "provides": [{"service": "service:example.capability", "version": "1.0.0"}],
      "requires": []
    },
    "events": {"emits": [], "handles": []},
    "config_schema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "type": "object",
      "additionalProperties": false,
      "properties": {"enabled": {"type": "boolean"}},
      "required": ["enabled"]
    }
  },
  "contract_digest": "sha256:<generated>"
}
```

- `module_ref` is stable and unique. Use a `builtin://memstack/...` ref for repository modules;
  signed packages use their package-owned refs.
- `entrypoint` names the runtime callable or native symbol. The runtime verifies the manifest,
  generated catalog, artifact digest, and runtime definition before executing it.
- `contract.config_schema` is JSON Schema 2020-12. Do not put secrets or deployment credentials in
  config; use the credential/vault references instead. Use `x-memstack-management` only when a
  field is intentionally editable/public in the instance editor.
- `contract_digest` and `artifact.digest` are generated. Do not hand-write or copy them.

The template is at [template/plugin-template.v2.json.example](template/plugin-template.v2.json.example).

## 4. Add the profile entry

Add an ordered entry to the relevant profile, usually
`config/plugin-profiles/memstack-default.v2.yaml`, or to a bundle/profile layer for a signed
package:

```yaml
- entry_id: builtin-example-module
  parent_entry_id: runtime-generation-boundary
  plugin_ref: example-plugin
  module_ref: builtin://example-plugin/example-module
  enabled: true
  config:
    enabled: true
  inject: {}
  isolate: {}
  scope:
    kind: root
  permissions: []
  quotas: {}
  restart_policy: hot-generation
```

- `entry_id` is stable. Overlays (`tenant`, `project`, `session`) address it by id and must use
  `replace`/`disable` explicitly.
- `scope` is one of `root`, `tenant`, `project`, `session`; a provider must be visible to the
  scope of its consumer.
- `restart_policy` is `hot-generation` for modules that may be rebuilt in a new generation, or
  `process-boundary` for entries that cannot change without a process restart. A candidate that
  changes a process-boundary entry is rejected, not silently restarted.
- `permissions` and `quotas` are package/entry grants, not a substitute for runtime authorization.

## 5. Regenerate and verify

```bash
# Regenerate protocol DTOs, catalogs, graphs, fixtures, and profiles after a manifest change.
uv run python scripts/generate_plugin_protocol_v2.py

# After changing a repository artifact, refresh exactly the reviewed module's digest.
uv run python scripts/generate_plugin_protocol_v2.py --refresh-artifacts <module_ref>

# Contract completeness, generated artifact freshness, declared services/events, target catalog.
make plugin-v2-contract-gate

# Developer catalog (this directory's generated files).
make plugin-docs
make plugin-docs-check
```

Run the focused tests for the module and its target. A plugin change is not complete until the
candidate generation can activate, the required services resolve, and the target's preflight
accepts the entry.

## 6. Package README contract

Every published package should carry a README with these sections. The generated catalog is an
index, not a substitute for the package's own contract.

| Section | Must answer |
| --- | --- |
| Purpose | What capability does this package own, and what does it explicitly not own? |
| Public contract | Tools, commands, pages, services, events, config, scopes, and targets the package contributes. |
| Configuration | Every operator-visible field, its default, and its schema/volatility. Secrets stay in the credential seam. |
| Model-visible behavior | Any prompt, tool schema, or model-visible context the package adds; state whether it is durable/replayable. |
| Known limitations | Durable consumer-visible gaps and maintainer constraints; not a task backlog. |
| Upgrade, rollback, migration | ABI range, data migrations owned by the package, last-good behavior, and what an operator must do on failure. |

Use [template/README.template.md](template/README.template.md) as the starting point. The README
contract is currently a review convention, not a blocking gate; the contract gate and executable
tests remain the acceptance authority.

## 7. Common mistakes

- Moving a module to a new package without declaring its public services/events. A package that
  reaches into another package's `src.*` is not a plugin boundary.
- Treating `inject` as a convenience import. It is the runtime's exact provider selection; a
  missing provider fails the generation.
- Editing `shared/catalogs/*.json`, `shared/graphs/*.json`, or `shared/profiles/*.json` by hand.
  Regenerate them from manifests and profiles.
- Adding a tool/page/service to a signed package without updating its signed contribution
  declaration and permissions. The runtime checks the signature and the declared contribution,
  not the package README.
- Assuming an optional plugin can fail without affecting the host. The current candidate
  generation is all-or-nothing per target; see the review report for the proposed
  required/optional policy.

For the architecture rationale, comparison with DeepSeek Harness, and the phased improvement
plan, see
[deepseek-harness-architecture-review-2026-12-01.md](../../artifacts/deepseek-harness-architecture-review-2026-12-01.md).

## Built-in Workspace Planner preset

The root Profile contribution for `builtin:workspace-planner` can declare
`preset.max_tokens` and `preset.max_iterations`, bounded by the original
built-in defaults. The selected generation captures the preset when it
registers its Agent factory. A lease on the previous generation continues to
resolve its original defaults.

The preset does not grant tools, MCP access, spawning, or modify the system
prompt. It keeps the same Agent ID and tenant override precedence. Profiles
without this field use the existing built-in defaults after compilation
against the updated manifest. No other built-in Agent accepts this preset.

## Signed Agent event reads across runtime processes

The opt-in regression requires Docker and an existing local
`postgres:16-alpine` image. It starts private PostgreSQL on a random loopback
port and a separate fixture application process with the production HTTP
handlers and just the V2 event-query modules. It uses synthetic data and an
ephemeral publisher. No local or remote database URL is reused.

~~~bash
AGENT_EVENT_REMOTE_POSTGRES_TESTS=1 uv run pytest -q \
  src/tests/integration/test_signed_agent_event_remote_http.py
~~~

The test checks both command and legacy HTTP reads, exact release digests,
conversation and project authorization, and disabling the installation. OCI
worker negotiation and full application deployment are outside this fixture.
It does not switch the legacy routes to signed commands.

### Real OCI activation and rollback

Run the companion fixture with Docker, localhost registry support, and local
`registry:2`, `python:3.12.13-slim`, and `postgres:16-alpine` images:

~~~bash
AGENT_EVENT_OCI_DOCKER_TESTS=1 uv run pytest -q \
  src/tests/integration/test_signed_agent_event_oci_install.py
~~~

This builds the checked-in Agent worker, pushes to a disposable daemon-loopback
registry, and signs two QA releases pinned to the resulting immutable image
digest. Activation performs real MCP negotiation in the normal restricted
worker sandbox. The test invokes an actual OCI skill validation, verifies the
signed event reads in the separate application process, and rolls the active
release digest back. This verifies release-pointer rollback with one worker
image; it does not verify a production rollout or downgrade between binaries.

The fixture also demonstrates why the public route is not switched here:
a tenant admin with only a project viewer role can read the existing
conversation endpoint, but is not authorized to execute generic project
package commands. Preserve both policies; do not grant the project executor
role merely to make the old read work through the generic command API.
