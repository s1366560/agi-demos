"""Page command ports for the signed Agent package.

Chat socket, subagent control, sandbox bytes, plan reads, and definition
catalog calls share the guest command path. Path and scope identifiers come
from the admitted tenant and project. A caller-supplied project or tenant is
not a route.
"""

from __future__ import annotations

import uuid
from typing import Any, Literal

from pydantic import Field

from plugins.business.agent.backend.chat_operations import (
    _canonical,
    _Input,
    _own_conversation,
    follow,
    stream_turn,
)
from plugins.business.agent.guest.binding import CommandContext, CommandError, Progress, current
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

_ID = r"^[A-Za-z0-9_:-]{1,128}$"
_NAME = r"^[A-Za-z0-9_.:-]{1,200}$"
_BYTE_LIMIT = 32768
_MESSAGE_KEYS = (
    "preferred_language",
    "forced_skill_name",
    "agent_id",
    "mentions",
    "file_metadata",
    "image_attachments",
    "app_model_context",
)


class ChatSocket(_Input):
    action: Literal["subscribe", "subscribe_event", "send", "read", "mutate"]
    event: Literal["agent.project.status", "agent.project.lifecycle", "agent.project.sandbox"] | None = None
    op: str | None = Field(default=None, max_length=64)
    conversation_id: str | None = Field(default=None, pattern=_ID)
    execution_id: str | None = Field(default=None, pattern=_ID)
    run_id: str | None = Field(default=None, pattern=_ID)
    from_time_us: int = Field(default=0, ge=0)
    from_counter: int = Field(default=0, ge=0)
    frame: dict[str, Any] | None = None
    body: dict[str, Any] | None = None
    query: dict[str, Any] | None = None


class SubagentControl(_Input):
    action: Literal[
        "list",
        "filesystem",
        "import",
        "create",
        "get",
        "update",
        "delete",
        "enable",
        "stats",
        "templates",
        "install",
        "match",
        "cancel",
        "controls",
        "steer",
        "kill_run",
    ]
    conversation_id: str | None = Field(default=None, pattern=_ID)
    subagent_id: str | None = Field(default=None, pattern=_ID)
    run_id: str | None = Field(default=None, pattern=_ID)
    execution_id: str | None = Field(default=None, pattern=_ID)
    name: str | None = Field(default=None, pattern=_NAME)
    template_id: str | None = Field(default=None, pattern=_ID)
    expected_control_revision: int | None = Field(default=None, ge=0)
    idempotency_key: str | None = Field(default=None, min_length=1, max_length=200)
    instruction: str | None = Field(default=None, max_length=16000)
    reason: str | None = Field(default=None, max_length=500)
    enabled: bool | None = None
    body: dict[str, Any] | None = None
    query: dict[str, Any] | None = None


class SandboxBytes(_Input):
    action: Literal[
        "read",
        "list",
        "download",
        "status",
        "ensure",
        "health",
        "stats",
        "execute",
        "restart",
        "terminate",
        "sync",
        "proxy-auth",
        "desktop-start",
        "desktop-stop",
        "terminal-start",
        "terminal-stop",
        "http-register",
        "http-list",
        "http-stop",
        "http-preview",
        "list-sandboxes",
    ]
    path: str | None = Field(default=None, min_length=1, max_length=4096)
    max_bytes: int = Field(default=_BYTE_LIMIT, ge=1, le=_BYTE_LIMIT)
    service_id: str | None = Field(default=None, pattern=_ID)
    resolution: str | None = Field(default=None, max_length=32)
    body: dict[str, Any] | None = None
    query: dict[str, Any] | None = None


class PlanRead(_Input):
    conversation_id: str = Field(pattern=_ID)
    view: Literal["tasks", "mode"]


class DefinitionCall(_Input):
    action: Literal["list", "get", "create", "update", "delete", "enable"]
    definition_id: str | None = Field(default=None, pattern=_ID)
    enabled: bool | None = None
    body: dict[str, Any] | None = None
    query: dict[str, Any] | None = None


def _require(value: str | None, label: str) -> str:
    if not value:
        raise CommandError("invalid", f"{label} is required")
    return value


