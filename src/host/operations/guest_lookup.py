"""Classify guest commands without loading business packages for every plugin.

The package kernel image does not ship ``plugins/``. A wasm command must still
run there. First-party guests are imported only for their own plugin ids, and a
missing plugin tree means the command is not a guest.
"""

from __future__ import annotations

from typing import Protocol

_BUSINESS_PLUGINS = frozenset(
    {
        "memstack-workspace",
        "memstack-knowledge",
        "memstack-automation",
        "memstack-environments",
        "memstack-billing",
    }
)


def _plugins_absent(exc: ModuleNotFoundError) -> bool:
    return (exc.name or "").startswith("plugins.")


class _Command(Protocol):
    tool: str
    host_operation: str | None


def business_guest(plugin_id: str, command: _Command) -> str | None:
    if plugin_id not in _BUSINESS_PLUGINS:
        return None
    try:
        from src.host.operations.business_guest.runtime import guest_operation
    except ModuleNotFoundError as exc:
        if _plugins_absent(exc):
            return None
        raise
    return guest_operation(plugin_id, command)


def agent_guest(plugin_id: str, command: _Command) -> str | None:
    if plugin_id != "memstack-agent":
        return None
    try:
        from src.host.operations.agent_package.runtime import guest_operation
    except ModuleNotFoundError as exc:
        if _plugins_absent(exc):
            return None
        raise
    return guest_operation(plugin_id, command)


def runs_outside_process(name: str) -> bool:
    try:
        from src.host.operations.business_guest.runtime import (
            runs_outside_process as outside,
        )
    except ModuleNotFoundError as exc:
        if _plugins_absent(exc):
            return False
        raise
    return outside(name)
