"""Cap in-flight guest commands separately from the per-release publish slot."""

from __future__ import annotations

from collections.abc import Iterator
from contextlib import contextmanager
from threading import Lock

from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

GUEST_COMMANDS_PER_USER_PROJECT = 16

_inflight: dict[tuple[str, str, str], int] = {}
_lock = Lock()


@contextmanager
def admit_guest_command(user_id: str, scope_id: str, *, kind: str = "project") -> Iterator[None]:
    """Allow at most 16 guest commands for one authenticated user in one scope.

    Project and tenant commands keep separate counters. Neither counter is the
    per-release publish slot.
    """
    key = (kind, user_id, scope_id)
    with _lock:
        current = _inflight.get(key, 0)
        if current >= GUEST_COMMANDS_PER_USER_PROJECT:
            raise OptionalBusinessError("busy", "package concurrency limit reached")
        _inflight[key] = current + 1
    try:
        yield
    finally:
        with _lock:
            left = _inflight.get(key, 1) - 1
            if left <= 0:
                _inflight.pop(key, None)
            else:
                _inflight[key] = left