def _scalars(source: dict[str, Any] | None, allowed: frozenset[str]) -> dict[str, Any]:
    clean: dict[str, Any] = {}
    for key, value in (source or {}).items():
        if key not in allowed or key in {"project_id", "tenant_id"}:
            continue
        if isinstance(value, (bool, int, float, str)):
            if isinstance(value, str) and len(value) > 512:
                raise CommandError("invalid", "query value is not allowed")
            if isinstance(value, int) and not isinstance(value, bool) and abs(value) > 10_000_000:
                raise CommandError("invalid", "query value is not allowed")
            clean[key] = value
        else:
            raise CommandError("invalid", "query value is not allowed")
    if (
        "limit" in clean
        and isinstance(clean["limit"], int)
        and not isinstance(clean["limit"], bool)
    ):
        clean["limit"] = max(1, min(clean["limit"], 200))
    return clean


def _body(source: dict[str, Any] | None, *, project: bool = False) -> dict[str, Any]:
    body = {
        key: value
        for key, value in (source or {}).items()
        if key not in {"project_id", "tenant_id"}
    }
    if project and current().project_id:
        body["project_id"] = current().project_id
    return body


def _scope_query(source: dict[str, Any] | None, allowed: frozenset[str]) -> dict[str, Any]:
    query = _scalars(source, allowed)
    tenant = current().tenant_id
    if isinstance(tenant, str) and tenant:
        query["tenant_id"] = tenant
    return query


async def _project_http(
    method: str,
    path: str,
    *,
    body: dict[str, Any] | None = None,
    query: dict[str, Any] | None = None,
) -> dict[str, Any]:
    if not current().project_id:
        raise CommandError("forbidden", "project scope required")
    return await current().http(
        method,
        path,
        project_route=True,
        body=body,
        query=_scalars(query, frozenset(query or {})),
    )


async def chat_socket(
    ctx: CommandContext, payload: dict[str, Any], progress: Progress | None
) -> dict[str, Any]:
    data = ChatSocket.model_validate(payload)
    if data.action == "subscribe_event":
        if data.event is None:
            raise CommandError("invalid", "project event name required")
        return await current().project_notification(data.event, progress)
    if data.action == "subscribe":
        conversation_id = _require(data.conversation_id, "conversation_id")
        await _own_conversation(ctx, conversation_id)
        return await follow(
            ctx,
            {
                "conversation_id": conversation_id,
                "from_time_us": data.from_time_us,
                "from_counter": data.from_counter,
            },
            progress,
        )
    if data.action == "send":
        return await _send_frame(ctx, data, progress)
    if data.action == "read":
        return await _chat_read(ctx, data)
    if data.action == "mutate":
        return await _chat_mutate(ctx, data)
    raise CommandError("invalid", "unsupported chat socket action")


async def _send_frame(
    ctx: CommandContext, data: ChatSocket, progress: Progress | None
) -> dict[str, Any]:
    frame = data.frame or {}
    kind = frame.get("type")
    if not isinstance(kind, str):
        raise CommandError("invalid", "chat frame type is required")
    conversation_id = frame.get("conversation_id") or data.conversation_id
    if isinstance(conversation_id, str):
        await _own_conversation(ctx, conversation_id)
    if kind == "send_message":
        if not isinstance(conversation_id, str) or not isinstance(frame.get("message"), str):
            raise CommandError("invalid", "send_message requires a conversation and message")
        message: dict[str, Any] = {
            "conversation_id": conversation_id,
            "message": frame["message"],
            "message_id": frame.get("message_id")
            if isinstance(frame.get("message_id"), str)
            else uuid.uuid4().hex,
        }
        for key in _MESSAGE_KEYS:
            if key in frame and frame[key] is not None:
                message[key] = frame[key]
        return await stream_turn(ctx, message, progress)
    if kind in {"stop_session", "kill_run"} and kind != "kill_run":
        return await _cancel_owned(ctx, conversation_id, frame)
    if kind in {"kill_run", "steer"}:
        return await _frame_subagent(ctx, kind, conversation_id, frame)
    if kind in {
        "clarification_respond",
        "decision_respond",
        "env_var_respond",
        "permission_respond",
        "a2ui_action_respond",
    }:
        return await _hitl_frame(ctx, kind, frame)
    if kind in {"start_agent", "stop_agent", "restart_agent"}:
        action = {"start_agent": "resume", "stop_agent": "stop", "restart_agent": "restart"}[kind]
        state = await current().actor(action)
        return {"status": state, "type": kind}
    raise CommandError("forbidden", "unsupported chat frame")


