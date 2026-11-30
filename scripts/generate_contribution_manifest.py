#!/usr/bin/env python3
"""Generate contribution-manifest types from the authoritative JSON Schema."""

from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
SCHEMA_PATH = ROOT / "shared/schemas/plugins/contributions.schema.json"
PYTHON_PATH = (
    ROOT / "sdk/memstack-plugin-sdk/src/memstack_plugin_sdk/generated_contributions.py"
)
PYTHON_SLOTS_PATH = ROOT / "src/domain/ports/plugins/generated_ui_slots.py"
TYPESCRIPT_PATH = ROOT / "sdk/memstack-plugin-sdk/src/generatedContributions.ts"
TYPESCRIPT_SLOTS_PATH = ROOT / "agi-stack/packages/plugin-slots/src/generatedSlotKind.ts"
RUST_PATH = ROOT / "agi-stack/crates/plugin-host/src/contributions.rs"


def _schema() -> dict[str, Any]:
    return json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))


def _digest(payload: dict[str, Any]) -> str:
    raw = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode()
    return hashlib.sha256(raw).hexdigest()


def _defs(schema: dict[str, Any]) -> dict[str, Any]:
    return schema["$defs"]


def _ref_name(value: str) -> str:
    prefix = "#/$defs/"
    if not value.startswith(prefix):
        raise ValueError(f"unsupported schema reference: {value}")
    return value.removeprefix(prefix)


def _enum_member(value: str) -> str:
    return value.replace("-", "_").replace(".", "_").upper()


def _pascal(name: str) -> str:
    cleaned = name.replace("-", " ").replace(".", " ").replace("_", " ")
    return "".join(part[:1].upper() + part[1:] for part in cleaned.split() if part)


def _enum_values(defn: dict[str, Any]) -> list[str] | None:
    values = defn.get("enum")
    if defn.get("type") == "string" and isinstance(values, list):
        return [str(item) for item in values]
    return None


def _mapping(defn: dict[str, Any]) -> bool:
    return defn.get("type") == "object" and "properties" not in defn


def _python_type(defn: dict[str, Any], defs: dict[str, Any]) -> str:
    if "$ref" in defn:
        name = _ref_name(defn["$ref"])
        target = defs[name]
        if _enum_values(target) is not None or "properties" in target:
            return name
        return _python_type(target, defs)
    if "const" in defn:
        return f'Literal["{defn["const"]}"]'
    kind = defn.get("type")
    if kind == "string":
        return "str"
    if kind == "integer":
        return "int"
    if kind == "boolean":
        return "bool"
    if kind == "array":
        return f"tuple[{_python_type(defn['items'], defs)}, ...]"
    if kind == "object" and _mapping(defn):
        return "Mapping[str, Any]"
    raise ValueError(f"unsupported Python schema: {defn}")


def _ts_type(defn: dict[str, Any], defs: dict[str, Any]) -> str:
    if "$ref" in defn:
        name = _ref_name(defn["$ref"])
        target = defs[name]
        if _enum_values(target) is not None or "properties" in target:
            return name
        return _ts_type(target, defs)
    if "const" in defn:
        return json.dumps(defn["const"])
    kind = defn.get("type")
    if kind == "string":
        return "string"
    if kind == "integer":
        return "number"
    if kind == "boolean":
        return "boolean"
    if kind == "array":
        return f"readonly {_ts_type(defn['items'], defs)}[]"
    if kind == "object" and _mapping(defn):
        return "Readonly<Record<string, unknown>>"
    raise ValueError(f"unsupported TypeScript schema: {defn}")


def _rust_type(defn: dict[str, Any], defs: dict[str, Any]) -> str:
    if "$ref" in defn:
        name = _ref_name(defn["$ref"])
        target = defs[name]
        if _enum_values(target) is not None or "properties" in target:
            return name
        return _rust_type(target, defs)
    if "const" in defn:
        return "String"
    kind = defn.get("type")
    if kind == "string":
        return "String"
    if kind == "integer":
        return "i64"
    if kind == "boolean":
        return "bool"
    if kind == "array":
        return f"Vec<{_rust_type(defn['items'], defs)}>"
    if kind == "object" and _mapping(defn):
        return "serde_json::Map<String, serde_json::Value>"
    raise ValueError(f"unsupported Rust schema: {defn}")


def _python(schema: dict[str, Any], digest: str) -> str:
    defs = _defs(schema)
    lines = [
        "# Generated from shared/schemas/plugins/contributions.schema.json.",
        f"# Schema SHA-256: {digest}",
        "# Do not edit by hand; run scripts/generate_contribution_manifest.py.",
        "",
        "from __future__ import annotations",
        "",
        "from dataclasses import dataclass",
        "from enum import StrEnum",
        "from typing import TYPE_CHECKING",
        "",
        "if TYPE_CHECKING:",
        "    from collections.abc import Mapping",
        "    from typing import Any, Literal",
        "",
        "",
    ]
    for name, defn in defs.items():
        values = _enum_values(defn)
        if values is None:
            continue
        lines.append(f"class {name}(StrEnum):")
        for value in values:
            lines.append(f"    {_enum_member(value)} = {json.dumps(value)}")
        lines.append("")
        lines.append("")
    for name, defn in defs.items():
        if "properties" not in defn:
            continue
        required = set(defn.get("required", []))
        lines.append("@dataclass(frozen=True, kw_only=True)")
        lines.append(f"class {name}:")
        for field, field_schema in defn["properties"].items():
            typed = _python_type(field_schema, defs)
            if field not in required:
                typed = f"{typed} | None = None"
            lines.append(f"    {field}: {typed}")
        lines.append("")
        lines.append("")
    return "\n".join(lines).rstrip() + "\n"


