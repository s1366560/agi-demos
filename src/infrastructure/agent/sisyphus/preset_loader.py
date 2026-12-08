"""Declarative YAML/JSON Agent Preset catalog and layered per-id patcher (P3-2).

Loads built-in agent presets from ``config/agent-presets/builtins.yaml`` and
supports deterministic Profile -> Tenant -> Project per-id patch overlays while
preserving the tenant runtime-config inheritance contract (``*_explicit`` flags
stay ``False`` unless explicitly overridden by a preset layer).
"""

from __future__ import annotations

import copy
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from datetime import UTC, datetime
from functools import lru_cache
from pathlib import Path
from typing import Any, cast

import yaml

from src.domain.model.agent.agent_definition import (
    MAX_ITERATIONS_EXPLICIT_METADATA_KEY,
    MAX_TOKENS_EXPLICIT_METADATA_KEY,
    TEMPERATURE_EXPLICIT_METADATA_KEY,
    Agent,
)
from src.domain.model.agent.agent_source import AgentSource
from src.domain.model.agent.subagent import AgentModel, AgentTrigger

REPO_ROOT = Path(__file__).resolve().parents[4]
BUILTIN_PRESETS_PATH = REPO_ROOT / "config" / "agent-presets" / "builtins.yaml"

_EXPLICIT_FLAG_BY_FIELD: dict[str, str] = {
    "temperature": TEMPERATURE_EXPLICIT_METADATA_KEY,
    "max_tokens": MAX_TOKENS_EXPLICIT_METADATA_KEY,
    "max_iterations": MAX_ITERATIONS_EXPLICIT_METADATA_KEY,
}


def builtin_metadata(values: Mapping[str, object]) -> dict[str, object]:
    """Return metadata defaults that make tenant runtime config authoritative."""
    return {
        TEMPERATURE_EXPLICIT_METADATA_KEY: False,
        MAX_TOKENS_EXPLICIT_METADATA_KEY: False,
        MAX_ITERATIONS_EXPLICIT_METADATA_KEY: False,
        **dict(values),
    }


def _empty_str_dict() -> dict[str, str]:
    return {}


def _empty_obj_dict() -> dict[str, object]:
    return {}


@dataclass(frozen=True, kw_only=True)
class AgentPresetDefinition:
    """Immutable declarative definition of an agent preset."""

    id: str
    name: str
    display_name: str
    system_prompt: str
    trigger_description: str
    trigger_keywords: tuple[str, ...] = ()
    model: AgentModel = AgentModel.INHERIT
    temperature: float = 0.2
    max_tokens: int = 8192
    max_iterations: int = 20
    allowed_tools: tuple[str, ...] = ("*",)
    allowed_skills: tuple[str, ...] = ()
    allowed_mcp_servers: tuple[str, ...] = ()
    can_spawn: bool = False
    max_spawn_depth: int = 0
    agent_to_agent_enabled: bool = False
    discoverable: bool = False
    enabled: bool = True
    isolate: Mapping[str, str] = field(default_factory=_empty_str_dict)
    metadata: Mapping[str, object] = field(default_factory=_empty_obj_dict)

    def to_agent(
        self,
        *,
        tenant_id: str,
        project_id: str | None = None,
        now: datetime | None = None,
    ) -> Agent:
        """Materialize a domain ``Agent`` inheriting tenant runtime settings by default."""
        ts = now or datetime.now(UTC)
        merged_meta = builtin_metadata(self.metadata)
        if self.isolate:
            merged_meta["preset_isolate"] = dict(self.isolate)
        return Agent(
            id=self.id,
            tenant_id=tenant_id,
            project_id=project_id,
            name=self.name,
            display_name=self.display_name,
            system_prompt=self.system_prompt,
            trigger=AgentTrigger(
                description=self.trigger_description,
                keywords=list(self.trigger_keywords),
            ),
            model=self.model,
            temperature=self.temperature,
            max_tokens=self.max_tokens,
            max_iterations=self.max_iterations,
            allowed_tools=list(self.allowed_tools),
            allowed_skills=list(self.allowed_skills),
            allowed_mcp_servers=list(self.allowed_mcp_servers),
            can_spawn=self.can_spawn,
            max_spawn_depth=self.max_spawn_depth,
            agent_to_agent_enabled=self.agent_to_agent_enabled,
            discoverable=self.discoverable,
            source=AgentSource.BUILTIN,
            enabled=self.enabled,
            created_at=ts,
            updated_at=ts,
            metadata=merged_meta,
        )


