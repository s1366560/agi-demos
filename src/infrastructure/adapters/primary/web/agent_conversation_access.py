"""Conversation ACL shared by public Agent routes and bound host callbacks."""

from fastapi import HTTPException, Request
from sqlalchemy.ext.asyncio import AsyncSession

from src.domain.model.agent import Conversation
from src.infrastructure.adapters.primary.web.workspace_authority import require_workspace_scope
from src.infrastructure.adapters.secondary.persistence.models import User
from src.infrastructure.i18n import gettext as _
from src.infrastructure.plugins.v2.signed_optional_business_v2 import ScopeBindingV2

_TENANT_ADMIN_ROLES = frozenset({"admin", "owner"})


async def get_accessible_conversation(
    conversation_id: str,
    user: User,
    db: AsyncSession,
    request: Request,
    *,
    expected_scope: ScopeBindingV2 | None = None,
) -> Conversation:
    from src.infrastructure.adapters.primary.web.routers.agent.access import get_tenant_role
    from src.infrastructure.adapters.secondary.persistence.sql_conversation_repository import (
        SqlConversationRepository,
    )

    conversation_repo = SqlConversationRepository(db)
    conversation = await conversation_repo.find_by_id(conversation_id)
    if not conversation:
        raise HTTPException(status_code=404, detail=_("Conversation not found"))

    if expected_scope is not None and (
        conversation.tenant_id != expected_scope.tenant_id
        or conversation.project_id != expected_scope.project_id
    ):
        raise HTTPException(status_code=404, detail=_("Conversation not found"))

    tenant_role = await get_tenant_role(db, user, conversation.tenant_id)
    if tenant_role is None:
        raise HTTPException(status_code=403, detail=_("Access denied to this conversation"))
    if conversation.user_id == user.id or tenant_role in _TENANT_ADMIN_ROLES:
        return conversation
    if _is_workspace_conversation(conversation) and await _has_workspace_access(
        db=db,
        request=request,
        user=user,
        tenant_id=conversation.tenant_id,
        project_id=conversation.project_id,
        workspace_id=_workspace_id_from_conversation(conversation),
    ):
        return conversation

    raise HTTPException(status_code=403, detail=_("Access denied to this conversation"))


def _is_workspace_conversation(conversation: Conversation) -> bool:
    if getattr(conversation, "workspace_id", None):
        return True
    metadata = getattr(conversation, "metadata", None)
    if isinstance(metadata, dict) and metadata.get("workspace_id"):
        return True
    conversation_id = str(getattr(conversation, "id", ""))
    return conversation_id.startswith("workspace-") or conversation_id.startswith("workspace-chat:")


def _workspace_id_from_conversation(conversation: Conversation) -> str | None:
    workspace_id = getattr(conversation, "workspace_id", None)
    if workspace_id:
        return str(workspace_id)
    metadata = getattr(conversation, "metadata", None)
    if isinstance(metadata, dict) and metadata.get("workspace_id"):
        return str(metadata["workspace_id"])
    conversation_id = str(getattr(conversation, "id", ""))
    if conversation_id.startswith("workspace-chat:"):
        return conversation_id.split(":", 1)[1] or None
    return None


async def _has_workspace_access(
    *,
    db: AsyncSession,
    request: Request,
    user: User,
    tenant_id: str,
    project_id: str,
    workspace_id: str | None,
) -> bool:
    if not workspace_id:
        return False

    del db
    try:
        await require_workspace_scope(
            request,
            tenant_id=tenant_id,
            project_id=project_id,
            workspace_id=workspace_id,
            user_id=str(user.id),
            is_superuser=bool(getattr(user, "is_superuser", False)),
        )
    except HTTPException as exc:
        if exc.status_code in {403, 404}:
            return False
        raise
    return True
