"""Map admitted command names onto guest shapers."""

from __future__ import annotations

from plugins.business.billing.guest.commands import OPERATIONS
from src.infrastructure.plugins.sdk_path import legacy_guest_tools

TOOLS = legacy_guest_tools("memstack-billing")

__all__ = ["OPERATIONS", "TOOLS"]
