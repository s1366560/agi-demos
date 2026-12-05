"""Tests for the generated plugin developer documents."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import pytest

from scripts.generate_plugin_docs_v2 import (
    check_documents,
    load_modules,
    load_services,
    render_documents,
    write_documents,
)

pytestmark = pytest.mark.unit


def _write(path: Path, payload: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload), encoding="utf-8")


def _contract(
    *,
    provides: tuple[str, ...] = (),
    requires: tuple[tuple[str, str], ...] = (),
    emits: tuple[tuple[str, str], ...] = (),
    handles: tuple[tuple[str, str], ...] = (),
    config_schema: dict[str, Any] | None = None,
) -> dict[str, Any]:
    return {
        "services": {
            "provides": [{"service": service, "version": "1.0.0"} for service in provides],
            "requires": [
                {"alias": alias, "service": service, "version": "1.0.0"}
                for alias, service in requires
            ],
        },
        "events": {
            "emits": [{"event": event, "mode": mode} for event, mode in emits],
            "handles": [{"event": event, "mode": mode} for event, mode in handles],
        },
        "config_schema": config_schema
        if config_schema is not None
        else {"type": "object", "additionalProperties": False},
    }


def _module(
    module_ref: str,
    *,
    plugin_id: str = "demo",
    targets: tuple[str, ...] = ("python",),
    contract: dict[str, Any] | None = None,
) -> dict[str, Any]:
    return {
        "module_ref": module_ref,
        "plugin_id": plugin_id,
        "plugin_version": "1.0.0",
        "entrypoint": "demo.module:apply",
        "targets": list(targets),
        "artifact": {
            "source": f"repo+python://demo/{module_ref.rsplit('/', 1)[-1]}",
            "digest": "sha256:" + "a" * 64,
        },
        "contract": contract or _contract(),
        "contract_digest": "sha256:" + "b" * 64,
    }


def _manifest(plugin_id: str, modules: list[dict[str, Any]]) -> dict[str, Any]:
    return {
        "schema_version": 2,
        "plugin_id": plugin_id,
        "version": "1.0.0",
        "runtime": "python-trusted",
        "trust": "builtin",
        "modules": modules,
        "permissions": ["tools.execute"],
        "quotas": {},
    }


def _service_graph() -> dict[str, Any]:
    return {
        "schema_version": 2,
        "nodes": [
            {
                "service": "service:demo.read",
                "version": "1.0.0",
                "module_ref": "builtin://demo/provider",
                "role": "provider",
            },
            {
                "service": "service:demo.read",
                "version": "1.0.0",
                "module_ref": "builtin://demo/consumer",
                "role": "consumer",
            },
        ],
        "edges": [
            {
                "alias": "reader",
                "service": "service:demo.read",
                "version": "1.0.0",
                "provider_module_ref": "builtin://demo/provider",
                "consumer_module_ref": "builtin://demo/consumer",
            }
        ],
    }


def _event_graph() -> dict[str, Any]:
    return {
        "schema_version": 2,
        "nodes": [
            {
                "event": "demo.event",
                "mode": "waterfall",
                "module_ref": "builtin://demo/consumer",
                "role": "emitter",
            },
            {
                "event": "demo.event",
                "mode": "waterfall",
                "module_ref": "builtin://demo/provider",
                "role": "handler",
            },
        ],
        "edges": [
            {
                "event": "demo.event",
                "mode": "waterfall",
                "emitter_module_ref": "builtin://demo/consumer",
                "handler_module_ref": "builtin://demo/provider",
            }
        ],
    }


def _write_repository(
    tmp_path: Path, *, catalog: dict[str, Any], manifests: list[dict[str, Any]]
) -> dict[str, Path]:
    catalog_path = tmp_path / "catalog.json"
    service_graph_path = tmp_path / "services.json"
    event_graph_path = tmp_path / "events.json"
    manifest_dir = tmp_path / "manifests"
    _write(catalog_path, catalog)
    _write(service_graph_path, _service_graph())
    _write(event_graph_path, _event_graph())
    for manifest in manifests:
        _write(manifest_dir / f"{manifest['plugin_id']}.v2.json", manifest)
    return {
        "catalog": catalog_path,
        "services": service_graph_path,
        "events": event_graph_path,
        "manifests": manifest_dir,
    }


def _render(tmp_path: Path, paths: dict[str, Path]) -> dict[str, str]:
    return render_documents(
        catalog_path=paths["catalog"],
        service_graph_path=paths["services"],
        event_graph_path=paths["events"],
        manifest_dir=paths["manifests"],
    )


def test_renders_catalog_services_events_and_dependencies(tmp_path: Path) -> None:
    provider = _module(
        "builtin://demo/provider",
        contract=_contract(
            provides=("service:demo.read",),
            config_schema={
                "type": "object",
                "additionalProperties": False,
                "properties": {"enabled": {"type": "boolean"}},
                "required": ["enabled"],
            },
        ),
    )
    consumer = _module(
        "builtin://demo/consumer",
        contract=_contract(
            requires=(("reader", "service:demo.read"),), emits=(("demo.event", "waterfall"),)
        ),
    )
    paths = _write_repository(
        tmp_path,
        catalog={
            "schema_version": 2,
            "catalog_digest": "sha256:test",
            "modules": [provider, consumer],
        },
        manifests=[_manifest("demo", [provider, consumer])],
    )
    documents = _render(tmp_path, paths)

    assert set(documents) == {"catalog.md", "services.md", "events.md", "dependencies.md"}
    assert "2 modules across 1 plugin" in documents["catalog.md"]
    assert "`enabled`*" in documents["catalog.md"]
    assert "`service:demo.read`" in documents["services.md"]
    assert "`reader`" in documents["services.md"]
    assert "`demo.event`" in documents["events.md"]
    assert "`waterfall`" in documents["events.md"]
    assert "1 plugin service edge group" in documents["dependencies.md"]
    assert "1 plugin event edge group" in documents["dependencies.md"]

    docs_dir = tmp_path / "docs"
    write_documents(docs_dir, documents)
    assert check_documents(docs_dir, documents) == ()
    (docs_dir / "catalog.md").write_text("stale", encoding="utf-8")
    assert check_documents(docs_dir, documents) == (docs_dir / "catalog.md",)
    (docs_dir / "catalog.md").unlink()
    assert check_documents(docs_dir, documents) == (docs_dir / "catalog.md",)


def test_reports_cross_plugin_edges(tmp_path: Path) -> None:
    provider = _module(
        "builtin://demo-a/provider",
        plugin_id="demo-a",
        contract=_contract(provides=("service:demo.read",), handles=(("demo.event", "waterfall"),)),
    )
    consumer = _module(
        "builtin://demo-b/consumer",
        plugin_id="demo-b",
        contract=_contract(
            requires=(("reader", "service:demo.read"),), emits=(("demo.event", "waterfall"),)
        ),
    )
    service_graph = {
        "schema_version": 2,
        "nodes": [
            {
                "service": "service:demo.read",
                "version": "1.0.0",
                "module_ref": provider["module_ref"],
                "role": "provider",
            },
            {
                "service": "service:demo.read",
                "version": "1.0.0",
                "module_ref": consumer["module_ref"],
                "role": "consumer",
            },
        ],
        "edges": [
            {
                "alias": "reader",
                "service": "service:demo.read",
                "version": "1.0.0",
                "provider_module_ref": provider["module_ref"],
                "consumer_module_ref": consumer["module_ref"],
            }
        ],
    }
    event_graph = {
        "schema_version": 2,
        "nodes": [
            {
                "event": "demo.event",
                "mode": "waterfall",
                "module_ref": consumer["module_ref"],
                "role": "emitter",
            },
            {
                "event": "demo.event",
                "mode": "waterfall",
                "module_ref": provider["module_ref"],
                "role": "handler",
            },
        ],
        "edges": [
            {
                "event": "demo.event",
                "mode": "waterfall",
                "emitter_module_ref": consumer["module_ref"],
                "handler_module_ref": provider["module_ref"],
            }
        ],
    }
    catalog_path = tmp_path / "catalog.json"
    service_graph_path = tmp_path / "services.json"
    event_graph_path = tmp_path / "events.json"
    manifest_dir = tmp_path / "manifests"
    _write(
        catalog_path,
        {"schema_version": 2, "catalog_digest": "sha256:test", "modules": [provider, consumer]},
    )
    _write(service_graph_path, service_graph)
    _write(event_graph_path, event_graph)
    _write(manifest_dir / "demo-a.v2.json", _manifest("demo-a", [provider]))
    _write(manifest_dir / "demo-b.v2.json", _manifest("demo-b", [consumer]))

    documents = render_documents(
        catalog_path=catalog_path,
        service_graph_path=service_graph_path,
        event_graph_path=event_graph_path,
        manifest_dir=manifest_dir,
    )

    assert "0 internal, 1 cross-plugin" in documents["dependencies.md"]
    assert "## Service Edge Groups" in documents["dependencies.md"]
    assert "## Event Edge Groups" in documents["dependencies.md"]
    assert "| `demo-b` | `demo-a` | 1 | cross-plugin |" in documents["dependencies.md"]


def test_dependencies_follow_exact_provider_consumer_edges(tmp_path: Path) -> None:
    provider_a = _module(
        "builtin://demo-a/provider",
        plugin_id="demo-a",
        contract=_contract(provides=("service:demo.read",)),
    )
    provider_b = _module(
        "builtin://demo-c/provider",
        plugin_id="demo-c",
        contract=_contract(provides=("service:demo.read",)),
    )
    consumer = _module(
        "builtin://demo-b/consumer",
        plugin_id="demo-b",
        contract=_contract(requires=(("reader", "service:demo.read"),)),
    )
    catalog_path = tmp_path / "catalog.json"
    service_graph_path = tmp_path / "services.json"
    event_graph_path = tmp_path / "events.json"
    manifest_dir = tmp_path / "manifests"
    _write(
        catalog_path,
        {
            "schema_version": 2,
            "catalog_digest": "sha256:test",
            "modules": [provider_a, provider_b, consumer],
        },
    )
    _write(
        service_graph_path,
        {
            "schema_version": 2,
            "nodes": [
                {
                    "service": "service:demo.read",
                    "version": "1.0.0",
                    "module_ref": provider_a["module_ref"],
                    "role": "provider",
                },
                {
                    "service": "service:demo.read",
                    "version": "1.0.0",
                    "module_ref": provider_b["module_ref"],
                    "role": "provider",
                },
                {
                    "service": "service:demo.read",
                    "version": "1.0.0",
                    "module_ref": consumer["module_ref"],
                    "role": "consumer",
                },
            ],
            "edges": [
                {
                    "alias": "reader",
                    "service": "service:demo.read",
                    "version": "1.0.0",
                    "provider_module_ref": provider_a["module_ref"],
                    "consumer_module_ref": consumer["module_ref"],
                }
            ],
        },
    )
    _write(event_graph_path, {"schema_version": 2, "nodes": [], "edges": []})
    _write(manifest_dir / "demo-a.v2.json", _manifest("demo-a", [provider_a]))
    _write(manifest_dir / "demo-b.v2.json", _manifest("demo-b", [consumer]))
    _write(manifest_dir / "demo-c.v2.json", _manifest("demo-c", [provider_b]))

    documents = render_documents(
        catalog_path=catalog_path,
        service_graph_path=service_graph_path,
        event_graph_path=event_graph_path,
        manifest_dir=manifest_dir,
    )

    assert "| `demo-b` | `demo-a` | 1 | cross-plugin |" in documents["dependencies.md"]
    assert "| `demo-b` | `demo-c` | 1 | cross-plugin |" not in documents["dependencies.md"]


def test_service_graph_rejects_unknown_module() -> None:
    modules = load_modules(
        {
            "modules": [
                _module(
                    "builtin://demo/provider", contract=_contract(provides=("service:demo.read",))
                )
            ]
        }
    )
    with pytest.raises(ValueError, match="unknown modules"):
        load_services(
            {
                "nodes": [
                    {
                        "service": "service:demo.read",
                        "version": "1.0.0",
                        "module_ref": "builtin://demo/missing",
                        "role": "consumer",
                    }
                ],
                "edges": [],
            },
            modules,
        )
