"""Exercise the one-way QA profile generator without touching checked-in outputs."""

from dataclasses import replace
from pathlib import Path
from shutil import copyfile

import pytest

from scripts.generate_plugin_profile_sources_v2 import (
    _NATIVE_ENTRY,
    _RECIPES,
    render_qa_profile_v2,
    sync_qa_profile_sources_v2,
)
from src.infrastructure.plugins.v2.composer import load_profile_document_v2
from src.infrastructure.plugins.v2.target_profiles import PRODUCTION_TARGET_PROFILE_V2_PATH

pytestmark = pytest.mark.unit
_ROOT = Path(__file__).resolve().parents[4]


def test_profile_source_check_is_read_only_and_generation_is_idempotent(tmp_path, capsys):
    sources = tmp_path / "config/plugin-sources"
    profiles = tmp_path / "config/plugin-profiles"
    sources.mkdir(parents=True)
    profiles.mkdir()
    expected = {}
    for recipe in _RECIPES:
        source = f"{recipe.name}.yaml"
        copyfile(_ROOT / "config/plugin-sources" / source, sources / source)
        destination = f"memstack-{recipe.name}.v2.yaml"
        expected[profiles / destination] = (
            _ROOT / "config/plugin-profiles" / destination
        ).read_bytes()

    assert not sync_qa_profile_sources_v2(check=True, root=tmp_path)
    assert list(profiles.iterdir()) == []
    assert "stale generated profile" in capsys.readouterr().err
    assert sync_qa_profile_sources_v2(check=False, root=tmp_path)
    assert sync_qa_profile_sources_v2(check=True, root=tmp_path)
    assert {path: path.read_bytes() for path in profiles.iterdir()} == expected

    stale = next(iter(expected))
    stale.write_bytes(b"# changed by hand\n")
    assert not sync_qa_profile_sources_v2(check=True, root=tmp_path)
    assert stale.read_bytes() == b"# changed by hand\n"
    assert sync_qa_profile_sources_v2(check=False, root=tmp_path)
    assert stale.read_bytes() == expected[stale]


@pytest.mark.parametrize("drift", ("already-enabled", "new-grant", "wrong-source"))
def test_source_generation_refuses_authority_drift(drift, tmp_path):
    recipe = _RECIPES[0]
    source = tmp_path / f"{recipe.name}.yaml"
    copyfile(_ROOT / "config/plugin-sources" / source.name, source)
    base = load_profile_document_v2(PRODUCTION_TARGET_PROFILE_V2_PATH)
    if drift == "wrong-source":
        source.write_text(source.read_text().replace(_NATIVE_ENTRY, "different-entry"))
        error = "invalid fixed QA profile source"
    else:
        original = next(entry for entry in base.entries if entry.entry_id == _NATIVE_ENTRY)
        changed = (
            replace(original, enabled=True)
            if drift == "already-enabled"
            else replace(original, permissions=("test.permission",))
        )
        base = replace(base, entries=(changed,))
        error = "unchanged closed native knowledge contribution"
    with pytest.raises(ValueError, match=error):
        render_qa_profile_v2(recipe, source, base)