async def _cancel_owned(
    ctx: CommandContext, conversation_id: object, frame: dict[str, Any]
) -> dict[str, Any]:
    if not isinstance(conversation_id, str):
        raise CommandError("invalid", "conversation_id is required")
    await _own_conversation(ctx, conversation_id)
    run_id = frame.get("run_id")
    revision = frame.get("expected_revision", frame.get("expected_run_revision"))
    if not isinstance(run_id, str):
        active = await _canonical(ctx, "GET", f"conversations/{conversation_id}/active-run")
        run = active.get("active_run") if isinstance(active, dict) else None
        if not isinstance(run, dict) or not isinstance(run.get("id"), str):
            return {"status": "idle"}
        run_id = run["id"]
        revision = run.get("revision")
    if not isinstance(revision, int):
        raise CommandError("invalid", "expected_revision is required")
    result = await _canonical(
        ctx, "POST", f"runs/{run_id}/cancel", body={"expected_revision": revision}
    )
    return {"status": result.get("status", "cancel_requested"), "run_id": run_id}


async def _frame_subagent(
    ctx: CommandContext, kind: str, conversation_id: object, frame: dict[str, Any]
) -> dict[str, Any]:
    if not isinstance(conversation_id, str):
        raise CommandError("invalid", "conversation_id is required")
    run_id = frame.get("run_id")
    if not isinstance(run_id, str):
        raise CommandError("invalid", "run_id is required")
    revision = frame.get("expected_control_revision", frame.get("expected_run_revision", 0))
    if not isinstance(revision, int):
        raise CommandError("invalid", "expected_control_revision is required")
    key = frame.get("idempotency_key")
    return await control_subagent(
        ctx,
        {
            "action": "steer" if kind == "steer" else "kill_run",
            "conversation_id": conversation_id,
            "run_id": run_id,
            "expected_control_revision": revision,
            "idempotency_key": key if isinstance(key, str) else uuid.uuid4().hex,
            "instruction": frame.get("instruction") if kind == "steer" else None,
        },
        None,
    )


def _hitl_body(kind: str, frame: dict[str, Any]) -> dict[str, Any]:
    request_id = frame.get("request_id")
    if not isinstance(request_id, str):
        raise CommandError("invalid", "request_id is required")
    if kind == "clarification_respond":
        return {
            "request_id": request_id,
            "hitl_type": "clarification",
            "response_data": {"answer": frame.get("answer")},
        }
    if kind == "decision_respond":
        return {
            "request_id": request_id,
            "hitl_type": "decision",
            "response_data": {"decision": frame.get("decision")},
        }
    if kind == "env_var_respond":
        return {
            "request_id": request_id,
            "hitl_type": "env_var",
            "response_data": {"values": frame.get("values") or {}},
        }
    if kind == "permission_respond":
        granted = frame.get("granted") is True
        body: dict[str, Any] = {
            "request_id": request_id,
            "hitl_type": "permission",
            "response_data": {
                "granted": granted,
                "action": "allow" if granted else "deny",
                "scope": "once",
            },
        }
        if granted and isinstance(frame.get("approval_mode"), str):
            body["approval_mode"] = frame["approval_mode"]
        return body
    return {
        "request_id": request_id,
        "hitl_type": "a2ui_action",
        "response_data": {
            "action_name": frame.get("action_name"),
            "source_component_id": frame.get("source_component_id"),
            "context": frame.get("context") or {},
        },
    }


async def _hitl_frame(ctx: CommandContext, kind: str, frame: dict[str, Any]) -> dict[str, Any]:
    return await _canonical(ctx, "POST", "hitl/respond", body=_hitl_body(kind, frame))


