"""Production endpoints for the signed optional-business runtime."""

from __future__ import annotations

import asyncio
import base64
import json
from collections.abc import AsyncGenerator, Awaitable, Callable
from typing import TYPE_CHECKING, Any, override

from anyio import CancelScope
from jsonschema.exceptions import SchemaError

from fastapi import Depends, HTTPException, Request
from fastapi.responses import JSONResponse, Response, StreamingResponse
from pydantic import BaseModel, ConfigDict, Field
from sqlalchemy.ext.asyncio import AsyncSession

from src.host.operations.application_runtime import GuestExecutionTarget
from src.host.operations.application_commands import PackageOperationContext
from src.configuration.config import get_settings
from src.host.packages.npm_source import fetch_npm_archive, npm_plugin_id
from src.host.packages.rich_pages import rich_page_resource
from src.host.packages.project_plugin_installation import ProjectPluginInstallationService
from src.domain.model.plugins.generated_v2 import ScopeKindV2, ScopeV2
from src.infrastructure.adapters.primary.web.dependencies import get_current_user
from src.infrastructure.adapters.primary.web.dependencies.plugin_scope_auth_v2 import (
    project_package_actor_can_execute,
    resolve_plugin_publication_scope_v2,
    resolve_plugin_read_scope_v2,
)
from src.infrastructure.adapters.secondary.persistence.database import get_db
from src.infrastructure.adapters.secondary.persistence.models import User
from src.infrastructure.i18n import gettext as _
from src.host.operations.project_package_audit import project_operation
from src.infrastructure.plugins.v2.project_package_execution import (
    dispatch_project_command,
    invoke_project_tool,
    project_page,
)
from src.infrastructure.plugins.v2.runtime_context import RuntimeV2Error
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    ScopeBindingV2,
    SignedPackageBytesV2,
)
from src.infrastructure.plugins.v2.plugin_namespace_store_v2 import PluginStorageError

if TYPE_CHECKING:
    from starlette.types import Send


class OptionalBusinessArchiveV2(BaseModel):
    model_config = ConfigDict(extra="forbid")
    tenant_id: str = Field(min_length=1, max_length=64)
    project_id: str = Field(min_length=1, max_length=64)
    archive_base64: str = Field(min_length=1, max_length=16 * 1024 * 1024)


class OptionalBusinessInstallV2(OptionalBusinessArchiveV2):
    expected_revision: int | None = Field(None, ge=0, strict=True)
    expected_digest: str | None = Field(None, pattern="^sha256:[a-f0-9]{64}$")
    approved_permissions: list[str] = Field(max_length=100)


class OptionalBusinessScopeV2(BaseModel):
    tenant_id: str = Field(min_length=1, max_length=64)
    project_id: str = Field(min_length=1, max_length=64)


class NpmReleaseRequest(OptionalBusinessScopeV2):
    model_config = ConfigDict(extra="forbid")
    package_name: str = Field(min_length=1, max_length=214)
    version: str = Field(min_length=1, max_length=128)


class OptionalBusinessMutationV2(OptionalBusinessScopeV2):
    expected_revision: int | None = Field(default=None, ge=0, strict=True)


class OptionalBusinessInvokeV2(OptionalBusinessScopeV2):
    expected_digest: str | None = Field(None, pattern="^sha256:[0-9a-f]{64}$")
    tool_name: str = Field(min_length=1, max_length=128)
    payload: dict[str, Any]


class OptionalBusinessCommandV2(OptionalBusinessScopeV2):
    payload: dict[str, Any] | None = None
    command_id: str = Field(min_length=1, max_length=128)
    expected_digest: str | None = Field(None, pattern="^sha256:[0-9a-f]{64}$")


class OptionalBusinessStorageV2(OptionalBusinessScopeV2):
    document: dict[str, Any]


def _service(
    request: Request,
    db: AsyncSession,
    tenant_id: str,
    project_id: str,
    *,
    actor_id: str | None = None,
) -> ProjectPluginInstallationService:
    keys = getattr(request.app.state, "plugin_marketplace_trusted_public_keys_v2", ())
    return ProjectPluginInstallationService(
        db,
        _binding(tenant_id, project_id),
        tuple(keys),
        actor_id=actor_id,
        guest_target=GuestExecutionTarget.from_state(request.app.state),
    )


def _scope(tenant_id: str, project_id: str) -> ScopeV2:
    return ScopeV2(kind=ScopeKindV2.PROJECT, tenant_id=tenant_id, project_id=project_id)


