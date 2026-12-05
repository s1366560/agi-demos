"""Capability table bound by the business package. The host does not import it."""

from __future__ import annotations

from src.host.operations.guest_binding import require_guest_binding


def __getattr__(name: str) -> object:
    if name == "CAPABILITIES":
        return require_guest_binding().capabilities
    raise AttributeError(name)