_READS: dict[str, tuple[str, bool]] = {
    "conversations": ("conversations", False),
    "tools": ("tools", False),
    "conversation": ("conversations/{conversation_id}", True),
    "context-status": ("conversations/{conversation_id}/context-status", True),
    "messages": ("conversations/{conversation_id}/messages", True),
    "hitl-pending": ("hitl/conversations/{conversation_id}/pending", True),
    "execution": ("conversations/{conversation_id}/execution", True),
    "execution-stats": ("conversations/{conversation_id}/execution/stats", True),
    "tool-executions": ("conversations/{conversation_id}/tool-executions", True),
    "events": ("conversations/{conversation_id}/events", True),
    "execution-status": ("conversations/{conversation_id}/execution-status", True),
    "active-run": ("conversations/{conversation_id}/active-run", True),
}
_READ_QUERY = frozenset(
    {
        "status",
        "limit",
        "offset",
        "workspace_id",
        "group_by_workspace",
        "unbound_only",
        "execution_target",
        "from_time_us",
        "from_counter",
        "before_time_us",
        "before_counter",
        "include_recovery",
        "message_id",
        "tool",
        "request_type",
    }
)


async def _chat_read(ctx: CommandContext, data: ChatSocket) -> dict[str, Any]:
    spec = _READS.get(data.op or "")
    if spec is None:
        raise CommandError("forbidden", "unsupported chat read")
    template, owned = spec
    conversation_id = data.conversation_id
    if owned:
        conversation_id = _require(conversation_id, "conversation_id")
        await _own_conversation(ctx, conversation_id)
    path = template.format(conversation_id=conversation_id or "")
    return await _canonical(ctx, "GET", path, query=_scalars(data.query, _READ_QUERY))


_MUTATIONS: dict[str, tuple[str, str, bool]] = {
    "create": ("POST", "conversations", False),
    "delete": ("DELETE", "conversations/{conversation_id}", True),
    "title": ("PATCH", "conversations/{conversation_id}/title", True),
    "config": ("PATCH", "conversations/{conversation_id}/config", True),
    "mode": ("PATCH", "conversations/{conversation_id}/mode", True),
    "generate-title": ("POST", "conversations/{conversation_id}/generate-title", True),
    "summary": ("POST", "conversations/{conversation_id}/summary", True),
    "undo": ("POST", "conversations/{conversation_id}/tools/{execution_id}/undo", True),
    "hitl-respond": ("POST", "hitl/respond", False),
    "cancel-run": ("POST", "runs/{run_id}/cancel", True),
}


async def _chat_mutate(ctx: CommandContext, data: ChatSocket) -> dict[str, Any]:
    spec = _MUTATIONS.get(data.op or "")
    if spec is None:
        raise CommandError("forbidden", "unsupported chat mutate")
    method, template, owned = spec
    conversation_id = data.conversation_id
    if owned:
        conversation_id = _require(conversation_id, "conversation_id")
        await _own_conversation(ctx, conversation_id)
    if data.op == "undo":
        _require(data.execution_id, "execution_id")
    if data.op == "cancel-run":
        _require(data.run_id, "run_id")
    path = template.format(
        conversation_id=conversation_id or "",
        execution_id=data.execution_id or "",
        run_id=data.run_id or "",
    )
    result = await _canonical(
        ctx,
        method,
        path,
        body=_body(data.body, project=data.op == "create") or None,
    )
    return result or {"status": "ok"}


_SUBAGENT_ROUTES: dict[str, tuple[str, str]] = {
    "list": ("GET", "/api/v1/subagents/"),
    "filesystem": ("GET", "/api/v1/subagents/filesystem"),
    "templates": ("GET", "/api/v1/subagents/templates/list"),
    "create": ("POST", "/api/v1/subagents/"),
    "match": ("POST", "/api/v1/subagents/match"),
    "get": ("GET", "/api/v1/subagents/{subagent_id}"),
    "update": ("PUT", "/api/v1/subagents/{subagent_id}"),
    "delete": ("DELETE", "/api/v1/subagents/{subagent_id}"),
    "enable": ("PATCH", "/api/v1/subagents/{subagent_id}/enable"),
    "stats": ("GET", "/api/v1/subagents/{subagent_id}/stats"),
}
_SUBAGENT_BODY = frozenset({"create", "match", "update"})


def _subagent_query(data: SubagentControl) -> dict[str, Any]:
    query = _scope_query(
        data.query,
        frozenset(
            {
                "enabled_only",
                "source",
                "include_filesystem",
                "search",
                "sort",
                "skip",
                "offset",
                "limit",
            }
        ),
    )
    if data.action == "enable":
        if data.enabled is None:
            raise CommandError("invalid", "enabled is required")
        query["enabled"] = data.enabled
    return query


