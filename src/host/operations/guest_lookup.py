"""Classify guest commands without loading business packages for every plugin.

The package kernel image does not ship ``plugins/``. A wasm command must still
run there. A missing plugin tree is not the same as a guest module that failed
to import: guest commands are still recognized from the host catalog and the
caller forwards them to the application runtime.
"""

from __future__ import annotations

import importlib.util
from typing import Protocol

from src.host.operations.guest_catalog import catalog_operation

_BUSINESS_PLUGINS = frozenset(
    {
        "memstack-workspace",
        "memstack-knowledge",
        "memstack-automation",
        "memstack-environments",
        "memstack-billing",
    }
)


def _plugins_shipped() -> bool:
    return importlib.util.find_spec("plugins") is not None


def in_process_guest_available() -> bool:
    """The full image can run a guest. The kernel image cannot."""
    return _plugins_shipped()


class _Command(Protocol):
    @property
    def tool(self) -> str: ...

    @property
    def host_operation(self) -> str | None: ...


def business_guest(plugin_id: str, command: _Command) -> str | None:
    if plugin_id not in _BUSINESS_PLUGINS:
        return None
    if not _plugins_shipped():
        return catalog_operation(plugin_id, command.tool, command.host_operation)
    from src.host.operations.business_guest.runtime import guest_operation

    return guest_operation(plugin_id, command)


def agent_guest(plugin_id: str, command: _Command) -> str | None:
    if plugin_id != "memstack-agent":
        return None
    if not _plugins_shipped():
        return catalog_operation(plugin_id, command.tool, command.host_operation)
    from src.host.operations.agent_package.runtime import guest_operation

    return guest_operation(plugin_id, command)


def runs_outside_process(name: str) -> bool:
    if not _plugins_shipped():
        return False
    from src.host.operations.business_guest.runtime import (
        runs_outside_process as outside,
    )

    return outside(name)


def skips_release_slot(plugin_id: str, command: _Command) -> bool:
    """Guest and application commands do not take the per-release execution slot."""
    if command.host_operation:
        return True
    return (
        business_guest(plugin_id, command) is not None
        or agent_guest(plugin_id, command) is not None
    )
