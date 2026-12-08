"""Read-only, config-value-free view of a compiled plugin profile."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import asdict, dataclass
from typing import Any

from src.domain.model.plugins.generated_v2 import (
    BundleManifestV2,
    DataPlaneTargetV2,
    DesiredBundleSetV2,
    PluginManifestV2,
    ProfileEntryV2,
    ProfileSnapshotV2,
    ProfileSourceV2,
    ScopeV2,
)

from .composer import ProfileDocumentV2, compose_profile_v2
from .layer_composer import compose_profile_sources_v2
from .protocol import canonical_json_v2
from .runtime import LoaderV2
from .runtime_contracts import resolve_entry_service_provider_v2


@dataclass(frozen=True, kw_only=True)
class ProfileInspectionInputV2:
    """Compiled facts and their ordered composition provenance."""

    snapshot: ProfileSnapshotV2
    layers: tuple[dict[str, Any], ...] = ()
    target_scope: ScopeV2 | None = None


def inspectable_profile_v2(
    document: ProfileDocumentV2,
    manifests: Mapping[str, PluginManifestV2],
    *,
    generation: int,
) -> ProfileInspectionInputV2:
    snapshot = compose_profile_v2(document, manifests, generation=generation)
    return ProfileInspectionInputV2(
        snapshot=snapshot,
        layers=(
            {
                "kind": "profile",
                "source_id": document.profile_id,
                "added_entry_ids": [entry.entry_id for entry in document.entries],
            },
            *(
                {
                    "kind": "profile-patch",
                    "source_id": document.profile_id,
                    "operation": "remove" if patch.remove else "replace",
                    "target_entry_id": patch.target,
                }
                for patch in document.patches
            ),
        ),
    )


def inspectable_layered_profile_v2(
    *,
    desired: DesiredBundleSetV2,
    source: ProfileSourceV2,
    bundles: tuple[BundleManifestV2, ...],
    scope: ScopeV2,
) -> ProfileInspectionInputV2:
    result = compose_profile_sources_v2(
        desired_set=desired, profile_source=source, bundles=bundles, scope=scope
    )
    snapshot = compose_profile_v2(
        result.document,
        {manifest.plugin_id: manifest for manifest in result.manifests},
        generation=result.desired_set_revision,
    )
    return ProfileInspectionInputV2(
        snapshot=snapshot,
        target_scope=result.target_scope,
        layers=tuple(asdict(layer) for layer in result.layer_provenance),
    )


def describe_profile_v2(
    profile: ProfileInspectionInputV2, target: DataPlaneTargetV2
) -> dict[str, Any]:
    """Use the loader's preflight without attesting artifacts or invoking code."""
    snapshot = profile.snapshot
    plan = LoaderV2(target=target).plan(snapshot)
    positions = {entry_id: position for position, entry_id in enumerate(plan.start_order)}
    modules = {
        (manifest.plugin_id, module.module_ref): (manifest, module)
        for manifest in snapshot.manifests
        for module in manifest.modules
    }
    rows: list[dict[str, Any]] = []
    for entry in snapshot.entries:
        manifest, module = modules[(entry.plugin_ref, entry.module_ref)]
        targeted = target in module.targets
        providers: dict[str, dict[str, str]] = {}
        if entry.entry_id in positions:
            for requirement in module.contract.services.requires:
                providers[requirement.alias] = {
                    "service": requirement.service,
                    "version": requirement.version,
                    "entry_id": resolve_entry_service_provider_v2(
                        plan.entries,
                        plan.modules,
                        entry_id=entry.entry_id,
                        service=requirement.service,
                        version=requirement.version,
                        scope=entry.scope,
                        isolate=entry.isolate,
                    ),
                }
        rows.append(
            {
                "entry_id": entry.entry_id,
                "parent_entry_id": entry.parent_entry_id,
                "plugin_ref": entry.plugin_ref,
                "plugin_version": manifest.version,
                "trust": manifest.trust,
                "module_ref": entry.module_ref,
                "contract_digest": module.contract_digest,
                "artifact_digest": module.artifact.digest,
                "targets": module.targets,
                "scope": asdict(entry.scope),
                "enabled": entry.enabled,
                "state": ("enabled" if entry.enabled else "disabled")
                if targeted
                else "not-targeted",
                "start_index": positions.get(entry.entry_id),
                "providers": providers,
                "restart_policy": entry.restart_policy,
                "permissions": entry.permissions,
                "config_keys": sorted(entry.config),
            }
        )
    return {
        "format_version": 1,
        "profile_id": snapshot.profile_id,
        "generation": snapshot.generation,
        "digest": snapshot.digest,
        "target": target,
        "target_scope": asdict(profile.target_scope) if profile.target_scope is not None else None,
        "layers": profile.layers,
        "start_order": plan.start_order,
        "entries": rows,
    }


def _config_changes(before: ProfileEntryV2, after: ProfileEntryV2) -> list[str]:
    keys = before.config.keys() | after.config.keys()
    return sorted(
        key
        for key in keys
        if key not in before.config
        or key not in after.config
        or canonical_json_v2(before.config[key]) != canonical_json_v2(after.config[key])
    )


def diff_profile_v2(
    before: ProfileInspectionInputV2,
    after: ProfileInspectionInputV2,
    target: DataPlaneTargetV2,
) -> dict[str, Any]:
    """Describe composition changes without emitting previous or proposed config values."""
    old_plan = describe_profile_v2(before, target)
    new_plan = describe_profile_v2(after, target)
    old_rows = {row["entry_id"]: row for row in old_plan["entries"]}
    new_rows = {row["entry_id"]: row for row in new_plan["entries"]}
    old_entries = {entry.entry_id: entry for entry in before.snapshot.entries}
    new_entries = {entry.entry_id: entry for entry in after.snapshot.entries}
    changed = []
    for entry_id in sorted(old_rows.keys() & new_rows.keys()):
        previous, current = old_rows[entry_id], new_rows[entry_id]
        previous_entry, current_entry = old_entries[entry_id], new_entries[entry_id]
        fields = {key for key in previous if previous[key] != current[key]} - {
            "config_keys",
            "start_index",
        }
        config_fields = _config_changes(previous_entry, current_entry)
        if config_fields:
            fields.add("config")
        for field in ("inject", "isolate", "quotas"):
            if getattr(previous_entry, field) != getattr(current_entry, field):
                fields.add(field)
        if fields:
            changed.append(
                {
                    "entry_id": entry_id,
                    "fields": sorted(fields),
                    "config_keys_changed": config_fields,
                }
            )
    return {
        "format_version": 1,
        "target": target,
        "before_digest": before.snapshot.digest,
        "after_digest": after.snapshot.digest,
        "before_profile_id": before.snapshot.profile_id,
        "after_profile_id": after.snapshot.profile_id,
        "before_generation": before.snapshot.generation,
        "after_generation": after.snapshot.generation,
        "declaration_order_changed": tuple(old_rows) != tuple(new_rows),
        "added": sorted(new_rows.keys() - old_rows.keys()),
        "removed": sorted(old_rows.keys() - new_rows.keys()),
        "changed": changed,
        "layers_changed": (
            old_plan["layers"] != new_plan["layers"] if before.layers and after.layers else None
        ),
        "start_order_changed": old_plan["start_order"] != new_plan["start_order"],
    }
