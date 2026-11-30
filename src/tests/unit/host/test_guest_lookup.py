"""Guest classification stays off the wasm path when business packages are absent."""

import builtins

import pytest

from src.host.operations.guest_lookup import agent_guest, business_guest


@pytest.mark.unit
def test_other_plugins_do_not_load_guest_packages() -> None:
    assert business_guest("sample.notes", object()) is None
    assert agent_guest("sample.notes", object()) is None


@pytest.mark.unit
def test_missing_plugin_tree_leaves_the_command_on_wasm(monkeypatch: pytest.MonkeyPatch) -> None:
    real_import = builtins.__import__

    def blocked(
        name: str,
        globals: dict[str, object] | None = None,
        locals: dict[str, object] | None = None,
        fromlist: tuple[str, ...] = (),
        level: int = 0,
    ) -> object:
        if name.startswith("src.host.operations.business_guest"):
            raise ModuleNotFoundError(
                "No module named 'plugins.business.billing.guest.dispatch'",
                name="plugins.business.billing.guest.dispatch",
            )
        if name.startswith("src.host.operations.agent_package"):
            raise ModuleNotFoundError(
                "No module named 'plugins.business.agent.guest.dispatch'",
                name="plugins.business.agent.guest.dispatch",
            )
        return real_import(name, globals, locals, fromlist, level)

    monkeypatch.setattr(builtins, "__import__", blocked)
    assert business_guest("memstack-billing", object()) is None
    assert agent_guest("memstack-agent", object()) is None
