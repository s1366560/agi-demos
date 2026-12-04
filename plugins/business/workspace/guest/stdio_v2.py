"""Negotiating entrypoint for hosts that support correlated guest calls."""

from typing import TYPE_CHECKING, cast

from plugins.business.guest_runtime.serve import main
from plugins.business.workspace.guest.dispatch import OPERATIONS

if TYPE_CHECKING:
    from collections.abc import Mapping

    from plugins.business.guest_runtime.serve import Handler


if __name__ == "__main__":
    main(cast("Mapping[str, Handler]", OPERATIONS), negotiate=True)