def _parse_model(raw: object) -> AgentModel:
    if isinstance(raw, AgentModel):
        return raw
    if isinstance(raw, str):
        for member in AgentModel:
            if raw in (member.value, member.name):
                return member
    raise ValueError(f"Unsupported agent preset model: {raw!r}")


def _parse_preset_dict(raw: Mapping[str, Any]) -> AgentPresetDefinition:
    trigger_obj: Any = raw.get("trigger") or {}
    if not isinstance(trigger_obj, Mapping):
        raise ValueError(f"Preset {raw.get('id')!r} trigger must be a mapping")
    trigger_raw = cast("Mapping[str, Any]", trigger_obj)

    isolate_obj: Any = raw.get("isolate") or {}
    if not isinstance(isolate_obj, Mapping):
        raise ValueError(f"Preset {raw.get('id')!r} isolate must be a mapping")
    isolate_raw = cast("Mapping[str, Any]", isolate_obj)

    metadata_obj: Any = raw.get("metadata") or {}
    if not isinstance(metadata_obj, Mapping):
        raise ValueError(f"Preset {raw.get('id')!r} metadata must be a mapping")
    metadata_raw = cast("Mapping[str, object]", metadata_obj)

    keywords_raw = cast("Sequence[Any]", trigger_raw.get("keywords", ()))
    return AgentPresetDefinition(
        id=str(raw["id"]),
        name=str(raw["name"]),
        display_name=str(raw["display_name"]),
        system_prompt=str(raw["system_prompt"]),
        trigger_description=str(trigger_raw.get("description", "")),
        trigger_keywords=tuple(str(k) for k in keywords_raw),
        model=_parse_model(raw.get("model", AgentModel.INHERIT.value)),
        temperature=float(raw.get("temperature", 0.2)),
        max_tokens=int(raw.get("max_tokens", 8192)),
        max_iterations=int(raw.get("max_iterations", 20)),
        allowed_tools=tuple(str(t) for t in raw.get("allowed_tools", ())),
        allowed_skills=tuple(str(s) for s in raw.get("allowed_skills", ())),
        allowed_mcp_servers=tuple(str(m) for m in raw.get("allowed_mcp_servers", ())),
        can_spawn=bool(raw.get("can_spawn", False)),
        max_spawn_depth=int(raw.get("max_spawn_depth", 0)),
        agent_to_agent_enabled=bool(raw.get("agent_to_agent_enabled", False)),
        discoverable=bool(raw.get("discoverable", False)),
        enabled=bool(raw.get("enabled", True)),
        isolate={str(k): str(v) for k, v in isolate_raw.items()},
        metadata=dict(metadata_raw),
    )


@lru_cache(maxsize=4)
def _load_raw_builtin_presets(path: Path = BUILTIN_PRESETS_PATH) -> tuple[dict[str, Any], ...]:
    raw_doc: Any = yaml.safe_load(path.read_text(encoding="utf-8"))
    if not isinstance(raw_doc, Mapping):
        raise ValueError(f"Invalid agent preset catalog at {path}")
    doc = cast("Mapping[str, Any]", raw_doc)
    if doc.get("schema_version") != 1:
        raise ValueError(f"Invalid agent preset catalog at {path}")
    raw_presets: object = doc.get("presets")
    if not isinstance(raw_presets, list) or not raw_presets:
        raise ValueError(f"Agent preset catalog {path} must define a non-empty presets list")
    presets = cast("list[object]", raw_presets)
    out: list[dict[str, Any]] = []
    seen: set[str] = set()
    for item in presets:
        if not isinstance(item, Mapping):
            raise ValueError(f"Invalid preset entry in {path}")
        entry = cast("Mapping[str, Any]", item)
        preset_id_obj = entry.get("id")
        if not isinstance(preset_id_obj, str):
            raise ValueError(f"Invalid preset entry in {path}")
        if preset_id_obj in seen:
            raise ValueError(f"Duplicate preset id '{preset_id_obj}' in {path}")
        seen.add(preset_id_obj)
        out.append(dict(entry))
    return tuple(out)