def _python_slots(schema: dict[str, Any], digest: str) -> str:
    values = _enum_values(_defs(schema)["UiSlotKind"])
    if not values:
        raise ValueError("UiSlotKind is missing")
    lines = [
        "# Generated from shared/schemas/plugins/contributions.schema.json.",
        f"# Schema SHA-256: {digest}",
        "# Do not edit by hand; run scripts/generate_contribution_manifest.py.",
        "",
        "from __future__ import annotations",
        "",
        "from enum import StrEnum",
        "",
        "",
        "class UiSlotKind(StrEnum):",
        '    """Slot kinds that have a host mount."""',
        "",
    ]
    for value in values:
        lines.append(f"    {_enum_member(value)} = {json.dumps(value)}")
    lines.append("")
    return "\n".join(lines)


def _typescript(schema: dict[str, Any], digest: str) -> str:
    defs = _defs(schema)
    lines = [
        "// Generated from shared/schemas/plugins/contributions.schema.json.",
        f"// Schema SHA-256: {digest}",
        "// Do not edit by hand; run scripts/generate_contribution_manifest.py.",
        "",
    ]
    for name, defn in defs.items():
        values = _enum_values(defn)
        if values is None:
            continue
        union = "\n  | ".join(json.dumps(value) for value in values)
        lines.append(f"export type {name} =\n  | {union};")
        lines.append("")
    for name, defn in defs.items():
        if "properties" not in defn:
            continue
        required = set(defn.get("required", []))
        lines.append(f"export interface {name} {{")
        for field, field_schema in defn["properties"].items():
            optional = "" if field in required else "?"
            lines.append(f"  readonly {field}{optional}: {_ts_type(field_schema, defs)};")
        lines.append("}")
        lines.append("")
    return "\n".join(lines)


def _typescript_slots(schema: dict[str, Any], digest: str) -> str:
    values = _enum_values(_defs(schema)["UiSlotKind"])
    if not values:
        raise ValueError("UiSlotKind is missing")
    union = "\n  | ".join(json.dumps(value) for value in values)
    return "\n".join(
        [
            "// Generated from shared/schemas/plugins/contributions.schema.json.",
            f"// Schema SHA-256: {digest}",
            "// Do not edit by hand; run scripts/generate_contribution_manifest.py.",
            "",
            "export type UiSlotKind =",
            f"  | {union};",
            "",
        ]
    )


def _rust(schema: dict[str, Any], digest: str) -> str:
    defs = _defs(schema)
    lines = [
        "// Generated from shared/schemas/plugins/contributions.schema.json.",
        f"// Schema SHA-256: {digest}",
        "// Do not edit by hand; run scripts/generate_contribution_manifest.py.",
        "",
        "use serde::{Deserialize, Serialize};",
        "",
    ]
    for name, defn in defs.items():
        values = _enum_values(defn)
        if values is None:
            continue
        lines.append("#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]")
        lines.append(f"pub enum {name} {{")
        for value in values:
            lines.append(f'    #[serde(rename = "{value}")]')
            lines.append(f"    {_pascal(value)},")
        lines.append("}")
        lines.append("")
    for name, defn in defs.items():
        if "properties" not in defn:
            continue
        required = set(defn.get("required", []))
        lines.append("#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]")
        lines.append(f"pub struct {name} {{")
        for field, field_schema in defn["properties"].items():
            typed = _rust_type(field_schema, defs)
            if field not in required:
                lines.append(
                    '    #[serde(default, skip_serializing_if = "Option::is_none")]'
                )
                typed = f"Option<{typed}>"
            lines.append(f"    pub {field}: {typed},")
        lines.append("}")
        lines.append("")
    return "\n".join(lines)


def render() -> dict[Path, str]:
    schema = _schema()
    digest = _digest(schema)
    return {
        PYTHON_PATH: _python(schema, digest),
        PYTHON_SLOTS_PATH: _python_slots(schema, digest),
        TYPESCRIPT_PATH: _typescript(schema, digest),
        TYPESCRIPT_SLOTS_PATH: _typescript_slots(schema, digest),
        RUST_PATH: _rust(schema, digest),
    }


def main(argv: list[str]) -> int:
    check = "--check" in argv
    rendered = render()
    if check:
        drifted = [
            str(path.relative_to(ROOT))
            for path, text in rendered.items()
            if not path.is_file() or path.read_text(encoding="utf-8") != text
        ]
        if drifted:
            print("contribution manifest types drifted:", ", ".join(drifted), file=sys.stderr)
            return 1
        return 0
    for path, text in rendered.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
