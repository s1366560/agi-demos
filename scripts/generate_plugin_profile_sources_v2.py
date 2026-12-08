"""Expand small, fixed QA profile sources into strict V2 contributions at build time."""

from __future__ import annotations

import argparse
import json
import sys
from dataclasses import asdict, dataclass, replace
from pathlib import Path

import yaml

from src.domain.model.plugins.generated_v2 import QuotaV2, RestartPolicyV2, ScopeKindV2, ScopeV2
from src.infrastructure.plugins.v2.composer import (
    ProfileDocumentV2,
    load_profile_document_v2,
    parse_profile_document_v2,
)
from src.infrastructure.plugins.v2.target_profiles import PRODUCTION_TARGET_PROFILE_V2_PATH

_ROOT = Path(__file__).resolve().parents[1]
_NATIVE_ENTRY = "builtin-desktop-sidecar-knowledge-authority"


@dataclass(frozen=True)
class QaProfileSourceV2:
    name: str

    @property
    def profile_id(self) -> str:
        return f"memstack-{self.name}-v2"

    @property
    def acceptance_contract(self) -> str:
        return f"{self.name}-v1"


_RECIPES = (
    QaProfileSourceV2("local-knowledge-acceptance"),
    QaProfileSourceV2("knowledge-sync-acceptance"),
)


def render_qa_profile_v2(
    recipe: QaProfileSourceV2, source_path: Path, base: ProfileDocumentV2
) -> str:
    """Replace only the closed native-QA row; inherit target and authority shape unchanged."""
    expected_source = {
        "schema": "memstack.qa-profile-source/1",
        "profile_id": recipe.profile_id,
        "replace": {"entry_id": _NATIVE_ENTRY, "acceptance_contract": recipe.acceptance_contract},
    }
    if yaml.safe_load(source_path.read_text(encoding="utf-8")) != expected_source:
        raise ValueError(f"{source_path.name}: invalid fixed QA profile source")
    original = next((entry for entry in base.entries if entry.entry_id == _NATIVE_ENTRY), None)
    if (
        base.patches
        or original is None
        or original.enabled
        or original.config
        != {"release_contract": "knowledge-and-sync-v1", "release_state": "closed"}
        or original.plugin_ref != "memstack-local-knowledge"
        or original.module_ref != "builtin://memstack/desktop-sidecar/knowledge-authority"
        or original.parent_entry_id != "builtin-desktop-sidecar-local-capability"
        or original.scope != ScopeV2(kind=ScopeKindV2.ROOT)
        or original.permissions
        or original.inject
        or original.isolate
        or original.quotas != QuotaV2()
        or original.restart_policy is not RestartPolicyV2.HOT_GENERATION
    ):
        raise ValueError(
            "QA generation requires the unchanged closed native knowledge contribution"
        )
    entry = replace(
        original, enabled=True, config={"acceptance_contract": recipe.acceptance_contract}
    )
    # Retain the full runtime row, normalizing only the encoding of empty optionals.
    payload = json.loads(json.dumps(asdict(entry)))
    for key in ("scope", "quotas"):
        payload[key] = {name: value for name, value in payload[key].items() if value is not None}
    document = {"schema_version": 2, "profile": {"id": recipe.profile_id, "entries": [payload]}}
    parsed = parse_profile_document_v2(document)
    if parsed.entries != (entry,):
        raise ValueError("QA profile round-trip changed the expanded V2 contribution")
    return (
        f"# Generated from config/plugin-sources/{source_path.name}; do not edit.\n"
        "# Fixed contribution for isolated QA only; this does not change the product default.\n"
        + yaml.safe_dump(document, sort_keys=False)
    )


def sync_qa_profile_sources_v2(
    *, check: bool, root: Path = _ROOT, base_path: Path = PRODUCTION_TARGET_PROFILE_V2_PATH
) -> bool:
    """Check or regenerate only explicitly registered outputs; validate all before writing."""
    base = load_profile_document_v2(base_path)
    outputs = {
        root / "config/plugin-profiles" / f"memstack-{recipe.name}.v2.yaml": (
            render_qa_profile_v2(
                recipe, root / "config/plugin-sources" / f"{recipe.name}.yaml", base
            ).encode("utf-8")
        )
        for recipe in _RECIPES
    }
    current = True
    for path, expected in outputs.items():
        if path.is_file() and path.read_bytes() == expected:
            continue
        if check:
            print(f"stale generated profile: {path.name}", file=sys.stderr)
            current = False
        else:
            _ = path.write_bytes(expected)
    return current


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="verify without writing")
    args = parser.parse_args()
    return 0 if sync_qa_profile_sources_v2(check=args.check) else 1


if __name__ == "__main__":
    raise SystemExit(main())
