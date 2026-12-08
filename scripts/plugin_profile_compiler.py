#!/usr/bin/env python3
"""Declarative plugin profile source compiler and inspection CLI (P3-1).

Compiles concise `config/plugin-sources/*.source.yaml` files (base profile +
`failure_policies` + per-entry `patches`) into canonical v2 profile YAML, and
provides DSH-style inspection commands:

  - `plan <source.yaml>`: structured add/modify/disable/policy plan vs target
  - `diff <source.yaml>`: unified diff vs current target profile YAML
  - `dump-config <source.yaml>`: print resolved compiled YAML or JSON
  - `dump-config-schema`: extract combined module config schemas + volatile keys
  - `validate <source.yaml>`: validate entry IDs, failure policies, and patches
"""

from __future__ import annotations

import argparse
import copy
import difflib
import json
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import yaml

REPO_ROOT = Path(__file__).resolve().parents[1]
CATALOG_REL_PATH = Path("shared/catalogs/plugin-module-catalog.v2.json")
VALID_FAILURE_POLICIES = frozenset({"required", "optional"})
VOLATILE_SCHEMA_EXTENSION_KEY = "x-memstack-volatile"


@dataclass(frozen=True, kw_only=True)
class ProfilePlan:
    source_id: str
    target_output: str
    added_entries: tuple[str, ...]
    modified_entries: tuple[str, ...]
    removed_entries: tuple[str, ...]
    optional_entries: tuple[str, ...]
    total_entries: int

    def to_dict(self) -> dict[str, Any]:
        return {
            "source_id": self.source_id,
            "target_output": self.target_output,
            "added_entries": list(self.added_entries),
            "modified_entries": list(self.modified_entries),
            "removed_entries": list(self.removed_entries),
            "optional_entries": list(self.optional_entries),
            "total_entries": self.total_entries,
        }