def _binding(tenant_id: str, project_id: str) -> ScopeBindingV2:
    return ScopeBindingV2(tenant_id=tenant_id, project_id=project_id)


def _http(error: Exception) -> HTTPException:
    if isinstance(error, RuntimeV2Error):
        status = 404 if error.code == "scope_resource_unavailable" else 403
        return HTTPException(status, _(str(error)))
    if isinstance(error, OptionalBusinessError):
        if error.code == "busy":
            return HTTPException(429, _("Package concurrency limit reached"))
        status = {
            "invalid_input": 422,
            "input_schema": 422,
            "output_schema": 500,
            "runtime_unavailable": 503,
            "page_not_found": 404,
            "npm_not_found": 404,
            "invalid_package": 400,
            "quota_exceeded": 413,
            "apply_failed": 409,
            "rollback_unavailable": 409,
            "conflict": 409,
        }.get(error.code, 403)
        return HTTPException(error.status or status, _(str(error)))
    return HTTPException(400, _(str(error)))


async def _authorize_write(db: AsyncSession, user: User, tenant_id: str, project_id: str) -> None:
    with project_operation("authorize.manage", actor_id=user.id, failures_only=True):
        try:
            await resolve_plugin_publication_scope_v2(
                db, current_user=user, requested_scope=_scope(tenant_id, project_id)
            )
        except RuntimeV2Error as exc:
            raise _http(exc) from exc


async def _authorize_execution(
    db: AsyncSession, user: User, tenant_id: str, project_id: str
) -> None:
    with project_operation("authorize.execute", actor_id=user.id, failures_only=True):
        try:
            fresh_user = await db.get(User, user.id, populate_existing=True)
            if fresh_user is None:
                raise HTTPException(403, _("Project execution permission is required"))
            allowed = await project_package_actor_can_execute(
                db, current_user=fresh_user, requested_scope=_scope(tenant_id, project_id)
            )
        except RuntimeV2Error as error:
            raise _http(error) from error
        if not allowed:
            raise HTTPException(403, _("Project execution permission is required"))


async def list_project_packages(
    tenant_id: str,
    project_id: str,
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
    known_revision: str | None = None,
) -> dict[str, Any]:
    try:
        await resolve_plugin_read_scope_v2(
            db, current_user=current_user, requested_scope=_scope(tenant_id, project_id)
        )
    except RuntimeV2Error as error:
        raise _http(error) from error
    from src.host.packages.catalog_directory import installed_directory

    packages = _service(request, db, tenant_id, project_id)
    return await installed_directory(
        request,
        db,
        tenant=tenant_id,
        project=project_id,
        principal=current_user.id,
        keys=packages.keys,
        verify=packages.reviewed_release,
        known_revision=known_revision,
    )


