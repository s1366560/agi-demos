"""Guest classification stays off the wasm path when business packages are absent."""

import builtins
from types import SimpleNamespace

import pytest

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


def test_classification_does_not_import_business_packages(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    real_import = builtins.__import__

    def blocked(
        name: str,
        globals: dict[str, object] | None = None,
        locals: dict[str, object] | None = None,
        fromlist: tuple[str, ...] = (),
        level: int = 0,
    ) -> object:
        if name == "plugins.business" or name.startswith("plugins.business."):
            raise AssertionError(name)
        return real_import(name, globals, locals, fromlist, level)

    monkeypatch.setattr(builtins, "__import__", blocked)
    assert (
        business_guest("memstack-billing", _command("billing.tenant-account"))
        == "app.billing.account.read"
    )
    assert agent_guest("memstack-agent", _command("agent.chat-follow")) == "app.agent.follow"
