"""Unit tests for P3-1 declarative plugin profile compiler and AST import ratchet."""

from __future__ import annotations

from pathlib import Path

import pytest
import yaml

from scripts.cross_boundary_import_ratchet import (
    check_ratchet,
    scan_cross_boundary_imports,
)
from scripts.plugin_profile_compiler import (
    REPO_ROOT,
    build_plan,
    build_unified_diff,
    compile_source,
    dump_config_schema,
)


@pytest.mark.unit
def test_default_plugin_source_compiles_and_plans_cleanly() -> None:
    source_path = REPO_ROOT / "config/plugin-sources/memstack-default.source.yaml"
    compiled, policies = compile_source(source_path)
    assert compiled["schema_version"] == 2
    assert len(compiled["profile"]["entries"]) >= 100
    assert policies["builtin-telemetry-runtime"] == "optional"

    plan = build_plan(source_path)
    assert plan.added_entries == ()
    assert plan.modified_entries == ()
    assert plan.removed_entries == ()
    assert "builtin-telemetry-runtime" in plan.optional_entries
    assert build_unified_diff(source_path) == ""


@pytest.mark.unit
def test_plugin_source_patches_merge_add_remove_and_reject_invalid(tmp_path: Path) -> None:
    base_yaml = tmp_path / "base.yaml"
    base_yaml.write_text(
        yaml.safe_dump(
            {
                "schema_version": 2,
                "profile": {
                    "id": "demo",
                    "entries": [
                        {"entry_id": "core", "enabled": True, "config": {"mode": "a"}},
                        {"entry_id": "legacy", "enabled": True, "config": {}},
                    ],
                },
            },
            sort_keys=False,
        ),
        encoding="utf-8",
    )
    src_yaml = tmp_path / "demo.source.yaml"
    src_yaml.write_text(
        yaml.safe_dump(
            {
                "schema_version": 2,
                "source_id": "demo",
                "extends": str(base_yaml),
                "target_output": str(base_yaml),
                "failure_policies": {"addon": "optional"},
                "patches": [
                    {"entry_id": "core", "op": "merge", "config": {"mode": "b"}},
                    {"entry_id": "legacy", "op": "remove"},
                    {"entry_id": "addon", "op": "add", "entry": {"enabled": True, "config": {}}},
                ],
            },
            sort_keys=False,
        ),
        encoding="utf-8",
    )

    compiled, policies = compile_source(src_yaml, root=tmp_path)
    by_id = {e["entry_id"]: e for e in compiled["profile"]["entries"]}
    assert set(by_id) == {"core", "addon"}
    assert by_id["core"]["config"]["mode"] == "b"
    assert policies == {"addon": "optional"}

    plan = build_plan(src_yaml, root=tmp_path)
    assert plan.added_entries == ("addon",)
    assert plan.modified_entries == ("core",)
    assert plan.removed_entries == ("legacy",)
    assert "mode: b" in build_unified_diff(src_yaml, root=tmp_path)

    bad_yaml = tmp_path / "bad.source.yaml"
    bad_yaml.write_text(
        yaml.safe_dump(
            {
                "schema_version": 2,
                "extends": str(base_yaml),
                "failure_policies": {"missing-entry": "optional"},
            }
        ),
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="unknown entry_id"):
        compile_source(bad_yaml, root=tmp_path)


@pytest.mark.unit
def test_dump_config_schema_extracts_catalog_modules() -> None:
    result = dump_config_schema()
    assert result["schema_version"] == 2
    assert result["module_count"] > 50


@pytest.mark.unit
def test_cross_boundary_ast_import_ratchet_blocks_new_and_loose_ceilings(tmp_path: Path) -> None:
    (tmp_path / "src" / "app").mkdir(parents=True)
    (tmp_path / "plugins" / "business").mkdir(parents=True)
    (tmp_path / "src" / "app" / "ok.py").write_text("import os\n", encoding="utf-8")
    (tmp_path / "src" / "app" / "legacy.py").write_text(
        "from plugins.business import helper\n", encoding="utf-8"
    )
    (tmp_path / "plugins" / "business" / "adapter.py").write_text(
        "import src.domain.model\n", encoding="utf-8"
    )

    actual = scan_cross_boundary_imports(tmp_path)
    assert actual == {
        "plugins/business/adapter.py": 1,
        "src/app/legacy.py": 1,
    }
    assert check_ratchet(tmp_path, actual, strict_baseline=True) == []

    # Introducing a new cross-boundary import fails closed.
    (tmp_path / "src" / "app" / "ok.py").write_text(
        "import plugins.business.x\n", encoding="utf-8"
    )
    violations = check_ratchet(tmp_path, actual, strict_baseline=True)
    assert any("src/app/ok.py" in v for v in violations)

    # Loose ceiling fails under --strict-baseline.
    (tmp_path / "src" / "app" / "ok.py").write_text("import os\n", encoding="utf-8")
    loose = {**actual, "src/app/legacy.py": 3}
    loose_violations = check_ratchet(tmp_path, loose, strict_baseline=True)
    assert any("loose baseline ceiling" in v for v in loose_violations)
