# Inspect a plugin profile before applying it

Composition plans are useful when replacing a provider, moving a module to another
target, or debugging a Bundle/Profile overlay. This is an **offline inspection tool**:
it reads only the input documents, reuses the V2 composer and the Python loader's
static preflight, and writes JSON to stdout. It does not attest artifacts, authorize
an installation, load plugin code, start services, or publish a generation.

Run commands from the repository root:

~~~bash
uv run python -m scripts.inspect_plugin_profile_v2 plan \
  --profile config/plugin-profiles/memstack-default.v2.yaml

uv run python -m scripts.inspect_plugin_profile_v2 diff \
  --profile /path/to/proposed-profile.yaml \
  --against-profile config/plugin-profiles/memstack-default.v2.yaml
~~~

A plan shows the composed digest, declaration order, static start order for
the selected target, enabled/disabled/not-targeted entries, effective providers
by injection alias, and ordered source operations. Defaults are the built-in
kernel manifest, generation 1 and the Python target. Use repeatable
~~~text
--manifest FILE
~~~
for a profile that references other manifests, and
~~~text
--target {python,rust-server,web,desktop-sidecar,desktop-renderer}
~~~
to select another target. For non-Python targets the order is a static projection
of the contracts, not evidence that another runtime has started.

To examine a layered composition, give it the same immutable inputs as the
scope-specific composer. Bundle ordering comes from the desired set, not from
the order of the flags. Layers outside the selected scope are not reported.

~~~bash
uv run python -m scripts.inspect_plugin_profile_v2 plan \
  --desired-set desired.json --profile-source profile-source.json \
  --bundle base.json --bundle product.json \
  --tenant tenant-a --project project-a
~~~

A diff reports added, removed and changed entries, changed configuration keys
without their values, whether load order changed, and both snapshot digests.
Use repeatable `--against-manifest` flags when the older flat profile has
different manifests. To compare against a **local v2 snapshot file**, use
`--against-snapshot` instead of `--against-profile`. A snapshot does not carry
layer history, so `layers_changed` is null when provenance is unavailable.
The tool does not read a live deployment.

Output includes logical plugin and scope IDs, declared permission names and
configuration **key names**. Do not put secrets in names or IDs. Failures print
a stable diagnostic code without echoing invalid configuration values. A valid
plan is not an apply receipt: signature, trust, runtime initialization, and
generation publication gates are unchanged.

## Generated QA contribution pilot

The two fixed native-knowledge QA profiles are authored in
[config/plugin-sources](../../config/plugin-sources). Their source names the
exact existing entry and the QA contract. The compiler expands the closed entry
from the production target-host definition and writes only the registered QA
contributions. Attempts to change the target entry, widen its authority, or
derive a QA contribution from an already enabled product entry fail.

~~~bash
uv run python -m scripts.generate_plugin_profile_sources_v2
uv run python -m scripts.generate_plugin_profile_sources_v2 --check
~~~

The normal protocol generator runs this source check before checking snapshots.
Both runtime contributions still use the strict V2 profile format. The product
default, cloud QA contribution, and existing qualification guards are unchanged.
