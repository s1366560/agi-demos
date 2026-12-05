"""Host data plane for an agent command guest.

Routes run as the admitted actor. The caller's bearer token is not copied.
"""

from __future__ import annotations

import base64
import json
from collections.abc import Awaitable, Callable, Mapping
from typing import Any, cast
from urllib.parse import urlencode

from sqlalchemy import select

from src.host.operations.agent_package.admission import admit
from src.host.operations.agent_package.turn_stream import actor_control, stream_follow, stream_turn
from src.host.operations.application_commands import PackageOperationContext
from src.host.operations.business_guest.grant import (
    GrantWitness,
    GuestInvocationGrant,
    ensure_current,
    ensure_data,
    ensure_http,
    ensure_write,
)
from src.host.operations.tenant_commands import TenantPackageContext
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

type Progress = Callable[[dict[str, Any]], Awaitable[None]]


class HostBridge:
    def __init__(
        self,
        ctx: PackageOperationContext | TenantPackageContext,
        grant: GuestInvocationGrant,
        witness: GrantWitness,
        *,
        event_query_input: dict[str, Any] | None = None,
    ) -> None:
        self.ctx = ctx
        self.grant = grant
        self.witness = witness
        self._event_query_input = event_query_input
        self.user_id = str(ctx.user.id)
        self.tenant_id = ctx.scope.tenant_id
        self.project_id = getattr(ctx.scope, "project_id", None)

    async def _current(self) -> None:
        await ensure_current(self.grant, self.witness)

    def _scope(self) -> tuple[str | None, str | None]:
        tenant = self.tenant_id if isinstance(self.tenant_id, str) else None
        project = self.project_id if isinstance(self.project_id, str) else None
        return tenant, project

    def _absolute_path(self, path: str, *, project_route: bool, absolute: bool) -> str:
        if not isinstance(path, str) or not path:
            raise OptionalBusinessError("forbidden", "http route is not granted")
        if absolute:
            return path
        if project_route:
            project = self.project_id if isinstance(self.project_id, str) else None
            if not project:
                raise OptionalBusinessError("forbidden", "http route is not granted")
            return f"/api/v1/projects/{project}/{path}"
        return "/api/v1/agent/" + path

    async def http(
        self,
        method: str,
        path: str,
        *,
        project_route: bool = False,
        body: dict[str, Any] | None = None,
        query: dict[str, Any] | None = None,
        absolute: bool = False,
        headers: object = None,
    ) -> dict[str, Any]:
        await self._current()
        resolved = self._absolute_path(path, project_route=project_route, absolute=absolute)
        tenant, project = self._scope()
        ensure_http(self.grant, method, resolved, headers, tenant_id=tenant, project_id=project)
        return await self._call(method, resolved, body=body, query=query, headers=headers)

    async def _call(
        self,
        method: str,
        path: str,
        *,
        body: dict[str, Any] | None = None,
        query: dict[str, Any] | None = None,
        data: dict[str, Any] | None = None,
        headers: object = None,
    ) -> dict[str, Any]:
        params = self._scoped_query(query)
        status, payload = await invoke_admitted_route(
            self.ctx.request.app,
            user_id=self.user_id,
            tenant_id=self.tenant_id,
            method=method,
            path=path,
            query=params,
            body=body,
            form=data,
            headers=headers,
        )
        if status >= 400:
            code = {403: "forbidden", 401: "forbidden", 404: "page_not_found", 409: "conflict"}.get(
                status, "runtime_unavailable"
            )
            raise OptionalBusinessError(code, f"Agent authority returned HTTP {status}")
        if not isinstance(payload, dict):
            raise OptionalBusinessError("runtime_unavailable", "Invalid Agent authority response")
        return payload

    def _scoped_query(self, query: dict[str, Any] | None) -> dict[str, Any]:
        params = dict(query or {})
        tenant, project = self._scope()
        if "project_id" in params and project is not None and str(params["project_id"]) != project:
            raise OptionalBusinessError("forbidden", "http route is not granted")
        if "tenant_id" in params and tenant is not None and str(params["tenant_id"]) != tenant:
            raise OptionalBusinessError("forbidden", "http route is not granted")
        if project and "project_id" not in params:
            params["project_id"] = project
        return params

    async def own(self, conversation_id: str) -> None:
        await self._current()
        from src.infrastructure.adapters.secondary.persistence.models import Conversation

        if not self.project_id:
            raise OptionalBusinessError("forbidden", "conversation unavailable for this project")
        match = await self.ctx.db.scalar(
            select(Conversation.id).where(
                Conversation.id == conversation_id,
                Conversation.tenant_id == self.tenant_id,
                Conversation.project_id == self.project_id,
                Conversation.user_id == self.user_id,
            )
        )
        if match is None:
            raise OptionalBusinessError("forbidden", "conversation unavailable for this project")

    async def local_ids(self, ids: list[str]) -> list[str]:
        await self._current()
        from src.infrastructure.adapters.secondary.persistence.models import Conversation

        if not ids or not self.project_id:
            return []
        rows = await self.ctx.db.scalars(
            select(Conversation.id).where(
                Conversation.id.in_(ids),
                Conversation.tenant_id == self.tenant_id,
                Conversation.project_id == self.project_id,
                Conversation.user_id == self.user_id,
                Conversation.meta["execution_target"].as_string() == "local",
            )
        )
        return list(rows)

    async def meta(self, conversation_id: str) -> dict[str, Any] | None:
        await self._current()
        from src.infrastructure.adapters.secondary.persistence.models import Conversation

        value = await self.ctx.db.scalar(
            select(Conversation.meta).where(Conversation.id == conversation_id)
        )
        return value if isinstance(value, dict) else None

    async def placements(self, ids: list[str]) -> dict[str, str]:
        await self._current()
        from src.infrastructure.adapters.secondary.persistence.sql_agent_run_authority import (
            latest_execution_placements,
        )

        if not self.project_id:
            return {}
        rows = await latest_execution_placements(
            self.ctx.db,
            tenant_id=self.tenant_id,
            project_id=self.project_id,
            conversation_ids=ids,
        )
        return {key: row.execution_target for key, row in rows.items()}

    async def run_cloud(self, run_id: str, conversation_id: str) -> bool:
        await self._current()
        from src.infrastructure.adapters.secondary.persistence.models import AgentRunAuthorityModel

        if not self.project_id:
            return False
        run = await self.ctx.db.scalar(
            select(AgentRunAuthorityModel.id).where(
                AgentRunAuthorityModel.id == run_id,
                AgentRunAuthorityModel.conversation_id == conversation_id,
                AgentRunAuthorityModel.tenant_id == self.tenant_id,
                AgentRunAuthorityModel.project_id == self.project_id,
                AgentRunAuthorityModel.execution_target == "cloud",
            )
        )
        return run is not None

    async def run_conversation(self, run_id: str) -> str | None:
        await self._current()
        from src.infrastructure.adapters.secondary.persistence.models import AgentRunAuthorityModel

        if not self.project_id:
            return None
        conversation = await self.ctx.db.scalar(
            select(AgentRunAuthorityModel.conversation_id).where(
                AgentRunAuthorityModel.id == run_id,
                AgentRunAuthorityModel.tenant_id == self.tenant_id,
                AgentRunAuthorityModel.project_id == self.project_id,
            )
        )
        return conversation if isinstance(conversation, str) else None

    async def run_fields(self, run_id: str, conversation_id: str) -> dict[str, Any]:
        await self._current()
        from src.infrastructure.adapters.secondary.persistence.models import AgentRunAuthorityModel

        run = await self.ctx.db.scalar(
            select(AgentRunAuthorityModel).where(
                AgentRunAuthorityModel.id == run_id,
                AgentRunAuthorityModel.conversation_id == conversation_id,
                AgentRunAuthorityModel.tenant_id == self.tenant_id,
                AgentRunAuthorityModel.project_id == self.project_id,
            )
        )
        if run is None:
            raise OptionalBusinessError("forbidden", "run unavailable for this project")
        return {
            "permission_profile": run.permission_profile,
            "started_at": run.started_at.isoformat() if run.started_at else None,
            "completed_at": run.completed_at.isoformat() if run.completed_at else None,
            "error": run.error,
        }

    async def device(self, op: str, payload: dict[str, Any]) -> dict[str, Any]:
        await self._current()
        if op == "create":
            ensure_write(self.grant, "device.create")
        from src.host.operations.device_conversations import create_owned, local_history

        ctx = cast(PackageOperationContext, self.ctx)
        if op == "create":
            return await create_owned(ctx, payload, None)
        if op == "history":
            return await local_history(ctx, payload, None)
        raise OptionalBusinessError("forbidden", "unsupported device operation")

    async def stream(self, message: dict[str, Any], progress: Progress | None) -> dict[str, Any]:
        await self._current()
        ensure_write(self.grant, "stream")
        if not self.project_id:
            raise OptionalBusinessError("forbidden", "project scope required")
        return await stream_turn(
            self.ctx.request.app,
            user_id=self.user_id,
            tenant_id=self.tenant_id,
            project_id=self.project_id,
            data=message,
            progress=progress,
        )

    async def follow(self, request: dict[str, Any], progress: Progress | None) -> dict[str, Any]:
        await self._current()
        if not self.project_id:
            raise OptionalBusinessError("forbidden", "project scope required")
        return await stream_follow(
            self.ctx.request.app,
            user_id=self.user_id,
            tenant_id=self.tenant_id,
            project_id=self.project_id,
            conversation_id=str(request["conversation_id"]),
            from_time_us=int(request["from_time_us"]),
            from_counter=int(request.get("from_counter") or 0),
            run_id=str(request["run_id"]),
            revision=request.get("revision"),
            progress=progress,
            first_idle=float(request.get("first_idle_seconds") or 5),
            idle_after=float(request.get("idle_seconds") or 60),
        )

    async def project_notification(self, event: str, progress: Progress | None) -> dict[str, Any]:
        from src.host.operations.agent_package.project_notifications import (
            stream_project_notification,
        )

        await self._current()
        if (
            self.grant.operation != "app.agent.chat.socket"
            or not self.project_id
            or progress is None
        ):
            raise OptionalBusinessError(
                "forbidden", "project subscription requires an admitted stream"
            )
        return await stream_project_notification(
            self.ctx.request.app,
            name=event,
            user_id=self.user_id,
            tenant_id=self.tenant_id,
            project_id=self.project_id,
            deliver=progress,
        )

    async def http_bytes(self, path: str, query: dict[str, Any] | None = None) -> dict[str, Any]:
        await self._current()
        tenant, project = self._scope()
        ensure_http(self.grant, "GET", path, None, tenant_id=tenant, project_id=project)
        status, content_type, body = await _invoke_admitted(
            self.ctx.request.app,
            user_id=self.user_id,
            tenant_id=self.tenant_id,
            method="GET",
            path=path,
            query=self._scoped_query(query),
        )
        if status >= 400:
            code = {403: "forbidden", 401: "forbidden", 404: "page_not_found", 409: "conflict"}.get(
                status, "runtime_unavailable"
            )
            raise OptionalBusinessError(code, f"Agent authority returned HTTP {status}")
        return {
            "content_type": content_type.split(";")[0],
            "content_base64": base64.b64encode(body).decode("ascii"),
        }

    async def actor(self, action: str) -> str:
        await self._current()
        ensure_write(self.grant, "actor")
        if not self.project_id:
            raise OptionalBusinessError("forbidden", "project scope required")
        return await actor_control(
            self.ctx.request.app,
            user_id=self.user_id,
            tenant_id=self.tenant_id,
            project_id=self.project_id,
            action=action,
        )

    async def voice(self, conversation_id: str) -> dict[str, str]:
        await self._current()
        ensure_write(self.grant, "voice")
        from src.host.operations.package_voice_lease import voice_ticket
        from src.host.operations.voice_scope import voice_conversation_tenant

        if not self.project_id:
            raise OptionalBusinessError(
                "forbidden", "Voice requires an accessible cloud conversation"
            )
        tenant = await voice_conversation_tenant(
            self.ctx.db,
            user_id=self.user_id,
            tenant_id=self.tenant_id,
            project_id=self.project_id,
            conversation_id=conversation_id,
        )
        if not tenant:
            raise OptionalBusinessError(
                "forbidden", "Voice requires an accessible cloud conversation"
            )
        return {
            "conversation_id": conversation_id,
            "principal_id": self.user_id,
            "ticket": voice_ticket(
                principal=self.user_id,
                tenant=tenant,
                project=self.project_id,
                conversation=conversation_id,
            ),
        }

    async def welcome(self, complete: bool | None) -> dict[str, Any]:
        await self._current()
        if complete is not None:
            ensure_write(self.grant, "welcome")
        from src.infrastructure.adapters.secondary.persistence.models import User

        field = "memstack_agent_web_onboarding_complete"
        if complete is None:
            profile = await self.ctx.db.scalar(select(User.profile).where(User.id == self.user_id))
            return {"complete": (profile or {}).get(field) is True}
        user = await self.ctx.db.scalar(
            select(User)
            .where(User.id == self.user_id)
            .with_for_update()
            .execution_options(populate_existing=True)
        )
        if user is None:
            raise OptionalBusinessError("forbidden", "User unavailable")
        if (user.profile or {}).get(field) is not True:
            user.profile = {**(user.profile or {}), field: True}
        await self.ctx.db.commit()
        return {"complete": True}

    async def model_routes(self) -> dict[str, Any]:
        await self._current()
        from src.host.operations.agent_package.model_routes import routes_for
        from src.infrastructure.persistence.tenant_model_roster import tenant_chat_providers

        providers = list(await self.ctx.db.scalars(tenant_chat_providers(self.tenant_id)))
        default, routes = routes_for(providers)
        return {"default_model": default, "models": routes}

    async def lifecycle_snapshot(self) -> dict[str, Any]:
        await self._current()
        from src.infrastructure.agent.actor.lifecycle_snapshot import project_lifecycle_snapshot

        if not self.project_id:
            raise OptionalBusinessError("forbidden", "project scope required")
        return await project_lifecycle_snapshot(self.tenant_id, self.project_id)

    async def templates(self, limit: int) -> list[dict[str, Any]]:
        await self._current()
        from src.infrastructure.adapters.primary.web.routers.agent.templates import list_templates

        if not self.project_id:
            return []
        rows = await list_templates(
            tenant_id=self.tenant_id,
            project_id=self.project_id,
            limit=limit,
            offset=0,
            category=None,
            current_user=self.ctx.user,
            db=self.ctx.db,
        )
        return [
            row.model_dump(mode="json")
            for row in rows
            if row.tenant_id == self.tenant_id and row.project_id == self.project_id
        ]

    async def hitl(self, conversation_id: str, request_id: str) -> dict[str, Any] | None:
        await self._current()
        from src.infrastructure.adapters.secondary.persistence.models import HITLRequest

        if not self.project_id:
            return None
        record = await self.ctx.db.scalar(
            select(HITLRequest).where(
                HITLRequest.id == request_id,
                HITLRequest.conversation_id == conversation_id,
                HITLRequest.tenant_id == self.tenant_id,
                HITLRequest.project_id == self.project_id,
            )
        )
        if (
            record is None
            or record.user_id not in (None, self.user_id)
            or (record.request_metadata or {}).get("native_binding")
        ):
            return None
        return {"id": record.id}

    async def attachment_files(
        self, conversation_id: str, ids: list[str]
    ) -> dict[str, dict[str, Any]]:
        await self._current()
        from src.infrastructure.adapters.secondary.persistence.attachment_model import (
            AttachmentModel,
        )

        if not self.project_id:
            return {}
        records = await self.ctx.db.scalars(
            select(AttachmentModel).where(
                AttachmentModel.id.in_(ids),
                AttachmentModel.conversation_id == conversation_id,
                AttachmentModel.tenant_id == self.tenant_id,
                AttachmentModel.project_id == self.project_id,
                AttachmentModel.status.in_(("uploaded", "processing", "ready")),
            )
        )
        return {
            row.id: {
                "id": row.id,
                "filename": row.filename,
                "mime_type": row.mime_type,
                "size_bytes": row.size_bytes,
            }
            for row in records
        }

    async def attachment(self, payload: dict[str, Any]) -> dict[str, Any]:
        await self._current()
        ensure_write(self.grant, "attachment")
        from src.host.operations.agent_package.attachments import perform

        return await perform(self, payload)

    async def dashboard(self, op: str, payload: dict[str, Any]) -> dict[str, Any]:
        await self._current()
        if op == "configure":
            ensure_write(self.grant, "dashboard.configure")
        from src.host.operations.agent_package.dashboard import perform

        return await perform(self, op, payload)

    async def tenant_sessions(self, op: str, payload: dict[str, Any]) -> dict[str, Any]:
        await self._current()
        if op == "create":
            ensure_write(self.grant, "tenant_sessions.create")
        from src.host.operations.agent_package.tenant_sessions import perform

        return await perform(self, op, payload)

    async def _bound_event_query(self, capability: str) -> dict[str, Any]:
        ensure_data(self.grant, capability)
        await self._current()
        if self._event_query_input is None:
            raise OptionalBusinessError("forbidden", "event query is not bound")
        return self._event_query_input

    async def execution_status(self) -> dict[str, Any]:
        """Return only status for the conversation selected by the admitted command."""
        from src.host.operations.agent_package.event_query import read_execution_status

        payload = await self._bound_event_query("agent.execution-status")
        return await read_execution_status(self.ctx, payload)

    async def event_replay(self) -> dict[str, Any]:
        """Return a bounded page for the conversation selected by the admitted command."""
        from src.host.operations.agent_package.event_query import read_event_replay

        payload = await self._bound_event_query("agent.event-replay")
        return await read_event_replay(self.ctx, payload)

    async def _reflection_project(self, project_id: str) -> None:
        await self._current()
        if not self.project_id or project_id != self.project_id:
            raise OptionalBusinessError("forbidden", "reflection project is not granted")
        from src.infrastructure.adapters.secondary.persistence.models import UserProject

        match = await self.ctx.db.scalar(
            select(UserProject.id).where(
                UserProject.user_id == self.user_id,
                UserProject.project_id == project_id,
            )
        )
        if match is None:
            raise OptionalBusinessError("forbidden", "reflection project is not available")

    async def reflection_playbooks(self, *, project_id: str, limit: int) -> list[dict[str, Any]]:
        await self._reflection_project(project_id)
        from src.infrastructure.adapters.secondary.persistence.sql_playbook_repository import (
            SqlPlaybookRepository,
        )

        playbooks = await SqlPlaybookRepository(self.ctx.db).find_by_project(
            project_id, limit=limit
        )
        return [
            {
                "id": playbook.id,
                "project_id": playbook.project_id,
                "name": playbook.name,
                "status": playbook.status.value,
                "trigger": {
                    "description": playbook.trigger.description,
                    "friction_kinds": list(playbook.trigger.friction_kinds),
                    "lane_transitions": [list(pair) for pair in playbook.trigger.lane_transitions],
                },
                "steps": [
                    {
                        "order": step.order,
                        "instruction": step.instruction,
                        "rationale": step.rationale,
                    }
                    for step in playbook.steps
                ],
                "hit_count": playbook.hit_count,
                "last_used_at": playbook.last_used_at.isoformat()
                if playbook.last_used_at
                else None,
                "created_at": playbook.created_at.isoformat(),
                "updated_at": playbook.updated_at.isoformat(),
            }
            for playbook in playbooks
        ]

    async def reflection_verdicts(self, *, project_id: str, limit: int) -> list[dict[str, Any]]:
        await self._reflection_project(project_id)
        from src.infrastructure.adapters.secondary.persistence.sql_reflection_verdict_repository import (
            SqlReflectionVerdictRepository,
        )

        rows = await SqlReflectionVerdictRepository(self.ctx.db).list_for_project(
            project_id, limit=limit
        )
        return [
            {
                "id": row.id,
                "project_id": row.project_id,
                "action": row.verdict.action.value,
                "playbook_id": row.verdict.playbook_id,
                "rationale": row.verdict.rationale,
                "proposed_payload": (
                    dict(row.verdict.proposed_playbook)
                    if row.verdict.proposed_playbook is not None
                    else None
                ),
                "created_at": row.created_at.isoformat(),
            }
            for row in rows
        ]


