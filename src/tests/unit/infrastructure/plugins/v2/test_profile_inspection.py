"""Offline profile plans use actual composition and runtime preflight."""

from dataclasses import replace
from pathlib import Path

import pytest
import yaml

from scripts.inspect_plugin_profile_v2 import main
from src.domain.model.plugins.generated_v2 import (
    DataPlaneTargetV2,
    ProfileLayerKindV2,
    ScopeKindV2,
)
from src.infrastructure.plugins.v2.composer import (
    ProfileDocumentV2,
    ProfilePatchV2,
    compose_profile_v2,
    load_plugin_manifests_v2,
    load_profile_document_v2,
)
from src.infrastructure.plugins.v2.layer_composer import bundle_manifest_digest_v2
from src.infrastructure.plugins.v2.profile_inspection import (
    describe_profile_v2,
    diff_profile_v2,
    inspectable_layered_profile_v2,
    inspectable_profile_v2,
)
from src.infrastructure.plugins.v2.protocol import plugin_contract_digest_v2
from src.infrastructure.plugins.v2.runtime import LoaderV2
from src.tests.unit.infrastructure.plugins.v2.layer_composer_test_support import (
    _bundle,
    _desired,
    _layer,
    _scope,
    _source,
)
from src.tests.unit.infrastructure.plugins.v2.test_runtime import _entry, _module

pytestmark = pytest.mark.unit
_ROOT = Path(__file__).resolve().parents[6]
_PROFILE = _ROOT / "config/plugin-profiles/memstack-default.v2.yaml"
_MANIFEST = _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"
_TARGET = DataPlaneTargetV2.PYTHON


def test_plan_reuses_snapshot_digest_startup_order_and_provider_selection(monkeypatch):
    def unexpected(*_args, **_kwargs):
        pytest.fail("preview must not load or attest executable artifacts")

    monkeypatch.setattr(LoaderV2, "_attest_artifacts", unexpected)
    monkeypatch.setattr(LoaderV2, "_load_definitions", unexpected)
    document = load_profile_document_v2(_PROFILE)
    manifests = load_plugin_manifests_v2((_MANIFEST,))
    input_ = inspectable_profile_v2(document, manifests, generation=1)
    snapshot = compose_profile_v2(document, manifests, generation=1)
    report = describe_profile_v2(input_, _TARGET)
    assert report["digest"] == snapshot.digest
    assert report["start_order"] == LoaderV2().plan(snapshot).start_order
    rows = {row["entry_id"]: row for row in report["entries"]}
    assert rows["builtin-graph-services"]["providers"]["graph_runtime"]["entry_id"] == (
        "builtin-graph-runtime"
    )
    assert (
        rows["builtin-graph-runtime"]["start_index"] < rows["builtin-graph-services"]["start_index"]
    )
    assert rows["builtin-workspace-core-runtime"]["state"] == "disabled"
    assert rows["builtin-workspace-core-runtime"]["start_index"] is None
    other_target = describe_profile_v2(input_, DataPlaneTargetV2.RUST_SERVER)
    assert other_target["start_order"] == ()
    assert all(row["state"] == "not-targeted" for row in other_target["entries"])


def test_layered_plan_excludes_sibling_overlay_and_explains_disable():
    document = load_profile_document_v2(_PROFILE)
    manifest = next(iter(load_plugin_manifests_v2((_MANIFEST,)).values()))
    entry = document.entries[0]
    bundle = replace(
        _bundle(
            "base",
            plugin_id=manifest.plugin_id,
            layers=(_layer("base-add", ProfileLayerKindV2.BUNDLE, entries=(entry,)),),
        ),
        manifests=(manifest,),
    )
    bundle = replace(bundle, digest=bundle_manifest_digest_v2(bundle))
    selected = _scope(ScopeKindV2.TENANT)
    sibling = _scope(ScopeKindV2.TENANT, tenant_id="sibling")
    source = _source(
        (
            _layer(
                "selected-disable",
                ProfileLayerKindV2.TENANT,
                scope=selected,
                disabled_entry_ids=(entry.entry_id,),
            ),
            _layer(
                "sibling-layer",
                ProfileLayerKindV2.TENANT,
                scope=sibling,
                disabled_entry_ids=(entry.entry_id,),
            ),
        )
    )
    result = inspectable_layered_profile_v2(
        desired=_desired((bundle,), source), source=source, bundles=(bundle,), scope=selected
    )
    report = describe_profile_v2(result, _TARGET)
    assert report["start_order"] == ()
    assert [layer["layer_id"] for layer in report["layers"]] == ["base-add", "selected-disable"]
    assert report["layers"][0]["added_entry_ids"] == (entry.entry_id,)
    assert report["layers"][1]["disabled_entry_ids"] == (entry.entry_id,)
    assert "sibling" not in str(report)
    assert report["entries"][0]["state"] == "disabled"


def test_diff_tracks_patch_and_config_change_without_values():
    entry = replace(
        _entry("entry", "builtin://tests/runtime/entry"), config={"api_tag": "old-secret"}
    )
    module = _module(entry, (), ())
    contract = replace(
        module.contract,
        config_schema={
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"api_tag": {"type": "string"}},
        },
    )
    module = replace(module, contract=contract, contract_digest=plugin_contract_digest_v2(contract))
    original = next(iter(load_plugin_manifests_v2((_MANIFEST,)).values()))
    manifest = replace(original, plugin_id=entry.plugin_ref, modules=(module,))
    manifests = {manifest.plugin_id: manifest}
    baseline = ProfileDocumentV2(profile_id="review", entries=(entry,))
    patch = ProfilePatchV2(
        target=entry.entry_id, replacement=replace(entry, config={"api_tag": "new-secret"})
    )
    proposed = replace(baseline, patches=(patch,))
    before = inspectable_profile_v2(baseline, manifests, generation=1)
    after = inspectable_profile_v2(proposed, manifests, generation=1)
    report = diff_profile_v2(before, after, _TARGET)
    assert report["changed"] == [
        {"entry_id": entry.entry_id, "fields": ["config"], "config_keys_changed": ["api_tag"]}
    ]
    assert report["before_digest"] != report["after_digest"]
    assert report["layers_changed"]
    assert not report["start_order_changed"]
    assert "new-secret" not in str(describe_profile_v2(after, _TARGET))
    assert "old-secret" not in str(report) and "new-secret" not in str(report)


def test_cli_does_not_echo_invalid_config_values(tmp_path, capsys):
    invalid = yaml.safe_load(_PROFILE.read_text())
    invalid["profile"]["entries"][0]["config"]["protocol_version"] = "private-value"
    path = tmp_path / "fixture.yaml"
    path.write_text(yaml.safe_dump(invalid))
    assert main(["plan", "--profile", str(path)]) == 2
    output = capsys.readouterr()
    assert not output.out
    assert "invalid_module_config" in output.err
    assert "private-value" not in output.err
