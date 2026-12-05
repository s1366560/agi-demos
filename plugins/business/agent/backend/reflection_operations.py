"""Guest command handlers for reflection reads (T1e-1)."""

from __future__ import annotations

from typing import Any

from plugins.business.agent.guest.binding import CommandError, Progress, current


def _project_id(payload: dict[str, Any]) -> str:
    project_id = payload.get("project_id")
    if not isinstance(project_id, str) or not project_id.strip():
        raise CommandError("invalid_input", "project_id is required")
    return project_id


def _limit(payload: dict[str, Any]) -> int:
    limit = payload.get("limit", 100)
    if not isinstance(limit, int) or isinstance(limit, bool) or not 1 <= limit <= 500:
        raise CommandError("invalid_input", "limit must be an integer between 1 and 500")
    return limit


async def playbooks(_ctx: object, payload: dict[str, Any], _progress: Progress | None) -> dict[str, Any]:
    """Read one project's playbooks through the host reflection read port."""
    project_id = _project_id(payload)
    limit = _limit(payload)
    return {"items": await current().reflection_playbooks(project_id=project_id, limit=limit)}


async def verdicts(_ctx: object, payload: dict[str, Any], _progress: Progress | None) -> dict[str, Any]:
    """Read one project's reflection verdicts through the host read port."""
    project_id = _project_id(payload)
    limit = _limit(payload)
    return {"items": await current().reflection_verdicts(project_id=project_id, limit=limit)}


__all__ = ["playbooks", "verdicts"]