async def invoke_admitted_route(
    app: Callable[..., Awaitable[None]],
    *,
    user_id: str,
    tenant_id: str,
    method: str,
    path: str,
    query: dict[str, Any] | None = None,
    body: dict[str, Any] | None = None,
    form: dict[str, Any] | None = None,
    headers: object = None,
) -> tuple[int, Any]:
    status, _content_type, text = await _invoke_admitted(
        app,
        user_id=user_id,
        tenant_id=tenant_id,
        method=method,
        path=path,
        query=query,
        body=body,
        form=form,
        headers=headers,
    )
    if not text:
        return status, {}
    try:
        decoded = json.loads(text)
    except json.JSONDecodeError as exc:
        raise OptionalBusinessError(
            "runtime_unavailable", "Invalid Agent authority response"
        ) from exc
    return status, decoded


def _request_bytes(
    body: dict[str, Any] | None,
    form: dict[str, Any] | None,
    headers: object,
) -> tuple[bytes, list[tuple[bytes, bytes]]]:
    raw = b""
    wire_headers: list[tuple[bytes, bytes]] = []
    if body is not None:
        raw = json.dumps(body).encode()
        wire_headers.append((b"content-type", b"application/json"))
    elif form is not None:
        raw = urlencode(form).encode()
        wire_headers.append((b"content-type", b"application/x-www-form-urlencoded"))
    if isinstance(headers, Mapping):
        for key, value in headers.items():
            wire_headers.append((str(key).lower().encode("latin-1"), str(value).encode("latin-1")))
    return raw, wire_headers


