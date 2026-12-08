"""Host-owned handle for business code that stays outside ``src/host``.

The composition root binds the implementation. Until it does, guest execution
fails closed instead of importing a business package from the host.
"""

from __future__ import annotations

from collections.abc import Callable, Mapping
from dataclasses import dataclass
from types import ModuleType
from typing import Any


@dataclass(frozen=True, slots=True)
class GuestBinding:
    capabilities: Mapping[str, str]
    data_plane: ModuleType
    loopback: ModuleType
    attachments: ModuleType
    agent_channel_document: Callable[[], dict[str, Any]]


_binding: GuestBinding | None = None


def bind_guest_runtime(binding: GuestBinding) -> None:
    global _binding
    _binding = binding


def reset_guest_binding() -> None:
    global _binding
    _binding = None


def current_guest_binding() -> GuestBinding | None:
    return _binding


def require_guest_binding() -> GuestBinding:
    if _binding is None:
        from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

        raise OptionalBusinessError("runtime_unavailable", "guest runtime is not bound")
    return _binding
