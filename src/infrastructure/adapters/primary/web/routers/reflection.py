"""Read-only API surface for the reflection / playbook loop.

Exposes:
- ``GET /api/v1/projects/{project_id}/playbooks`` — distilled playbooks
- ``GET /api/v1/projects/{project_id}/reflection-verdicts`` — audit log

Both endpoints authorize the project read and dispatch the active Agent package
command; the package shapes the response.
"""

from __future__ import annotations

import logging
from typing import Any

from fastapi import APIRouter, Depends, Query, Request
from pydantic import BaseModel
from sqlalchemy.ext.asyncio import AsyncSession

from src.infrastructure.adapters.primary.web.dependencies import get_current_user
from src.infrastructure.adapters.secondary.persistence.database import get_db
from src.infrastructure.adapters.secondary.persistence.models import User
from src.infrastructure.plugins.v2.reflection_package_execution import run_reflection_command

router = APIRouter(prefix="/api/v1/projects", tags=["reflection"])
logger = logging.getLogger(__name__)


class PlaybookView(BaseModel):
    id: str
    project_id: str
    name: str
    status: str
    trigger: dict[str, Any]
    steps: list[dict[str, Any]]
    hit_count: int
    last_used_at: str | None
    created_at: str
    updated_at: str


class PlaybooksResponse(BaseModel):
    items: list[PlaybookView]


class VerdictView(BaseModel):
    id: str
    project_id: str
    action: str
    playbook_id: str | None
    rationale: str
    proposed_payload: dict[str, Any] | None
    created_at: str


class VerdictsResponse(BaseModel):
    items: list[VerdictView]


@router.get(
    "/{project_id}/playbooks",
    response_model=PlaybooksResponse,
)
async def list_playbooks(
    project_id: str,
    request: Request,
    limit: int = Query(default=100, ge=1, le=500),
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> PlaybooksResponse:
    """Return all playbooks visible to the caller for this project."""
    result = await run_reflection_command(
        request,
        db,
        current_user,
        project_id=project_id,
        command_id="reflection-playbooks",
        limit=limit,
    )
    return PlaybooksResponse.model_validate(result)


@router.get(
    "/{project_id}/reflection-verdicts",
    response_model=VerdictsResponse,
)
async def list_reflection_verdicts(
    project_id: str,
    request: Request,
    limit: int = Query(default=100, ge=1, le=500),
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> VerdictsResponse:
    """Return the most-recent reflection verdicts for this project."""
    result = await run_reflection_command(
        request,
        db,
        current_user,
        project_id=project_id,
        command_id="reflection-verdicts",
        limit=limit,
    )
    return VerdictsResponse.model_validate(result)


__all__ = ["router"]
