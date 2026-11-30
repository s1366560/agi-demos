"""Frontend plugin slot contract."""

from __future__ import annotations

from dataclasses import dataclass

from .generated_ui_slots import UiSlotKind

__all__ = ["UiSlotDefinition", "UiSlotKind"]


@dataclass(frozen=True)
class UiSlotDefinition:
    """One signed frontend module contribution."""

    plugin_id: str
    slot: UiSlotKind
    id: str
    module_ref: str
    permission: str
    sandbox: bool = True
