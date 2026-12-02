"""Phase 7: one signed manifest, command powers, page handshake, and the host boundary."""

from __future__ import annotations

import json
import re
from pathlib import Path

import pytest

from src.host.operations.business_guest.grant import ensure_http, issue_grant
from src.host.operations.guest_catalog import host_capabilities
from src.infrastructure.plugins.sdk_path import ensure_plugin_sdk_path
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

ensure_plugin_sdk_path()

pytestmark = pytest.mark.unit

ROOT = Path(__file__).resolve().parents[4]
SCHEMA = ROOT / "shared/schemas/plugins/contributions.schema.json"
HOST_IMPORT = re.compile(
    r"(?:^|\n)\s*(?:from|import)\s+plugins\.business\b"
    r"|importlib\.import_module\(\s*['\"]plugins\.business"
    r"|files\(\s*['\"]plugins\.business"
)
PAGE_HOST_IMPORT = re.compile(r"web/src|agi-stack/|@/|@business/|@desktop")


def _parse(payload: dict[str, object]):
    from memstack_plugin_sdk.contract import parse_contribution

    return parse_contribution(payload)


def _schema_v2() -> str:
    from memstack_plugin_sdk.contract import CONTRIBUTION_SCHEMA_V2

    return CONTRIBUTION_SCHEMA_V2


def _manifest(**overrides: object) -> dict[str, object]:
    document: dict[str, object] = {
        "schema": _schema_v2(),
        "generation": 1,
        "scope": {"kind": "project"},
        "events": {"emits": [], "handles": []},
        "config_schema": {"type": "object"},
        "tools": [
            {
                "name": "quote",
                "abi": "invoke",
                "permissions": ["tools.execute"],
                "input_schema": {"type": "object"},
                "output_schema": {"type": "object"},
            }
        ],
        "commands": [
            {
                "id": "quote",
                "kind": "tool",
                "scope": "project",
                "tool": "quote",
                "permissions": ["tools.execute"],
                "host_capabilities": [],
                "payload": {},
                "input_schema": {"type": "object"},
                "output_schema": {"type": "object"},
            }
        ],
    }
    document.update(overrides)
    return document


def test_v2_parser_loads_the_schema_from_the_sdk_package() -> None:
    from importlib.resources import files

    packaged = (
        files("memstack_plugin_sdk")
        .joinpath("contributions.schema.json")
        .read_text(encoding="utf-8")
    )
    assert packaged == SCHEMA.read_text(encoding="utf-8")
    source = (ROOT / "sdk/memstack-plugin-sdk/src/memstack_plugin_sdk/contract.py").read_text(
        encoding="utf-8"
    )
    assert "parents[4]" not in source
    parsed = _parse(_manifest())
    assert parsed.schema_id == _schema_v2()


def test_billing_worker_keeps_guest_tools_on_the_stdio_abi() -> None:
    from plugins.business.billing.build import _apply_worker_tools
    from plugins.business.billing.workers.invoice_contract import contribution

    document = {
        "tools": [
            {"name": "quote", "abi": "invoke"},
            {"name": "billing.tenant-account", "abi": "invoke"},
            {"name": "billing.change-plan", "abi": "invoke"},
        ],
        "storage": None,
    }
    _apply_worker_tools(document, {"pro": 1}, contribution)
    by_name = {tool["name"]: tool["abi"] for tool in document["tools"]}
    assert by_name["quote"] == "mcp.stdio"
    assert by_name["billing.tenant-account"] == "mcp.stdio"
    assert by_name["billing.change-plan"] == "mcp.stdio"
    assert all(abi == "mcp.stdio" for abi in by_name.values())


def test_generated_contribution_types_match_the_schema() -> None:
    from scripts.generate_contribution_manifest import main

    assert main(["--check"]) == 0
    schema = json.loads(SCHEMA.read_text(encoding="utf-8"))
    kinds = schema["$defs"]["UiSlotKind"]["enum"]
    from src.domain.ports.plugins.generated_ui_slots import UiSlotKind

    assert [item.value for item in UiSlotKind] == kinds
    slots = (ROOT / "agi-stack/packages/plugin-slots/src/generatedSlotKind.ts").read_text()
    desktop = (ROOT / "agi-stack/apps/desktop/src/plugins/uiSlotRegistry.ts").read_text()
    rust = (ROOT / "agi-stack/crates/plugin-host/src/contributions.rs").read_text()
    for kind in kinds:
        assert json.dumps(kind) in slots
        assert f"'{kind}'" in desktop
        assert f'rename = "{kind}"' in rust
    assert "composer_action" not in slots
    assert "mcp_canvas" not in desktop
    assert (
        "host_shims"
        not in (ROOT / "src/infrastructure/plugins/v2/project_plugin_package.py").read_text()
    )


