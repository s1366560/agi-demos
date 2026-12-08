"""Dispatch one reflection read through the active Agent package (T1e-1)."""

from __future__ import annotations

from typing import Any

from fastapi import HTTPException, Request
from sqlalchemy import select
from sqlalchemy.ext.asyncio import AsyncSession

from src.domain.model.plugins.generated_v2 import ScopeKindV2, ScopeV2
from src.host.operations.application_commands import PackageOperationContext
from src.host.packages.project_plugin_installation import ProjectPluginInstallationService
from src.infrastructure.adapters.primary.web.dependencies.plugin_scope_auth_v2 import (
    resolve_plugin_read_scope_v2,
)
from src.infrastructure.adapters.secondary.persistence.models import Project, User
from src.infrastructure.i18n import gettext as _
from src.infrastructure.plugins.v2.project_package_execution import dispatch_project_command
from src.infrastructure.plugins.v2.runtime import RuntimeV2Error
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    ScopeBindingV2,
)

_AGENT_PLUGIN_ID = "memstack-agent"
_REFLECTION_ERRORS = {
    "forbidden": (403, "Agent package is not authorized for this project"),
    "not_enabled": (503, "Agent package is not available for this project"),
    "runtime_unavailable": (503, "Agent package runtime is unavailable"),
}


def _http_reflection_error(error: Exception) -> HTTPException:
    if isinstance(error, OptionalBusinessError):
        status, message = _REFLECTION_ERRORS.get(
            error.code, (503, "Agent package is not available for this project")
        )
        return HTTPException(status, _(message))
    if isinstance(error, RuntimeV2Error):
        if error.code == "scope_read_forbidden":
            return HTTPException(403, _("Access denied to project"))
        if error.code == "scope_resource_unavailable":
            return HTTPException(404, _("Project not found"))
        return HTTPException(503, _("Agent package runtime is unavailable"))
    return HTTPException(400, _("Invalid Agent package request"))


async def run_reflection_command(
    request: Request,
    db: AsyncSession,
    current_user: User,
    *,
    project_id: str,
    command_id: str,
    limit: int,
) -> dict[str, Any]:
    """Authorize the project read, pin the Agent package, and dispatch one command."""
    tenant_id = await db.scalar(select(Project.tenant_id).where(Project.id == project_id))
    if not isinstance(tenant_id, str) or not tenant_id:
        raise HTTPException(404, _("Project not found"))
    fresh_user = await db.get(User, current_user.id, populate_existing=True)
    if fresh_user is None:
        raise HTTPException(403, _("Access denied to project"))
    scope_v2 = ScopeV2(
        kind=ScopeKindV2.PROJECT,
        tenant_id=tenant_id,
        project_id=project_id,
    )
    # The read scope resolves the project's tenant and validates tenant/project membership.
    try:
        authorized = await resolve_plugin_read_scope_v2(
            db,
            current_user=fresh_user,
            requested_scope=scope_v2,
        )
    except RuntimeV2Error as error:
        raise _http_reflection_error(error) from error
    tenant_id = authorized.tenant_id
    if not isinstance(tenant_id, str) or not tenant_id:
        raise HTTPException(404, _("Project not found"))

    scope = ScopeBindingV2(tenant_id=tenant_id, project_id=project_id)
    keys = getattr(request.app.state, "plugin_marketplace_trusted_public_keys_v2", ())
    service = ProjectPluginInstallationService(
        db,
        scope,
        tuple(keys),
        actor_id=str(fresh_user.id),
    )
    context = PackageOperationContext(request, db, fresh_user, scope)
    payload = {"project_id": project_id, "limit": limit}
    try:
        result = await service.call_active(
            _AGENT_PLUGIN_ID,
            lambda package: dispatch_project_command(
                package,
                scope,
                command_id,
                payload,
                application=context,
            ),
            application_command=command_id,
            operation_kind="command",
        )
    except (OptionalBusinessError, RuntimeV2Error) as error:
        raise _http_reflection_error(error) from error
    if not isinstance(result, dict):
        raise HTTPException(502, _("Invalid Agent package response"))
    return result


__all__ = ["run_reflection_command"]
