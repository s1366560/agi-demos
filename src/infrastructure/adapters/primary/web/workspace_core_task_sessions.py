"""Cloud task-session saga with Avernet Workspace Core as Workspace authority."""

from __future__ import annotations

from typing import Any

from fastapi import APIRouter, Depends, FastAPI, HTTPException, Request, status
from fastapi.responses import JSONResponse
from sqlalchemy.ext.asyncio import AsyncSession

from plugins.business.agent.backend.builtin.task_session_application import (
    TaskSessionCommandV2,
    TaskSessionIdempotencyConflictV2,
    TaskSessionProjectAccessDeniedV2,
    TaskSessionProjectNotFoundV2,
    TaskSessionSagaUnavailableV2,
    TaskSessionWorkspaceAccessRequiredV2,
    TaskSessionWorkspaceInvalidV2,
    TaskSessionWorkspaceNotFoundV2,
    TaskSessionWorkspaceUnavailableV2,
)
from src.domain.model.auth.user import User
from src.infrastructure.adapters.primary.web.dependencies import get_current_user
from src.infrastructure.adapters.primary.web.routers.task_sessions import CreateTaskSessionRequest
from src.infrastructure.adapters.primary.web.task_session_application_authority_v2 import (
    task_session_application_authority_v2,
)
from src.infrastructure.adapters.primary.web.workspace_authority import (
    workspace_core_unavailable_error,
)
from src.infrastructure.adapters.secondary.persistence.database import get_db
from src.infrastructure.i18n import gettext as _

router = APIRouter(
    prefix="/api/v1/tenants/{tenant_id}/projects/{project_id}/task-sessions",
    tags=["task-sessions"],
)


@router.get("/capabilities")
async def avernet_task_session_capabilities() -> dict[str, Any]:
    """Advertise the Core-owned atomic task-session command."""
    return {
        "schema_version": 2,
        "atomic_creation": True,
        "initial_conversation_mode": "workspace",
        "initial_plan_mode": "plan",
        "workspace_agent_policy": True,
        "workspace_authority": "avernet",
        "capability_version": "avernet-task-session-v1",
    }


@router.post("", response_model=None)
async def create_avernet_task_session(
    tenant_id: str,
    project_id: str,
    body: CreateTaskSessionRequest,
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> dict[str, Any] | JSONResponse:
    """Commit Core state first, then recoverably correlate the platform Conversation."""
    command = TaskSessionCommandV2(
        tenant_id=tenant_id,
        project_id=project_id,
        actor_id=str(current_user.id),
        actor_email=current_user.email,
        actor_is_superuser=bool(getattr(current_user, "is_superuser", False)),
        idempotency_key=body.idempotency_key,
        workspace=body.workspace.model_dump(mode="json", exclude_none=True),
        conversation_title=body.conversation.title.strip(),
        capability_mode=body.conversation.capability_mode,
        initial_message_content=body.initial_message.content,
        context_items=tuple(
            item.model_dump(mode="json", exclude_none=True)
            for item in body.initial_message.context_items
        ),
        workspace_policy=(
            body.workspace_policy.model_dump(mode="json")
            if body.workspace_policy is not None
            else None
        ),
        payload=body.model_dump(mode="json"),
    )
    try:
        async with task_session_application_authority_v2(
            request=request,
            current_user=current_user,
            db=db,
        ) as authority:
            result = await authority.services.create(
                command,
                core_client_factory=authority.core_client_factory,
            )
    except TaskSessionIdempotencyConflictV2:
        return JSONResponse(
            status_code=status.HTTP_409_CONFLICT,
            content={
                "code": "TASK_SESSION_IDEMPOTENCY_CONFLICT",
                "detail": _("Task session idempotency conflict"),
            },
        )
    except TaskSessionProjectNotFoundV2 as exc:
        raise HTTPException(status_code=404, detail=_("Project not found")) from exc
    except TaskSessionProjectAccessDeniedV2 as exc:
        raise HTTPException(status_code=403, detail=_("Access denied")) from exc
    except TaskSessionWorkspaceAccessRequiredV2 as exc:
        raise HTTPException(status_code=403, detail=_("Workspace access required")) from exc
    except TaskSessionWorkspaceNotFoundV2 as exc:
        raise HTTPException(status_code=404, detail=_("Workspace not found")) from exc
    except TaskSessionWorkspaceUnavailableV2 as exc:
        raise workspace_core_unavailable_error() from exc
    except TaskSessionWorkspaceInvalidV2 as exc:
        raise HTTPException(status_code=422, detail=_("Workspace is invalid")) from exc
    except TaskSessionSagaUnavailableV2 as exc:
        raise _platform_saga_unavailable() from exc
    return {
        "replayed": result.replayed,
        "workspace": dict(result.workspace),
        "conversation": dict(result.conversation),
        "initial_message": dict(result.initial_message),
        "policy": dict(result.policy) if result.policy is not None else None,
        "capability_version": result.capability_version,
    }


def _platform_saga_unavailable() -> HTTPException:
    return HTTPException(
        status_code=status.HTTP_503_SERVICE_UNAVAILABLE,
        detail={
            "code": "TASK_SESSION_SAGA_RETRYABLE",
            "reason": "task_session_platform_commit_failed",
        },
    )


def register_task_session_routes(app: FastAPI) -> None:
    """Register the Avernet-owned task-session authority."""
    app.include_router(router)
