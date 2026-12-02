"""Read-only API surface for the reflection / playbook loop.

Exposes:
- ``GET /api/v1/projects/{project_id}/playbooks`` — distilled playbooks
- ``GET /api/v1/projects/{project_id}/reflection-verdicts`` — audit log

Both endpoints require the calling user to be a member of the project,
matching the access policy used by ``/api/v1/projects/{id}``.
"""

from __future__ import annotations

import logging
from typing import Any

from fastapi import APIRouter, Depends, HTTPException, Query, status
from pydantic import BaseModel

from plugins.business.agent.backend.builtin.reflection_application import (
    playbooks_payload,
    verdicts_payload,
)
from src.infrastructure.adapters.primary.web.dependencies import get_current_user
from src.infrastructure.adapters.primary.web.reflection_application_authority_v2 import (
    ReflectionApplicationAuthorityV2,
    reflection_application_authority_dependency_v2,
)
from src.infrastructure.adapters.secondary.persistence.models import User
from src.infrastructure.i18n import gettext as _
from src.infrastructure.plugins.v2.reflection_provider import (
    ReflectionApplicationServicesV2,
)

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


async def _ensure_member(
    *, services: ReflectionApplicationServicesV2, user_id: str, project_id: str
) -> None:
    if not await services.membership.contains(user_id=user_id, project_id=project_id):
        raise HTTPException(
            status_code=status.HTTP_403_FORBIDDEN,
            detail=_("Access denied to project"),
        )


@router.get(
    "/{project_id}/playbooks",
    response_model=PlaybooksResponse,
)
async def list_playbooks(
    project_id: str,
    limit: int = Query(default=100, ge=1, le=500),
    current_user: User = Depends(get_current_user),
    reflection_application: ReflectionApplicationAuthorityV2 = Depends(
        reflection_application_authority_dependency_v2
    ),
) -> PlaybooksResponse:
    """Return all playbooks visible to the caller for this project."""
    services = reflection_application.services
    await _ensure_member(services=services, user_id=current_user.id, project_id=project_id)
    items = await playbooks_payload(services, project_id=project_id, limit=limit)
    return PlaybooksResponse(items=[PlaybookView.model_validate(item) for item in items])


@router.get(
    "/{project_id}/reflection-verdicts",
    response_model=VerdictsResponse,
)
async def list_reflection_verdicts(
    project_id: str,
    limit: int = Query(default=100, ge=1, le=500),
    current_user: User = Depends(get_current_user),
    reflection_application: ReflectionApplicationAuthorityV2 = Depends(
        reflection_application_authority_dependency_v2
    ),
) -> VerdictsResponse:
    """Return the most-recent reflection verdicts for this project."""
    services = reflection_application.services
    await _ensure_member(services=services, user_id=current_user.id, project_id=project_id)
    items = await verdicts_payload(services, project_id=project_id, limit=limit)
    return VerdictsResponse(items=[VerdictView.model_validate(item) for item in items])


__all__ = ["router"]