def load_yaml(path: Path) -> dict[str, Any]:
    raw = yaml.safe_load(path.read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
        raise ValueError(f"Expected YAML mapping in {path}")
    return raw


def _resolve_path(raw: str, root: Path) -> Path:
    candidate = Path(raw)
    return candidate if candidate.is_absolute() else (root / candidate)


def _apply_merge_patch(
    source_path: Path,
    entry_id: str,
    patch: dict[str, Any],
    by_id: dict[str, dict[str, Any]],
) -> None:
    target_entry = by_id.get(entry_id)
    if target_entry is None:
        raise ValueError(f"{source_path}: unknown entry_id '{entry_id}' in merge patch")
    if "enabled" in patch:
        target_entry["enabled"] = bool(patch["enabled"])
    if "config" in patch:
        if not isinstance(patch["config"], dict):
            raise ValueError(f"{source_path}: config patch for '{entry_id}' must be dict")
        target_entry.setdefault("config", {}).update(copy.deepcopy(patch["config"]))
    for scalar in ("restart_policy", "parent_entry_id"):
        if scalar in patch:
            target_entry[scalar] = patch[scalar]


def _apply_single_patch(
    source_path: Path,
    idx: int,
    patch: object,
    entries: list[dict[str, Any]],
    by_id: dict[str, dict[str, Any]],
) -> None:
    if not isinstance(patch, dict):
        raise ValueError(f"{source_path}: patch[{idx}] must be a mapping")
    entry_id = patch.get("entry_id")
    if not isinstance(entry_id, str) or not entry_id.strip():
        raise ValueError(f"{source_path}: patch[{idx}] missing entry_id")
    op = patch.get("op", "merge")
    if op == "remove":
        if entry_id not in by_id:
            raise ValueError(f"{source_path}: cannot remove unknown entry_id '{entry_id}'")
        entries[:] = [e for e in entries if e.get("entry_id") != entry_id]
        by_id.pop(entry_id, None)
    elif op == "add":
        if entry_id in by_id:
            raise ValueError(f"{source_path}: cannot add duplicate entry_id '{entry_id}'")
        entry_payload = copy.deepcopy(patch.get("entry"))
        if not isinstance(entry_payload, dict):
            raise ValueError(f"{source_path}: add patch for '{entry_id}' requires 'entry' map")
        entry_payload["entry_id"] = entry_id
        entries.append(entry_payload)
        by_id[entry_id] = entry_payload
    elif op == "merge":
        _apply_merge_patch(source_path, entry_id, patch, by_id)
    else:
        raise ValueError(f"{source_path}: unsupported patch op '{op}' for '{entry_id}'")


def _parse_failure_policies(
    source_path: Path,
    raw_policies: object,
    by_id: dict[str, dict[str, Any]],
) -> dict[str, str]:
    if not isinstance(raw_policies, dict):
        raise ValueError(f"{source_path}: failure_policies must be a mapping")
    failure_policies: dict[str, str] = {}
    for entry_id, policy in raw_policies.items():
        if entry_id not in by_id:
            raise ValueError(
                f"{source_path}: failure_policies references unknown entry_id '{entry_id}'"
            )
        if policy not in VALID_FAILURE_POLICIES:
            raise ValueError(
                f"{source_path}: invalid failure_policy '{policy}' for '{entry_id}' "
                f"(expected one of {sorted(VALID_FAILURE_POLICIES)})"
            )
        failure_policies[entry_id] = policy
    return failure_policies


def compile_source(
    source_path: Path,
    *,
    root: Path = REPO_ROOT,
) -> tuple[dict[str, Any], dict[str, str]]:
    """Compile a declarative source YAML into `(compiled_profile, failure_policies)`."""
    source = load_yaml(source_path)
    if source.get("schema_version") != 2:
        raise ValueError(f"{source_path}: schema_version must be 2")

    extends_raw = source.get("extends")
    if not isinstance(extends_raw, str) or not extends_raw.strip():
        raise ValueError(f"{source_path}: extends base profile path is required")
    base_path = _resolve_path(extends_raw, root)
    compiled = copy.deepcopy(load_yaml(base_path))

    profile = compiled.get("profile")
    if not isinstance(profile, dict) or not isinstance(profile.get("entries"), list):
        raise ValueError(f"{base_path}: base profile must contain profile.entries list")

    entries: list[dict[str, Any]] = profile["entries"]
    by_id: dict[str, dict[str, Any]] = {
        entry["entry_id"]: entry for entry in entries if isinstance(entry.get("entry_id"), str)
    }

    patches = source.get("patches") or []
    if not isinstance(patches, list):
        raise ValueError(f"{source_path}: patches must be a list")
    for idx, patch in enumerate(patches):
        _apply_single_patch(source_path, idx, patch, entries, by_id)

    failure_policies = _parse_failure_policies(
        source_path, source.get("failure_policies") or {}, by_id
    )
    return compiled, failure_policies


def build_plan(source_path: Path, *, root: Path = REPO_ROOT) -> ProfilePlan:
    source = load_yaml(source_path)
    compiled, failure_policies = compile_source(source_path, root=root)
    target_rel = str(source.get("target_output") or source["extends"])
    target_path = _resolve_path(target_rel, root)
    current = load_yaml(target_path) if target_path.exists() else {"profile": {"entries": []}}

    cur_map = {e["entry_id"]: e for e in current.get("profile", {}).get("entries", [])}
    new_map = {e["entry_id"]: e for e in compiled.get("profile", {}).get("entries", [])}

    added = tuple(sorted(k for k in new_map if k not in cur_map))
    removed = tuple(sorted(k for k in cur_map if k not in new_map))
    modified = tuple(sorted(k for k in new_map if k in cur_map and new_map[k] != cur_map[k]))
    optional = tuple(sorted(k for k, p in failure_policies.items() if p == "optional"))

    return ProfilePlan(
        source_id=str(source.get("source_id", source_path.stem)),
        target_output=target_rel,
        added_entries=added,
        modified_entries=modified,
        removed_entries=removed,
        optional_entries=optional,
        total_entries=len(new_map),
    )


def build_unified_diff(source_path: Path, *, root: Path = REPO_ROOT) -> str:
    source = load_yaml(source_path)
    compiled, _ = compile_source(source_path, root=root)
    target_rel = str(source.get("target_output") or source["extends"])
    target_path = _resolve_path(target_rel, root)
    current = load_yaml(target_path) if target_path.exists() else {}
    cur_text = yaml.safe_dump(current, sort_keys=False).splitlines(keepends=True)
    new_text = yaml.safe_dump(compiled, sort_keys=False).splitlines(keepends=True)
    return "".join(
        difflib.unified_diff(
            cur_text,
            new_text,
            fromfile=f"current/{target_rel}",
            tofile=f"compiled/{target_rel}",
        )
    )


def dump_config_schema(*, root: Path = REPO_ROOT) -> dict[str, Any]:
    """Extract per-module config JSON schemas and volatile field inventory from the v2 catalog."""
    catalog_path = root / CATALOG_REL_PATH
    catalog = json.loads(catalog_path.read_text(encoding="utf-8"))
    modules_out: dict[str, Any] = {}
    for module in catalog.get("modules", []):
        module_ref = module["module_ref"]
        schema = module.get("contract", {}).get("config_schema", {})
        props = schema.get("properties", {}) if isinstance(schema, dict) else {}
        volatile_keys = sorted(
            k
            for k, v in props.items()
            if isinstance(v, dict) and v.get(VOLATILE_SCHEMA_EXTENSION_KEY) is True
        )
        modules_out[module_ref] = {
            "plugin_id": module.get("plugin_id"),
            "targets": module.get("targets", []),
            "volatile_keys": volatile_keys,
            "config_schema": schema,
        }
    return {
        "schema_version": catalog.get("schema_version", 2),
        "module_count": len(modules_out),
        "modules": modules_out,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="MemStack v2 plugin profile source compiler")
    sub = parser.add_subparsers(dest="command", required=True)

    for cmd in ("plan", "diff", "validate"):
        p = sub.add_parser(cmd)
        p.add_argument("source", type=Path)

    p_dump = sub.add_parser("dump-config")
    p_dump.add_argument("source", type=Path)
    p_dump.add_argument("--format", choices=("yaml", "json"), default="json")

    sub.add_parser("dump-config-schema")

    args = parser.parse_args(argv)
    if args.command == "dump-config-schema":
        print(json.dumps(dump_config_schema(), indent=2, sort_keys=True))
        return 0

    source_path = args.source if args.source.is_absolute() else (REPO_ROOT / args.source)
    if args.command == "validate":
        compiled, policies = compile_source(source_path)
        entries = compiled["profile"]["entries"]
        print(
            json.dumps(
                {
                    "valid": True,
                    "entries": len(entries),
                    "optional_entries": sorted(k for k, v in policies.items() if v == "optional"),
                }
            )
        )
        return 0
    if args.command == "plan":
        print(json.dumps(build_plan(source_path).to_dict(), indent=2, sort_keys=True))
        return 0
    if args.command == "diff":
        diff_text = build_unified_diff(source_path)
        if diff_text:
            print(diff_text, end="")
        return 0
    if args.command == "dump-config":
        compiled, policies = compile_source(source_path)
        payload = {"compiled": compiled, "failure_policies": policies}
        if args.format == "yaml":
            print(yaml.safe_dump(payload, sort_keys=False), end="")
        else:
            print(json.dumps(payload, indent=2))
        return 0
    return 1


if __name__ == "__main__":
    sys.exit(main())