def test_signed_manifest_requires_command_kind_scope_and_schemas() -> None:
    parsed = _parse(_manifest())
    assert parsed.schema_id == _schema_v2()
    assert parsed.generation == 1
    assert parsed.scope_kind == "project"
    assert parsed.commands[0].kind == "tool"
    assert parsed.commands[0].host_capabilities == frozenset()
    broken = _manifest()
    broken["commands"] = [{**broken["commands"][0], "kind": "shell"}]  # type: ignore[index]
    from memstack_plugin_sdk.contract import ContractError

    with pytest.raises(ContractError, match="shell|kind"):
        _parse(broken)
    empty = _manifest()
    empty["commands"] = [{**empty["commands"][0], "input_schema": {}}]  # type: ignore[index]
    with pytest.raises(ContractError):
        _parse(empty)
    with pytest.raises(ContractError, match="shell"):
        _parse(
            {
                "schema": "memstack.plugin.contributions/1",
                "tools": [
                    {
                        "name": "shell",
                        "abi": "invoke",
                        "permissions": ["tools.execute"],
                        "input_schema": {"type": "object"},
                        "output_schema": {"type": "object"},
                    }
                ],
            }
        )


def test_package_cannot_grant_itself_a_host_capability() -> None:
    command = {
        "id": "take",
        "kind": "guest",
        "scope": "project",
        "tool": "quote",
        "permissions": ["tools.execute", "app.not.a.power"],
        "host_capabilities": ["app.not.a.power"],
        "payload": {},
        "input_schema": {"type": "object"},
        "output_schema": {"type": "object"},
    }
    document = _manifest()
    document["tools"] = [
        {
            "name": "quote",
            "abi": "invoke",
            "permissions": ["tools.execute", "app.not.a.power"],
            "input_schema": {"type": "object"},
            "output_schema": {"type": "object"},
        }
    ]
    document["commands"] = [command]
    from src.host.operations.command_binding import bind_command

    parsed = _parse(document)
    with pytest.raises(OptionalBusinessError, match="no trusted provider.*app.not.a.power"):
        bind_command("publisher.fixture", parsed.schema_id, parsed.commands[0])
    assert "app.not.a.power" not in host_capabilities()


def test_unscoped_grant_does_not_match_a_bound_path() -> None:
    grant = issue_grant(
        plugin_id="memstack-environments",
        release_digest="sha256:" + "ab" * 32,
        command_id="tier",
        operation="app.environments.pool.tier",
        approved_permissions=frozenset({"app.environments.pool.tier"}),
    )
    with pytest.raises(OptionalBusinessError, match="not granted"):
        ensure_http(
            grant,
            "POST",
            "/api/v1/admin/pool/projects/other/tier",
            None,
            tenant_id="tenant",
            project_id=None,
        )
    with pytest.raises(OptionalBusinessError, match="not granted"):
        issue_grant(
            plugin_id="memstack-billing",
            release_digest="sha256:" + "cd" * 32,
            command_id="other",
            operation="app.not.a.power",
            approved_permissions=frozenset({"app.not.a.power"}),
        )


def test_host_does_not_import_business_packages() -> None:
    offenders = [
        str(path.relative_to(ROOT))
        for path in (ROOT / "src/host").rglob("*.py")
        if HOST_IMPORT.search(path.read_text(encoding="utf-8"))
    ]
    assert offenders == []


def test_page_sdk_is_the_only_new_host_surface() -> None:
    sdk = (ROOT / "sdk/memstack-plugin-sdk/src/page/core/index.ts").read_text(encoding="utf-8")
    bridge = (ROOT / "agi-stack/packages/plugin-slots/src/richPageBridge.ts").read_text()
    assert "memstack.page.handshake/1" in sdk
    assert "memstack.page.handshake/1" in bridge
    assert "mountId" in bridge and "generation" in bridge
    assert PAGE_HOST_IMPORT.search(sdk) is None
    for path in (ROOT / "sdk/memstack-plugin-sdk/src/page").rglob("*"):
        if path.is_file():
            assert PAGE_HOST_IMPORT.search(path.read_text(encoding="utf-8")) is None, path
    # Emitted page bundles are one line of third-party code. `@/` inside a regex
    # character class is not a module specifier. Source is what the gate scans.
    emitted = (
        ROOT / "plugins/business/agent/ui/chat-web.js",
        ROOT / "plugins/business/workspace/ui/blackboard-web.js",
    )
    specifier = re.compile(
        r"""(?:from|import)\s+['\"][^'\"]*(?:web/src|agi-stack/|@/|@business/|@desktop)"""
    )
    for path in emitted:
        assert specifier.search(path.read_text(encoding="utf-8", errors="replace")) is None
    found = {
        str(path.relative_to(ROOT))
        for path in (ROOT / "plugins/business").rglob("*")
        if path.suffix in {".ts", ".tsx", ".mjs", ".js"}
        and "node_modules" not in path.parts
        and path.name not in {"chat-web.js", "blackboard-web.js"}
        and PAGE_HOST_IMPORT.search(path.read_text(encoding="utf-8", errors="replace"))
    }
    baseline = {
        line
        for line in (ROOT / "sdk/memstack-plugin-sdk/page-import-baseline.txt")
        .read_text(encoding="utf-8")
        .splitlines()
        if line and not line.startswith("#")
    }
    assert found == baseline
