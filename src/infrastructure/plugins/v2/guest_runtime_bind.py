"""Composition root for the business guest. ``src/host`` does not import it."""

from __future__ import annotations

import importlib.util


def bind_packaged_guest_runtime() -> None:
    if importlib.util.find_spec("plugins.business.guest_runtime") is None:
        return
    from plugins.business.guest_runtime.bind_host import bind_host

    bind_host()