_SCALAR_PATCH_FIELDS = (
    "display_name",
    "model",
    "can_spawn",
    "max_spawn_depth",
    "agent_to_agent_enabled",
    "discoverable",
    "enabled",
)
_LIST_PATCH_FIELDS = ("allowed_tools", "allowed_skills", "allowed_mcp_servers")


def _apply_prompt_and_lists(merged: dict[str, Any], patch: Mapping[str, Any]) -> None:
    if "system_prompt" in patch:
        merged["system_prompt"] = str(patch["system_prompt"])
    if "system_prompt_append" in patch:
        suffix = str(patch["system_prompt_append"]).strip()
        if suffix:
            merged["system_prompt"] = f"{merged['system_prompt'].rstrip()}\n\n{suffix}"
    for list_field in _LIST_PATCH_FIELDS:
        if list_field in patch:
            raw_list: object = patch[list_field]
            if not isinstance(raw_list, list):
                raise ValueError(f"Preset patch field '{list_field}' must be a list")
            merged[list_field] = list(cast("list[object]", raw_list))


def _apply_mapping_patches(
    merged: dict[str, Any], meta: dict[str, object], patch: Mapping[str, Any]
) -> None:
    if "isolate" in patch:
        iso_obj: Any = patch["isolate"]
        if not isinstance(iso_obj, Mapping):
            raise ValueError("Preset patch field 'isolate' must be a mapping")
        iso_patch = cast("Mapping[str, Any]", iso_obj)
        existing_iso = dict(merged.get("isolate") or {})
        existing_iso.update({str(k): str(v) for k, v in iso_patch.items()})
        merged["isolate"] = existing_iso
    if "metadata" in patch:
        meta_obj: Any = patch["metadata"]
        if not isinstance(meta_obj, Mapping):
            raise ValueError("Preset patch field 'metadata' must be a mapping")
        meta.update(dict(cast("Mapping[str, object]", meta_obj)))


def _apply_patch_entry(base: dict[str, Any], patch: Mapping[str, Any]) -> dict[str, Any]:
    merged = copy.deepcopy(base)
    meta: dict[str, object] = dict(merged.get("metadata") or {})

    for scalar in _SCALAR_PATCH_FIELDS:
        if scalar in patch:
            merged[scalar] = patch[scalar]
    for field_name, explicit_key in _EXPLICIT_FLAG_BY_FIELD.items():
        if field_name in patch:
            merged[field_name] = patch[field_name]
            meta[explicit_key] = True

    _apply_prompt_and_lists(merged, patch)
    _apply_mapping_patches(merged, meta, patch)
    merged["metadata"] = meta
    return merged


def load_builtin_presets(
    *,
    override_layers: Sequence[Mapping[str, Mapping[str, Any]]] = (),
    presets_path: Path = BUILTIN_PRESETS_PATH,
) -> tuple[AgentPresetDefinition, ...]:
    """Load built-in presets and apply ordered per-id override layers (Profile -> Tenant -> Project)."""
    by_id: dict[str, dict[str, Any]] = {
        str(item["id"]): copy.deepcopy(item)
        for item in _load_raw_builtin_presets(presets_path)
    }
    for layer in override_layers:
        for preset_id, patch in layer.items():
            if preset_id not in by_id:
                raise ValueError(f"Override layer references unknown builtin preset id '{preset_id}'")
            by_id[preset_id] = _apply_patch_entry(by_id[preset_id], patch)
    return tuple(_parse_preset_dict(raw) for raw in by_id.values())


def get_builtin_preset(
    preset_id: str,
    *,
    override_layers: Sequence[Mapping[str, Mapping[str, Any]]] = (),
    presets_path: Path = BUILTIN_PRESETS_PATH,
) -> AgentPresetDefinition | None:
    """Resolve one built-in preset by exact id with optional layered overrides."""
    for preset in load_builtin_presets(override_layers=override_layers, presets_path=presets_path):
        if preset.id == preset_id:
            return preset
    return None