async def _invoke_admitted(
    app: Callable[..., Awaitable[None]],
    *,
    user_id: str,
    tenant_id: str,
    method: str,
    path: str,
    query: dict[str, Any] | None = None,
    body: dict[str, Any] | None = None,
    form: dict[str, Any] | None = None,
    headers: object = None,
) -> tuple[int, str, bytes]:
    raw, wire_headers = _request_bytes(body, form, headers)
    scope = {
        "type": "http",
        "asgi": {"version": "3.0", "spec_version": "2.3"},
        "http_version": "1.1",
        "method": method.upper(),
        "scheme": "http",
        "path": path,
        "raw_path": path.encode(),
        "query_string": urlencode(
            {key: value for key, value in (query or {}).items() if value is not None}
        ).encode(),
        "headers": wire_headers,
        "client": ("127.0.0.1", 0),
        "server": ("localhost", 80),
        "app": app,
    }
    sent = False

    async def receive() -> dict[str, Any]:
        nonlocal sent
        if sent:
            return {"type": "http.disconnect"}
        sent = True
        return {"type": "http.request", "body": raw, "more_body": False}

    messages: list[dict[str, Any]] = []

    async def send(message: dict[str, Any]) -> None:
        messages.append(message)

    with admit(user_id, tenant_id):
        await app(scope, receive, send)
    status = 500
    content_type = ""
    chunks: list[bytes] = []
    for message in messages:
        if message["type"] == "http.response.start":
            status = int(message["status"])
            for key, value in message.get("headers") or []:
                if key.lower() == b"content-type":
                    content_type = value.decode("latin-1")
        elif message["type"] == "http.response.body":
            chunks.append(message.get("body") or b"")
    return status, content_type, b"".join(chunks)
