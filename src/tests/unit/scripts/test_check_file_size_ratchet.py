"""Unit tests for the repo-wide file-size ratchet gate."""

from __future__ import annotations

from pathlib import Path

import pytest

from scripts.check_file_size_ratchet import (
    MAX_FILE_LINES,
    check_baseline_changes,
    check_ratchet,
    compute_ratchet_baseline,
    load_baseline,
    main,
    write_baseline,
)


def _write_lines(path: Path, count: int) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("x = 1\n" * count, encoding="utf-8")


@pytest.mark.unit
def test_ratchet_accepts_files_under_default_ceiling(tmp_path: Path) -> None:
    _write_lines(tmp_path / "src" / "small.py", MAX_FILE_LINES)
    _write_lines(tmp_path / "agi-stack" / "crates" / "core" / "lib.rs", 250)

    assert check_ratchet(tmp_path, baseline={}) == []


@pytest.mark.unit
def test_ratchet_rejects_new_file_exceeding_default_ceiling(tmp_path: Path) -> None:
    _write_lines(tmp_path / "plugins" / "oversized.py", MAX_FILE_LINES + 1)

    violations = check_ratchet(tmp_path, baseline={})

    assert len(violations) == 1
    assert "plugins/oversized.py" in violations[0]
    assert f"exceeds repository maximum {MAX_FILE_LINES}" in violations[0]


@pytest.mark.unit
def test_ratchet_enforces_legacy_baseline_without_allowing_growth(tmp_path: Path) -> None:
    legacy_rel = "agi-stack/apps/desktop/sidecar/src/local_runtime/mod.rs"
    legacy_file = tmp_path / legacy_rel
    _write_lines(legacy_file, 1200)

    baseline_path = tmp_path / "scripts" / "file-size-ratchet-baseline.json"
    initial = compute_ratchet_baseline(tmp_path)
    write_baseline(baseline_path, initial)
    loaded = load_baseline(baseline_path)

    assert loaded == {legacy_rel: 1200}
    assert check_ratchet(tmp_path, loaded) == []

    # Shrinking is permitted and --tighten lowers the ceiling.
    _write_lines(legacy_file, 1100)
    assert check_ratchet(tmp_path, loaded) == []
    tightened = compute_ratchet_baseline(tmp_path, existing_baseline=loaded, ratchet_only=True)
    assert tightened == {legacy_rel: 1100}

    # Growing by even +1 line above ceiling fails the gate.
    _write_lines(legacy_file, 1101)
    violations = check_ratchet(tmp_path, tightened)
    assert len(violations) == 1
    assert "exceeds ratcheted baseline ceiling 1100" in violations[0]


@pytest.mark.unit
def test_ratchet_ignores_tests_generated_and_venv_trees(tmp_path: Path) -> None:
    _write_lines(tmp_path / "src" / "tests" / "huge_suite.py", 2500)
    _write_lines(tmp_path / "src" / "domain" / "generated_catalog_v2.py", 3900)
    _write_lines(tmp_path / "plugins" / "env" / "venv" / "site.py", 5000)
    _write_lines(tmp_path / "web" / "src" / "Widget.test.tsx", 1500)
    _write_lines(tmp_path / "web" / "src" / "types.d.ts", 1500)
    _write_lines(tmp_path / "agi-stack" / "crates" / "core" / "tests.rs", 2000)

    assert check_ratchet(tmp_path, baseline={}) == []


@pytest.mark.unit
def test_baseline_cannot_create_or_increase_exceptions() -> None:
    prior = {"src/old.py": 1000, "src/split.py": 950}
    assert check_baseline_changes(prior, {"src/old.py": 900}) == []
    assert check_baseline_changes(prior, {"src/old.py": 1001, "sdk/new.py": 801}) == [
        "sdk/new.py: baseline ceiling increased from 800 to 801",
        "src/old.py: baseline ceiling increased from 1000 to 1001",
    ]


@pytest.mark.unit
def test_cli_requires_baseline_and_refuses_to_overwrite_it(tmp_path: Path) -> None:
    args = ["--root", str(tmp_path)]
    with pytest.raises(SystemExit, match="2"):
        main(args)
    _write_lines(tmp_path / "sdk" / "big.py", 830)
    assert main([*args, "--init-baseline"]) == 0
    with pytest.raises(SystemExit, match="2"):
        main([*args, "--init-baseline"])
    assert main(args) == 0