async def inspect_optional_business_v2(
    body: OptionalBusinessArchiveV2,
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> dict[str, Any]:
    await _authorize_write(db, current_user, body.tenant_id, body.project_id)
    try:
        service = _service(request, db, body.tenant_id, body.project_id, actor_id=current_user.id)
        package = await service.inspect(base64.b64decode(body.archive_base64, validate=True))
    except (ValueError, KeyError, TypeError, SchemaError, OptionalBusinessError) as exc:
        raise _http(exc) from exc
    return _inspection(package)


async def resolve_npm_release(
    body: NpmReleaseRequest,
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> dict[str, Any]:
    await _authorize_write(db, current_user, body.tenant_id, body.project_id)
    try:
        archive = await fetch_npm_archive(
            get_settings().package_npm_registry_url, body.package_name, body.version
        )
        service = _service(request, db, body.tenant_id, body.project_id, actor_id=current_user.id)
        package = await service.inspect(archive)
        if (
            package.plugin_id != npm_plugin_id(body.package_name, body.version)
            or package.version != body.version
        ):
            raise ValueError("Signed plugin identity differs from the npm release")
    except (ValueError, KeyError, TypeError, SchemaError, OptionalBusinessError) as exc:
        raise _http(exc) from exc
    return {**_inspection(package), "archive_base64": base64.b64encode(archive).decode()}


def _inspection(package: SignedPackageBytesV2) -> dict[str, Any]:
    return {
        "plugin_id": package.plugin_id,
        "version": package.version,
        "digest": package.digest,
        "permissions": sorted(package.approved_permissions),
        "kind": package.kind,
        "targets": list(package.targets),
        **(
            {
                "requires": [
                    {"alias": r.alias, "service": r.service, "version": r.version}
                    for r in package.services.requires
                ]
            }
            if package.services.requires
            else {}
        ),
        **(
            {
                "provides": [
                    {"service": r.service, "version": r.version} for r in package.services.provides
                ]
            }
            if package.services.provides
            else {}
        ),
    }


async def install_optional_business_v2(
    body: OptionalBusinessInstallV2,
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> dict[str, Any]:
    await _authorize_write(db, current_user, body.tenant_id, body.project_id)
    try:
        raw = base64.b64decode(body.archive_base64, validate=True)
        package, revision = await _service(
            request, db, body.tenant_id, body.project_id, actor_id=current_user.id
        ).record_selection(
            raw,
            frozenset(body.approved_permissions),
            current_user.id,
            expected_revision=body.expected_revision,
            expected_digest=body.expected_digest,
        )
    except (ValueError, KeyError, TypeError, SchemaError, OptionalBusinessError) as exc:
        raise _http(exc) from exc
    return {
        "status": "recorded",
        "desired_revision": revision,
        "plugin_id": package.plugin_id,
        "version": package.version,
        "digest": package.digest,
    }


async def projection_optional_business_v2(
    plugin_id: str,
    tenant_id: str,
    project_id: str,
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> dict[str, Any]:
    try:
        await resolve_plugin_read_scope_v2(
            db, current_user=current_user, requested_scope=_scope(tenant_id, project_id)
        )
    except RuntimeV2Error as exc:
        raise _http(exc) from exc
    return await _service(request, db, tenant_id, project_id).projection(plugin_id)


async def _mutate(
    plugin_id: str,
    body: OptionalBusinessMutationV2,
    request: Request,
    current_user: User,
    db: AsyncSession,
    action: str,
) -> dict[str, Any]:
    await _authorize_write(db, current_user, body.tenant_id, body.project_id)
    try:
        view = await _service(
            request, db, body.tenant_id, body.project_id, actor_id=current_user.id
        ).mutate(plugin_id, action, expected_revision=body.expected_revision)
    except (ValueError, OptionalBusinessError, PluginStorageError) as exc:
        raise _http(exc) from exc
    return {
        "status": action,
        "runtime_phase": view["runtime_phase"],
        "retention": view["retention"],
    }


async def enable_optional_business_v2(
    plugin_id: str,
    body: OptionalBusinessMutationV2,
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> dict[str, Any]:
    return await _mutate(plugin_id, body, request, current_user, db, "enable")


async def disable_optional_business_v2(
    plugin_id: str,
    body: OptionalBusinessMutationV2,
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> dict[str, Any]:
    return await _mutate(plugin_id, body, request, current_user, db, "disable")


async def uninstall_optional_business_v2(
    plugin_id: str,
    body: OptionalBusinessMutationV2,
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> dict[str, Any]:
    return await _mutate(plugin_id, body, request, current_user, db, "uninstall")


async def purge_optional_business_v2(
    plugin_id: str,
    body: OptionalBusinessMutationV2,
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> dict[str, Any]:
    return await _mutate(plugin_id, body, request, current_user, db, "purge")


async def rollback_optional_business_v2(
    plugin_id: str,
    body: OptionalBusinessMutationV2,
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> dict[str, Any]:
    return await _mutate(plugin_id, body, request, current_user, db, "rollback")


async def invoke_optional_business_v2(
    plugin_id: str,
    body: OptionalBusinessInvokeV2,
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> dict[str, Any]:
    await _authorize_execution(db, current_user, body.tenant_id, body.project_id)
    try:
        scope = _binding(body.tenant_id, body.project_id)
        return await _service(
            request, db, body.tenant_id, body.project_id, actor_id=current_user.id
        ).call_active(
            plugin_id,
            lambda package: invoke_project_tool(package, scope, body.tool_name, body.payload),
            operation_kind="tool",
            expected_digest=body.expected_digest,
            check_access=lambda: _authorize_execution(
                db, current_user, body.tenant_id, body.project_id
            ),
        )
    except (ValueError, OptionalBusinessError, PluginStorageError) as exc:
        raise _http(exc) from exc


class _InvocationStream(StreamingResponse):
    def __init__(self, events: AsyncGenerator[bytes, None]) -> None:
        self._events = events
        super().__init__(
            events,
            media_type="application/x-ndjson",
            headers={"Cache-Control": "no-store", "X-Accel-Buffering": "no"},
        )

    @override
    async def stream_response(self, send: Send) -> None:
        try:
            await super().stream_response(send)
        finally:
            # A disconnected socket can interrupt send() after the generator yielded a chunk.
            with CancelScope(shield=True):
                await self._events.aclose()


async def stream_optional_business_v2(
    plugin_id: str,
    body: OptionalBusinessInvokeV2,
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> StreamingResponse:
    return await _package_stream(plugin_id, body, request, current_user, db)


async def _stream_operation(
    package: SignedPackageBytesV2,
    scope: ScopeBindingV2,
    body: OptionalBusinessInvokeV2 | OptionalBusinessCommandV2,
    progress: Callable[[dict[str, Any]], Awaitable[None]],
    application: PackageOperationContext,
) -> dict[str, Any]:
    if isinstance(body, OptionalBusinessCommandV2):
        return await dispatch_project_command(
            package, scope, body.command_id, body.payload, progress, application
        )
    from src.infrastructure.plugins.v2.project_notifications import notification_delivery

    return await invoke_project_tool(
        package,
        scope,
        body.tool_name,
        body.payload,
        notification_delivery(package, scope, progress),
    )


def _stream_error(error: Exception) -> dict[str, Any]:
    failure = error if isinstance(error, HTTPException) else _http(error)
    code = getattr(error, "code", None) or (
        "forbidden" if failure.status_code in {401, 403} else "package_stream_failed"
    )
    return {
        "type": "error",
        "code": code,
        "status": failure.status_code,
        "detail": str(failure.detail)[:512],
    }


async def _stream_frames(
    queue: asyncio.Queue[dict[str, Any]],
    request: Request,
    authorize_notification: Callable[[], Awaitable[None]] | None = None,
) -> AsyncGenerator[bytes, None]:
    while True:
        try:
            message = await asyncio.wait_for(queue.get(), timeout=2.0)
        except TimeoutError:
            if await request.is_disconnected():
                break
            message = {"type": "keepalive"}
        if authorize_notification is not None and message["type"] != "error":
            try:
                await authorize_notification()
            except (HTTPException, OptionalBusinessError) as error:
                message = _stream_error(error)
        if message["type"] == "keepalive":
            yield b'{"type":"keepalive"}\n'
            continue
        yield (json.dumps(message, ensure_ascii=False, allow_nan=False) + "\n").encode()
        if message["type"] != "progress":
            break


async def _package_stream(
    plugin_id: str,
    body: OptionalBusinessInvokeV2 | OptionalBusinessCommandV2,
    request: Request,
    current_user: User,
    db: AsyncSession,
) -> StreamingResponse:
    await _authorize_execution(db, current_user, body.tenant_id, body.project_id)
    service = _service(request, db, body.tenant_id, body.project_id, actor_id=current_user.id)
    scope = _binding(body.tenant_id, body.project_id)
    try:
        pin, package = await service.pin_active_release(plugin_id, body.expected_digest)
    except (ValueError, OptionalBusinessError) as error:
        raise _http(error) from error
    from src.host.runtime.admission_ticket import issue_admission_ticket

    ticket = issue_admission_ticket(user_id=service.actor_id or "", pin=pin)
    subscription = (
        isinstance(body, OptionalBusinessCommandV2)
        and (body.payload or {}).get("action") == "subscribe_event"
    )

    async def events() -> AsyncGenerator[bytes, None]:
        queue: asyncio.Queue[dict[str, Any]] = asyncio.Queue(maxsize=16)

        async def authorize_delivery() -> None:
            await _authorize_execution(db, current_user, body.tenant_id, body.project_id)
            await service.present_admission(ticket)

        async def progress(data: dict[str, Any]) -> None:
            if not subscription:
                await authorize_delivery()
            await queue.put({"type": "progress", "data": data})

        verified_keys = service.keys if subscription else ()

        async def authorize_notification() -> None:
            nonlocal verified_keys
            # The source may be blocked in its own database call. Recheck membership
            # and the release epoch on a fresh transaction immediately before delivery.
            async with AsyncSession(bind=db.bind, expire_on_commit=False) as fresh:
                await _authorize_execution(fresh, current_user, body.tenant_id, body.project_id)
                current = _service(
                    request, fresh, body.tenant_id, body.project_id, actor_id=current_user.id
                )
                await current.present_admission(
                    ticket, require_active=True, verified_keys=verified_keys
                )
                verified_keys = current.keys

        async def execute() -> None:
            try:
                result = await service.call_active(
                    plugin_id,
                    lambda admitted: _stream_operation(
                        admitted,
                        scope,
                        body,
                        progress,
                        PackageOperationContext(request, db, current_user, scope),
                    ),
                    application_command=body.command_id
                    if isinstance(body, OptionalBusinessCommandV2)
                    else None,
                    operation_kind="command"
                    if isinstance(body, OptionalBusinessCommandV2)
                    else "tool",
                    expected_digest=pin.digest,
                    admitted=pin,
                    admitted_package=package,
                    check_access=authorize_delivery,
                )
                await authorize_delivery()
            except (ValueError, OptionalBusinessError, HTTPException) as error:
                await queue.put(_stream_error(error))
            except Exception:
                await queue.put(
                    {
                        "type": "error",
                        "code": "package_stream_failed",
                        "status": 500,
                        "detail": _("Package execution failed"),
                    }
                )
            else:
                await queue.put({"type": "result", "data": result})

        task = asyncio.create_task(execute())
        try:
            async for frame in _stream_frames(
                queue, request, authorize_notification if subscription else None
            ):
                yield frame
        finally:
            # The ASGI disconnect scope is already cancelled. Let the worker drain its
            # call and relinquish its container and database lease before the response returns.
            with CancelScope(shield=True):
                _cancel_requested = task.cancel()
                _outcome = await asyncio.gather(task, return_exceptions=True)

    return _InvocationStream(events())


async def command_optional_business_v2(
    plugin_id: str,
    body: OptionalBusinessCommandV2,
    request: Request,
    stream: bool = False,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> Response:
    if stream:
        return await _package_stream(plugin_id, body, request, current_user, db)
    await _authorize_execution(db, current_user, body.tenant_id, body.project_id)
    try:
        scope = _binding(body.tenant_id, body.project_id)
        result = await _service(
            request, db, body.tenant_id, body.project_id, actor_id=current_user.id
        ).call_active(
            plugin_id,
            lambda package: dispatch_project_command(
                package,
                scope,
                body.command_id,
                body.payload,
                application=PackageOperationContext(request, db, current_user, scope),
            ),
            application_command=body.command_id,
            operation_kind="command",
            expected_digest=body.expected_digest,
            check_access=lambda: _authorize_execution(
                db, current_user, body.tenant_id, body.project_id
            ),
        )
        return JSONResponse(result)
    except (ValueError, OptionalBusinessError, PluginStorageError) as exc:
        raise _http(exc) from exc


async def put_optional_business_storage_v2(
    plugin_id: str,
    item_key: str,
    body: OptionalBusinessStorageV2,
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> dict[str, str]:
    await _authorize_write(db, current_user, body.tenant_id, body.project_id)
    try:
        await _service(
            request, db, body.tenant_id, body.project_id, actor_id=current_user.id
        ).storage(plugin_id, item_key, body.document)
    except (ValueError, OptionalBusinessError, PluginStorageError) as exc:
        raise _http(exc) from exc
    return {"status": "stored"}


async def get_optional_business_storage_v2(
    plugin_id: str,
    item_key: str,
    tenant_id: str,
    project_id: str,
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> dict[str, Any]:
    try:
        await resolve_plugin_read_scope_v2(
            db, current_user=current_user, requested_scope=_scope(tenant_id, project_id)
        )
    except RuntimeV2Error as exc:
        raise _http(exc) from exc
    try:
        return await _service(request, db, tenant_id, project_id).storage(plugin_id, item_key, None)
    except (ValueError, OptionalBusinessError, PluginStorageError) as exc:
        raise _http(exc) from exc


async def ui_optional_business_v2(
    plugin_id: str,
    tenant_id: str,
    project_id: str,
    target: str,
    request: Request,
    expected_digest: str | None = None,
    page_id: str | None = None,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> dict[str, Any]:
    try:
        await resolve_plugin_read_scope_v2(
            db, current_user=current_user, requested_scope=_scope(tenant_id, project_id)
        )
    except RuntimeV2Error as exc:
        raise _http(exc) from exc
    try:
        package = await _service(request, db, tenant_id, project_id).active_release(
            plugin_id, expected_digest=expected_digest
        )
        if page_id is not None:
            if expected_digest is None:
                raise OptionalBusinessError(
                    "invalid_package", "rich pages require a release digest"
                )
            return rich_page_resource(package, page_id, target)
        return project_page(package, target)
    except (ValueError, OptionalBusinessError, PluginStorageError) as exc:
        raise _http(exc) from exc