async def _subagent_route(data: SubagentControl, query: dict[str, Any]) -> dict[str, Any] | None:
    spec = _SUBAGENT_ROUTES.get(data.action)
    if spec is None:
        return None
    method, template = spec
    subagent_id = data.subagent_id
    if "{subagent_id}" in template:
        subagent_id = _require(subagent_id, "subagent_id")
    body = _body(data.body) if data.action in _SUBAGENT_BODY else None
    return await _absolute(
        method, template.format(subagent_id=subagent_id or ""), body=body, query=query
    )


async def _subagent_child(
    ctx: CommandContext, data: SubagentControl, query: dict[str, Any]
) -> dict[str, Any]:
    conversation_id = _require(data.conversation_id, "conversation_id")
    await _own_conversation(ctx, conversation_id)
    if data.action == "controls":
        return await _canonical(
            ctx, "GET", f"conversations/{conversation_id}/subagent-controls", query=query
        )
    if data.action == "cancel":
        return await _canonical(
            ctx,
            "POST",
            f"subagent/{_require(data.execution_id, 'execution_id')}/cancel",
            body={"conversation_id": conversation_id, "reason": data.reason},
        )
    body: dict[str, Any] = {
        "action": data.action,
        "expected_control_revision": data.expected_control_revision
        if data.expected_control_revision is not None
        else 0,
        "idempotency_key": data.idempotency_key or uuid.uuid4().hex,
    }
    if data.action == "steer":
        body["instruction"] = _require(data.instruction, "instruction")
    return await _canonical(
        ctx,
        "POST",
        f"conversations/{conversation_id}/subagents/{_require(data.run_id, 'run_id')}/control",
        body=body,
        query=query,
    )


async def control_subagent(
    ctx: CommandContext, payload: dict[str, Any], _progress: Progress | None
) -> dict[str, Any]:
    data = SubagentControl.model_validate(payload)
    query = _subagent_query(data)
    routed = await _subagent_route(data, query)
    if routed is not None:
        return routed
    if data.action == "import":
        return await _absolute(
            "POST",
            f"/api/v1/subagents/filesystem/{_require(data.name, 'name')}/import",
            query=query,
        )
    if data.action == "install":
        return await _absolute(
            "POST",
            f"/api/v1/subagents/templates/{_require(data.template_id, 'template_id')}/install",
            query=query,
        )
    if data.action in {"controls", "cancel", "steer", "kill_run"}:
        return await _subagent_child(ctx, data, query)
    raise CommandError("forbidden", "unsupported subagent action")


async def _absolute(
    method: str,
    path: str,
    *,
    body: dict[str, Any] | None = None,
    query: dict[str, Any] | None = None,
) -> dict[str, Any]:
    result = await current().http(method, path, absolute=True, body=body, query=query)
    return result or {"status": "ok"}


_SANDBOX_ROUTES: dict[str, tuple[str, str]] = {
    "health": ("GET", "sandbox/health"),
    "stats": ("GET", "sandbox/stats"),
    "sync": ("GET", "sandbox/sync"),
    "ensure": ("POST", "sandbox"),
    "execute": ("POST", "sandbox/execute"),
    "restart": ("POST", "sandbox/restart"),
    "proxy-auth": ("POST", "sandbox/proxy-auth-cookie"),
    "terminal-start": ("POST", "sandbox/terminal"),
    "http-list": ("GET", "sandbox/http-services"),
    "http-register": ("POST", "sandbox/http-services"),
    "terminate": ("DELETE", "sandbox"),
    "desktop-stop": ("DELETE", "sandbox/desktop"),
    "terminal-stop": ("DELETE", "sandbox/terminal"),
    "http-stop": ("DELETE", "sandbox/http-services/{service_id}"),
    "http-preview": ("POST", "sandbox/http-services/{service_id}/preview-session"),
}
_SANDBOX_BODY = frozenset({"ensure", "execute", "http-register"})


