"""Map admitted command names onto guest shapers."""

from __future__ import annotations

from plugins.business.environments.guest.commands import OPERATIONS
from src.infrastructure.plugins.sdk_path import legacy_guest_tools

TOOLS = legacy_guest_tools("memstack-environments")

__all__ = ["OPERATIONS", "TOOLS"]
