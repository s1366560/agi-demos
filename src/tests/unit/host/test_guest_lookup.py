"""Guest classification stays off the wasm path when business packages are absent."""

import builtins
import sys
from types import SimpleNamespace

import pytest

from src.host.operations.guest_catalog import AGENT_TOOLS, BUSINESS_TOOLS
from src.host.operations.guest_lookup import agent_guest, business_guest

pytestmark = pytest.mark.unit


def _command(tool: str) -> SimpleNamespace:
    return SimpleNamespace(tool=tool, host_operation=None)


def test_other_plugins_do_not_load_guest_packages() -> None:
    assert business_guest("sample.notes", object()) is None  # type: ignore[arg-type]
    assert agent_guest("sample.notes", object()) is None  # type: ignore[arg-type]


def test_missing_plugin_tree_still_identifies_guest_commands(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr("src.host.operations.guest_lookup._plugins_shipped", lambda: False)
    assert business_guest("memstack-knowledge", _command("project_graph")) is None
    assert (
        business_guest("memstack-knowledge", _command("knowledge.list-memories"))
        == "app.knowledge.memories.read"
    )
    assert agent_guest("memstack-agent", _command("agent.chat-follow")) == "app.agent.follow"
    assert (
        agent_guest("memstack-agent", _command("agent.chat-canvas-files"))
        == "app.agent.canvas.files"
    )


def test_broken_guest_module_is_not_treated_as_a_missing_tree(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr("src.host.operations.guest_lookup._plugins_shipped", lambda: True)
    real_import = builtins.__import__
    runtime = sys.modules.pop("src.host.operations.business_guest.runtime", None)

    def blocked(
        name: str,
        globals: dict[str, object] | None = None,
        locals: dict[str, object] | None = None,
        fromlist: tuple[str, ...] = (),
        level: int = 0,
    ) -> object:
        if name == "src.host.operations.business_guest.runtime":
            raise ModuleNotFoundError(
                "No module named 'plugins.business.billing.guest.dispatch'",
                name="plugins.business.billing.guest.dispatch",
            )
        return real_import(name, globals, locals, fromlist, level)

    monkeypatch.setattr(builtins, "__import__", blocked)
    try:
        with pytest.raises(ModuleNotFoundError, match="plugins.business"):
            business_guest("memstack-billing", _command("billing.tenant-account"))
    finally:
        if runtime is not None:
            sys.modules["src.host.operations.business_guest.runtime"] = runtime


def test_host_catalog_matches_the_guest_dispatch_tables() -> None:
    from plugins.business.agent.guest import dispatch as agent_dispatch
    from plugins.business.automation.guest import dispatch as automation_dispatch
    from plugins.business.billing.guest import dispatch as billing_dispatch
    from plugins.business.environments.guest import dispatch as environments_dispatch
    from plugins.business.knowledge.guest import dispatch as knowledge_dispatch
    from plugins.business.workspace.guest import dispatch as workspace_dispatch

    assert BUSINESS_TOOLS["memstack-workspace"] == workspace_dispatch.TOOLS
    assert BUSINESS_TOOLS["memstack-knowledge"] == knowledge_dispatch.TOOLS
    assert BUSINESS_TOOLS["memstack-automation"] == automation_dispatch.TOOLS
    assert BUSINESS_TOOLS["memstack-environments"] == environments_dispatch.TOOLS
    assert BUSINESS_TOOLS["memstack-billing"] == billing_dispatch.TOOLS
    assert agent_dispatch.TOOLS == AGENT_TOOLS