async def _sandbox_files(data: SandboxBytes, project: str) -> dict[str, Any] | None:
    if data.action == "read":
        return await _project_http(
            "GET",
            "sandbox/files/content",
            query={"path": _require(data.path, "path"), "max_bytes": data.max_bytes},
        )
    if data.action == "list":
        listed = _scalars(data.query, frozenset({"path", "limit", "cursor"}))
        listed.setdefault("path", data.path or "/")
        return await _project_http("GET", "sandbox/files", query=listed)
    if data.action == "download":
        return await _download(project, _require(data.path, "path"), data.max_bytes)
    return None


async def _sandbox_status(data: SandboxBytes) -> dict[str, Any] | None:
    if data.action not in {"status", "list-sandboxes"}:
        return None
    try:
        sandbox = await _project_http("GET", "sandbox")
    except OptionalBusinessError as exc:
        if data.action == "status" and exc.code == "page_not_found":
            return {"sandbox": None}
        raise
    if data.action == "list-sandboxes":
        return {"sandboxes": [sandbox], "total": 1}
    return sandbox


async def sandbox_bytes(
    _ctx: CommandContext, payload: dict[str, Any], _progress: Progress | None
) -> dict[str, Any]:
    data = SandboxBytes.model_validate(payload)
    project = current().project_id
    if not isinstance(project, str) or not project:
        raise CommandError("forbidden", "project scope required")
    files = await _sandbox_files(data, project)
    if files is not None:
        return files
    status = await _sandbox_status(data)
    if status is not None:
        return status
    if data.action == "desktop-start":
        return await _project_http(
            "POST",
            "sandbox/desktop",
            query={"resolution": data.resolution or "1920x1080"},
        )
    spec = _SANDBOX_ROUTES.get(data.action)
    if spec is None:
        raise CommandError("forbidden", "unsupported sandbox action")
    method, template = spec
    service_id = data.service_id
    if "{service_id}" in template:
        service_id = _require(service_id, "service_id")
    body = _body(data.body) if data.action in _SANDBOX_BODY else None
    if data.action == "ensure":
        body = body or {"auto_create": True}
    result = await _project_http(method, template.format(service_id=service_id or ""), body=body)
    return result or {"status": "ok"}


async def _download(project: str, path: str, max_bytes: int) -> dict[str, Any]:
    payload = await current().http_bytes(
        f"/api/v1/projects/{project}/sandbox/files/download",
        query={"path": path, "max_bytes": max_bytes},
    )
    encoded = payload.get("content_base64")
    if not isinstance(encoded, str) or len(encoded) > 48_000:
        raise CommandError("payload_too_large", "sandbox bytes exceeded 64 KiB")
    return payload


async def read_plan(
    ctx: CommandContext, payload: dict[str, Any], _progress: Progress | None
) -> dict[str, Any]:
    data = PlanRead.model_validate(payload)
    await _own_conversation(ctx, data.conversation_id)
    if data.view == "mode":
        return await _canonical(ctx, "GET", f"plan/mode/{data.conversation_id}")
    return await _canonical(ctx, "GET", f"plan/tasks/{data.conversation_id}")


async def definitions(
    _ctx: CommandContext, payload: dict[str, Any], _progress: Progress | None
) -> dict[str, Any]:
    data = DefinitionCall.model_validate(payload)
    query = _scope_query(
        data.query,
        frozenset(
            {
                "scope",
                "search",
                "sort",
                "enabled_only",
                "enabled",
                "limit",
                "offset",
                "include_total",
            }
        ),
    )
    if data.action == "list":
        query["include_total"] = True
        return await _canonical(_ctx, "GET", "definitions", query=query)
    if data.action == "create":
        return await _canonical(_ctx, "POST", "definitions", body=_body(data.body), query=query)
    definition_id = _require(data.definition_id, "definition_id")
    if data.action == "get":
        return await _canonical(_ctx, "GET", f"definitions/{definition_id}", query=query)
    if data.action == "update":
        return await _canonical(
            _ctx, "PUT", f"definitions/{definition_id}", body=_body(data.body), query=query
        )
    if data.action == "delete":
        await _canonical(_ctx, "DELETE", f"definitions/{definition_id}", query=query)
        return {"status": "ok"}
    if data.enabled is None:
        raise CommandError("invalid", "enabled is required")
    query = {**query, "enabled": data.enabled}
    return await _canonical(_ctx, "PATCH", f"definitions/{definition_id}/enabled", query=query)
