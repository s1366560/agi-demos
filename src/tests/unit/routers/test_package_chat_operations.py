"""The package sees only text and receipts from its authenticated project and turn."""

import base64
import json
from types import SimpleNamespace
from typing import Any

import pytest
from fastapi import FastAPI, Request, WebSocket
from pydantic import ValidationError

from plugins.business.agent.backend import chat_operations as ops
from plugins.business.agent.backend.chat_stream import stream_turn
from src.host.operations.application_commands import PackageOperationContext
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    ScopeBindingV2,
)

pytestmark = pytest.mark.unit


def context(app, db=None):
    request = Request(
        {"type": "http", "app": app, "headers": [(b"authorization", b"Bearer fixture-only")]}
    )
    return PackageOperationContext(
        request, db, SimpleNamespace(id="u"), ScopeBindingV2(tenant_id="t", project_id="p")
    )


async def test_turn_stream_dispatches_fixed_cloud_operation_and_projects_own_events():
    app = FastAPI()
    inbound = []

    @app.websocket("/api/v1/agent/ws")
    async def socket(ws: WebSocket):
        assert ws.headers.get("authorization") in (None, "")
        await ws.accept()
        await ws.send_json({"type": "connected", "data": {"user_id": "u"}})
        turn = await ws.receive_json()
        inbound.append(turn)

        async def send(kind, **fields):
            await ws.send_json({"type": kind, "conversation_id": "c", **fields})

        await send("ack", run_id="r", run_revision=1, message_id="m")
        await send("text_delta", run_id="other", data={"delta": "other turn"})
        await send("thought", run_id="other", data={"thought": "other turn", "thought_level": 1})
        await send("thought", run_id="r", data={"thought": "reason", "thought_level": 1})
        await send("text_delta", run_id="r", data={"delta": "text", "private": "internal"})
        await send("complete", run_id="r")
        await ws.receive()

    frames = []

    async def progress(frame):
        frames.append(frame)

    result = await stream_turn(
        context(app), {"conversation_id": "c", "message": "test", "message_id": "m"}, progress
    )
    assert result == {"run_id": "r", "status": "complete"}
    assert frames == [
        {"type": "accepted", "revision": 1, "run_id": "r"},
        {"type": "thought", "text": "reason"},
        {"type": "text_delta", "text": "text"},
    ]
    assert inbound == [
        {
            "type": "send_message",
            "project_id": "p",
            "execution_target": "cloud",
            "conversation_id": "c",
            "message": "test",
            "message_id": "m",
        }
    ]


def test_turn_stream_projects_tool_cards_snapshots_and_interaction_events():
    from src.host.operations.agent_package.turn_stream import project_message

    act = project_message(
        {
            "type": "act",
            "run_id": "r1",
            "data": {
                "call_id": "c1",
                "tool_name": "bash",
                "view": {"card": "terminal", "title": "bash", "command": "pytest"},
                "private": "stripped",
            },
        },
        "r1",
    )
    assert act == {
        "type": "tool_card",
        "call_id": "c1",
        "name": "bash",
        "status": "running",
        "is_error": False,
        "view": {"card": "terminal", "title": "bash", "command": "pytest"},
    }

    obs = project_message(
        {
            "type": "observe",
            "run_id": "r1",
            "data": {
                "call_id": "c1",
                "name": "bash",
                "is_error": True,
                "ptc_dispatches": [{"sub_call_id": "s1", "name": "read", "is_error": False, "preview": "ok"}],
            },
        },
        "r1",
    )
    assert obs is not None
    assert obs["status"] == "failed"
    assert obs["is_error"] is True
    assert len(obs["ptc_dispatches"]) == 1

    hitl = project_message({"type": "permission_asked", "run_id": "r1", "data": {"secret": "x"}}, "r1")
    assert hitl == {"type": "interaction_event", "event_type": "permission_asked"}

    snap = project_message(
        {"type": "session_projection_snapshot", "run_id": "r1", "data": {"session_id": "s1"}},
        "r1",
    )
    assert snap == {"type": "session_projection_snapshot", "snapshot": {"session_id": "s1"}}

    assert project_message({"type": "permission_asked", "run_id": "other", "data": {}}, "r1") is None


async def test_chat_operations_reject_cross_project_before_calling_handler(db_session):
    from plugins.business.agent.guest.binding import bind, reset
    from src.host.operations.agent_package.bridge import HostBridge
    from src.host.operations.business_guest.grant import issue_grant, snapshot_witness

    ctx = context(FastAPI(), db_session)
    grant = issue_grant(
        plugin_id="memstack-agent",
        release_digest="sha256:" + "a" * 64,
        command_id="chat-list",
        operation="app.agent.list",
        approved_permissions=frozenset({"app.agent.list", "app.agent.history"}),
    )
    token = bind(HostBridge(ctx, grant, snapshot_witness(grant)))
    try:
        await _reject_cross_project(ctx)
    finally:
        reset(token)


async def _reject_cross_project(ctx):
    for op, payload in [
        (ops.rename, {"conversation_id": "other", "title": "new title"}),
        (ops.history, {"conversation_id": "other"}),
        (ops.cancel, {"conversation_id": "other", "run_id": "run", "expected_revision": 1}),
        (ops.turn, {"conversation_id": "other", "message": "hi", "message_id": "m"}),
        (ops.follow, {"conversation_id": "other", "from_time_us": 0}),
    ]:
        with pytest.raises(OptionalBusinessError, match="conversation unavailable"):
            await op(ctx, payload, None)
    with pytest.raises(ValidationError):
        await ops.turn(
            ctx,
            {"conversation_id": "c", "message_id": "m", "message": "hi", "permission_mode": "full"},
            None,
        )
    with pytest.raises(ValidationError):
        await ops.history(ctx, {"conversation_id": "../secrets"}, None)


async def test_standalone_signed_agent_commands_reach_only_the_device_journal(db_session):
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat

    from plugins.business.agent.release import build_release
    from src.host.operations.device_conversations import DEVICE_HISTORY_OPERATIONS
    from src.host.packages.project_plugin_installation import ProjectPluginInstallationService
    from src.infrastructure.plugins.v2.project_package_execution import dispatch_project_command

    app = FastAPI()
    app.state.package_kernel_requires_application_runtime = True
    app.state.package_operations_v1 = dict(DEVICE_HISTORY_OPERATIONS)
    ctx = context(app, db_session)
    signer = Ed25519PrivateKey.generate()
    public = signer.public_key().public_bytes(Encoding.PEM, PublicFormat.SubjectPublicKeyInfo)
    installer = ProjectPluginInstallationService(db_session, ctx.scope, (public.decode(),))
    archive = build_release("localhost:5000/test@sha256:" + "a" * 64, "1.0.0", signer)
    package = await installer.inspect(archive)

    async def call(command, payload, actor=ctx):
        return await dispatch_project_command(
            package, actor.scope, command, payload, application=actor
        )

    row = await call("chat-create", {"title": "Local fixture", "execution_target": "local"})
    assert (await call("chat-list", {"workbench": True, "conversation_id": row["id"]}))[
        "items"
    ] == [row]
    assert await call("chat-history", {"conversation_id": row["id"], "limit": 200}) == {
        "messages": [],
        "before": None,
    }
    other = PackageOperationContext(ctx.request, db_session, SimpleNamespace(id="other"), ctx.scope)
    with pytest.raises(OptionalBusinessError, match="conversation unavailable"):
        await call("chat-history", {"conversation_id": row["id"]}, other)
    with pytest.raises(OptionalBusinessError, match="application runtime is not configured"):
        await call("chat-turn", {"conversation_id": row["id"], "message": "not a local turn"})


async def test_device_conversation_rename_survives_history_refresh(db_session):
    from src.host.operations.device_conversations import create_owned, list_owned, rename_owned

    ctx = context(FastAPI(), db_session)
    conversation = await create_owned(ctx, {"title": "Original", "execution_target": "local"}, None)
    result = await rename_owned(
        ctx, {"conversation_id": conversation["id"], "title": "  New  "}, None
    )
    assert result == {"id": conversation["id"], "title": "New"}
    assert (await list_owned(ctx, {}, None))["items"] == [
        {**conversation, "title": "New"},
    ]


async def test_workspace_scoped_create_and_list_are_bound_to_device_owner(db_session, monkeypatch):
    from src.host.operations.device_conversations import create_owned, list_owned
    from src.infrastructure.adapters.primary.web import workspace_authority

    ctx = context(FastAPI(), db_session)
    ctx.user.is_superuser = False
    checked = []

    async def require_scope(request, **scope):
        checked.append(scope)
        if scope["workspace_id"] != "mine":
            raise OptionalBusinessError("forbidden", "workspace unavailable")

    monkeypatch.setattr(workspace_authority, "require_workspace_scope", require_scope)
    await create_owned(ctx, {"title": "Unbound"}, None)
    created = await create_owned(ctx, {"title": "In workspace", "workspace_id": "mine"}, None)
    result = await list_owned(ctx, {"workspace_id": "mine", "conversation_id": created["id"]}, None)
    assert result["items"] == [created]
    with pytest.raises(OptionalBusinessError, match="workspace unavailable"):
        await create_owned(ctx, {"title": "Denied", "workspace_id": "other"}, None)
    assert [scope["workspace_id"] for scope in checked] == ["mine", "mine", "other"]
    assert all(
        scope["tenant_id"] == "t" and scope["project_id"] == "p" and scope["user_id"] == "u"
        for scope in checked
    )


async def test_cloud_workspace_chat_uses_canonical_link_and_handles_deep_bookmark(
    monkeypatch, db_session
):
    ctx = context(FastAPI(), db_session)
    pinned = "workspace-chat:mine:old-conversation"
    requests = []

    async def canonical(_ctx, method, path, **kwargs):
        requests.append((method, path, kwargs))
        if path == "conversations" and method == "GET":
            return {"items": []}
        return {
            "id": pinned,
            "workspace_id": "mine",
            "title": "Pinned",
            "execution_target": "cloud",
        }

    async def owned(_ctx, identifier):
        assert identifier == pinned

    monkeypatch.setattr(ops, "_canonical", canonical)
    monkeypatch.setattr(ops, "_own_conversation", owned)
    await ops.create(ctx, {"title": "Pinned", "workspace_id": "mine"}, None)
    assert requests[-1] == (
        "POST",
        "conversations",
        {
            "body": {
                "project_id": "p",
                "title": "Pinned",
                "workspace_id": "mine",
                "agent_config": {"capability_mode": "work"},
            }
        },
    )
    result = await ops.list_conversations(
        ctx, {"workspace_id": "mine", "conversation_id": pinned}, None
    )
    assert result["items"][0]["id"] == pinned
    assert ("GET", "conversations", {"query": {"workspace_id": "mine"}}) in requests
    with pytest.raises(OptionalBusinessError, match="this workspace"):
        await ops.list_conversations(
            ctx, {"workspace_id": "other", "conversation_id": pinned}, None
        )


def _conversation_row(identifier: str) -> dict[str, str]:
    return {"id": identifier, "title": identifier.upper(), "execution_target": "cloud"}


async def test_conversation_list_pages_through_both_lists_of_the_workbench(db_session, monkeypatch):
    """The workbench lists unbound conversations first and grouped ones after, a page at a time."""
    from plugins.business.agent.backend import chat_operations as operations

    ctx = context(FastAPI(), db_session)

    async def owned(*_args):
        return None

    requests: list[dict[str, str | int] | None] = []
    unbound: dict[str, Any] = {
        "items": [_conversation_row(f"u{i}") for i in range(10)],
        "has_more": True,
    }
    grouped: dict[str, Any] = {
        "items": [_conversation_row("g1"), _conversation_row("u3")],
        "has_more": False,
    }

    async def canonical(_ctx, method, path, **kwargs):
        assert (method, path) == ("GET", "conversations")
        requests.append(kwargs.get("query"))
        return grouped if kwargs["query"].get("group_by_workspace") else unbound

    monkeypatch.setattr(operations, "_own_conversation", owned)
    monkeypatch.setattr(operations, "_canonical", canonical)

    first = await operations.list_conversations(ctx, {"workbench": True, "limit": 10}, None)

    # A grouped row that was already listed is not repeated.
    assert [row["id"] for row in first["items"]] == [f"u{i}" for i in range(10)] + ["g1"]
    assert first["has_more"] is True
    assert isinstance(first["cursor"], str)
    assert requests == [
        {"limit": 10, "offset": 0, "unbound_only": "true"},
        {"limit": 10, "offset": 0, "group_by_workspace": "true"},
    ]

    requests.clear()
    unbound.clear()
    unbound.update({"items": [_conversation_row("u10")], "has_more": False})
    second = await operations.list_conversations(
        ctx, {"workbench": True, "limit": 10, "cursor": first["cursor"]}, None
    )

    # Only the list that still had rows is asked again.
    assert requests == [{"limit": 10, "offset": 10, "unbound_only": "true"}]
    assert [row["id"] for row in second["items"]] == ["u10"]
    assert second["has_more"] is False
    assert second["cursor"] is None


async def test_conversation_list_starts_over_from_a_cursor_that_cannot_be_read(
    db_session, monkeypatch
):
    from plugins.business.agent.backend import chat_operations as operations

    ctx = context(FastAPI(), db_session)

    async def owned(*_args):
        return None

    requests: list[dict[str, str | int] | None] = []

    async def canonical(_ctx, method, path, **kwargs):
        requests.append(kwargs.get("query"))
        return {"items": [], "has_more": False}

    monkeypatch.setattr(operations, "_own_conversation", owned)
    monkeypatch.setattr(operations, "_canonical", canonical)

    result = await operations.list_conversations(
        ctx, {"workbench": True, "limit": 10, "cursor": "not-a-cursor"}, None
    )

    assert result == {"items": [], "has_more": False, "cursor": None}
    assert [request["offset"] for request in requests] == [0, 0]


async def test_conversation_list_of_a_workspace_reports_whether_more_follow(
    db_session, monkeypatch
):
    from plugins.business.agent.backend import chat_operations as operations

    ctx = context(FastAPI(), db_session)

    async def owned(*_args):
        return None

    async def canonical(_ctx, method, path, **kwargs):
        assert kwargs["query"] == {"workspace_id": "mine", "offset": 20}
        return {"items": [_conversation_row("w1")], "has_more": True}

    monkeypatch.setattr(operations, "_own_conversation", owned)
    monkeypatch.setattr(operations, "_canonical", canonical)

    result = await operations.list_conversations(
        ctx,
        {
            "workspace_id": "mine",
            "cursor": base64.urlsafe_b64encode(
                json.dumps({"o": [20, 20], "m": [True, True]}).encode()
            ).decode("ascii"),
        },
        None,
    )

    assert result["items"][0]["id"] == "w1"
    assert result["has_more"] is True
    assert isinstance(result["cursor"], str)


async def test_conversation_list_names_how_much_a_conversation_holds(db_session, monkeypatch):
    from plugins.business.agent.backend import chat_operations as operations

    ctx = context(FastAPI(), db_session)

    async def owned(*_args):
        return None

    async def canonical(_ctx, method, path, **_kwargs):
        return {
            "items": [
                {**_conversation_row("c1"), "message_count": 12},
                {**_conversation_row("c2"), "message_count": "many"},
                _conversation_row("c3"),
            ],
            "has_more": False,
        }

    monkeypatch.setattr(operations, "_own_conversation", owned)
    monkeypatch.setattr(operations, "_canonical", canonical)

    items = (await operations.list_conversations(ctx, {"workbench": True}, None))["items"]

    # A count the workbench can show is passed on; anything else is left out.
    assert [item.get("message_count") for item in items] == [12, None, None]


async def test_history_keeps_turn_order_and_reasoning_without_tool_arguments(
    db_session, monkeypatch
):
    from plugins.business.agent.backend import chat_operations as operations

    ctx = context(FastAPI(), db_session)

    async def owned(*_args):
        return None

    requests = []

    async def canonical(_ctx, method, path, **kwargs):
        assert (method, path) == ("GET", "conversations/c/messages")
        requests.append(kwargs["query"])
        return {
            "has_more": False,
            "timeline": [
                {
                    "id": "u1",
                    "type": "user_message",
                    "content": "hi",
                    "eventTimeUs": 10,
                    "eventCounter": 0,
                    "timestamp": 1,
                },
                {"id": "t1", "type": "thought", "content": "reason", "eventTimeUs": 11},
                {
                    "id": "a1",
                    "type": "act",
                    "toolName": "bash",
                    "toolInput": {"command": "pwd"},
                    "eventTimeUs": 12,
                },
                {
                    "id": "m1",
                    "type": "assistant_message",
                    "content": "done",
                    "eventTimeUs": 14,
                    "eventCounter": 1,
                    "timestamp": 2,
                    "metadata": {
                        "executionSummary": {
                            "step_count": 3,
                            "call_count": 3,
                            "total_cost": 0.110761,
                            "total_cost_formatted": "$0.110761",
                            "total_tokens": {"input": 78409, "output": 443, "total": 79115},
                            "agent_loop": {"plugin_id": "memstack-kernel"},
                        },
                        "internal": "kept on the server",
                    },
                },
            ],
        }

    monkeypatch.setattr(operations, "_own_conversation", owned)
    monkeypatch.setattr(operations, "_canonical", canonical)

    result = await operations.history(ctx, {"conversation_id": "c", "limit": 500}, None)

    assert requests == [{"limit": 500}]
    assert result["before"] is None
    assert result["messages"] == [
        {
            "id": "u1",
            "role": "user_message",
            "content": "hi",
            "timestamp": 1,
            "eventTimeUs": 10,
            "eventCounter": 0,
        },
        {
            "id": "m1",
            "role": "assistant_message",
            "content": "done",
            "timestamp": 2,
            "eventTimeUs": 14,
            "eventCounter": 1,
            # The transcript shows the counters of a finished answer above it,
            # under the same names whether storage kept snake case or camel case.
            "summary": {
                "stepCount": 3,
                "callCount": 3,
                "totalCost": 0.110761,
                "totalCostFormatted": "$0.110761",
                "totalTokens": {"input": 78409, "output": 443, "total": 79115},
            },
        },
    ]
    # Reasoning is part of the visible transcript; tool arguments belong to the
    # interactions capability, and other message metadata stays on the server.
    assert result["thoughts"] == [{"id": "t1", "content": "reason", "eventTimeUs": 11}]
    assert "toolInput" not in str(result)
    assert "agent_loop" not in str(result)
    assert "internal" not in str(result)


async def test_interactions_keep_every_event_in_order_and_show_only_what_a_transcript_reads(
    db_session, monkeypatch
):
    from plugins.business.agent.backend import workbench

    ctx = context(FastAPI(), db_session)

    async def owned(*_args):
        return None

    async def canonical(_ctx, method, path, **_kwargs):
        assert method == "GET"
        if path.endswith("/pending"):
            return {
                "requests": [
                    {
                        "id": "env-pending",
                        "request_type": "env_var",
                        "question": "",
                        "options": [],
                        "created_at": "2026-11-26T00:00:00",
                        "expires_at": "2026-11-26T00:05:00",
                        "authority_revision": 3,
                        "context": {"requested_variables": ["TOKEN"]},
                        "metadata": {"internal": "kept on the server"},
                    },
                    {
                        "id": "native",
                        "request_type": "permission",
                        "native_binding": {"device_id": "private"},
                    },
                    {"id": "other", "request_type": "plan_approval"},
                ]
            }
        return {
            "timeline": [
                {
                    "id": "u1",
                    "type": "user_message",
                    "content": "private question",
                    "metadata": {"fileMetadata": [{"filename": "a.txt"}]},
                    "eventTimeUs": 1,
                },
                {
                    "id": "t1",
                    "type": "thought",
                    "content": "private reasoning",
                    "eventTimeUs": 2,
                },
                {
                    # An argument draft of the call below. The transcript drops it
                    # once the execution is read, by the one field that marks it.
                    "id": "act_delta-2-1",
                    "type": "act",
                    "execution_id": "k1",
                    "call_id": "k1",
                    "message_id": "message-1",
                    "toolName": "bash",
                    "toolInput": {"command": "pwd"},
                    "metadata": {
                        "sourceEventType": "act_delta",
                        "status": "preparing",
                        "internal": "kept on the server",
                    },
                    "eventTimeUs": 2,
                    "eventCounter": 1,
                },
                {
                    "id": "a1",
                    "type": "act",
                    "execution_id": "e1",
                    "call_id": "k1",
                    "message_id": "message-1",
                    "toolName": "bash",
                    "toolInput": {"command": "pwd"},
                    "eventTimeUs": 3,
                    "eventCounter": 0,
                    "execution": {
                        "startTime": 1.0,
                        "endTime": 2.0,
                        "duration": 1000,
                        "status": "success",
                    },
                },
                {
                    "id": "p1",
                    "type": "permission_asked",
                    "requestId": "perm",
                    "toolName": "bash",
                    "riskLevel": "low",
                    "description": "run pwd",
                    "answered": True,
                    "granted": True,
                    # The transcript hides a request that policy allowed by itself.
                    "autoApproved": True,
                    "auto_approved": True,
                    "eventTimeUs": 4,
                    "eventCounter": 0,
                    "context": {"internal": "kept on the server"},
                },
                {
                    "id": "o1",
                    "type": "observe",
                    "execution_id": "e1",
                    "call_id": "k1",
                    "toolName": "bash",
                    "toolOutput": "/workspace",
                    "isError": False,
                    "eventTimeUs": 5,
                    "eventCounter": 0,
                },
                # Not drawn. It still ends the group of tool steps before it, so it
                # keeps its place and nothing else.
                {
                    "id": "k1",
                    "type": "task_updated",
                    "payload": {"tasks": [{"title": "hidden"}]},
                    "eventTimeUs": 6,
                    "eventCounter": 0,
                    "timestamp": 6,
                },
                {
                    "id": "r1",
                    "type": "permission_replied",
                    "requestId": "perm",
                    "granted": True,
                    "autoApproved": True,
                    "auto_approved": True,
                    "preset": "full",
                    "eventTimeUs": 7,
                },
                {
                    "id": "e1",
                    "type": "error",
                    "message": "model override has no provider route",
                    "code": "model_override_route_missing",
                    "eventTimeUs": 8,
                },
                {
                    "id": "v1",
                    "type": "env_var_requested",
                    "requestId": "env",
                    "toolName": "bash",
                    "fields": [{"name": "TOKEN", "label": "Token"}],
                    "message": "",
                    "context": {"save_scope": "tenant", "internal": "kept on the server"},
                    "answered": True,
                    "values": {"TOKEN": "fixture-secret-value"},
                    "providedVariables": ["TOKEN"],
                    "eventTimeUs": 9,
                },
                {
                    "id": "s1",
                    "type": "selection_trace",
                    "payload": {"hidden": True},
                    "eventTimeUs": 10,
                },
                {
                    "id": "mr1",
                    "type": "memory_recalled",
                    "memories": [
                        {
                            "content": "Earlier report",
                            "score": 0.82,
                            "source": "memory_index",
                            "category": "decision",
                            "source_id": "mem-1",
                            "embedding": [0.1, 0.2],
                        }
                    ],
                    "count": 1,
                    "searchMs": 1350,
                    "payload": {"plugin_generation": {"digest": "kept on the server"}},
                    "eventTimeUs": 11,
                },
                {
                    "id": "mc1",
                    "type": "memory_captured",
                    "capturedCount": 2,
                    "categories": ["entity", "episode"],
                    "payload": {"agent_id": "builtin:all-access"},
                    "eventTimeUs": 12,
                },
            ]
        }

    monkeypatch.setattr(workbench, "_own_conversation", owned)
    monkeypatch.setattr(workbench, "_canonical", canonical)

    result = await workbench.interactions(ctx, {"conversation_id": "c"}, None)

    execution = {"startTime": 1.0, "endTime": 2.0, "duration": 1000, "status": "success"}
    assert result == {
        # An environment-variable request waits here to be answered; a request bound
        # to a device and one of another kind are not this page's to answer.
        "requests": [
            {
                "id": "env-pending",
                "request_type": "env_var",
                "question": "",
                "options": [],
                "created_at": "2026-11-26T00:00:00",
                "expires_at": "2026-11-26T00:05:00",
                "authority_revision": 3,
            }
        ],
        "events": [
            {"id": "u1", "type": "user_message", "eventTimeUs": 1},
            {"id": "t1", "type": "thought", "eventTimeUs": 2},
            {
                "id": "act_delta-2-1",
                "type": "act",
                "execution_id": "k1",
                "call_id": "k1",
                "message_id": "message-1",
                "toolName": "bash",
                "toolInput": {"command": "pwd"},
                "metadata": {"sourceEventType": "act_delta"},
                "eventTimeUs": 2,
                "eventCounter": 1,
            },
            {
                "id": "a1",
                "type": "act",
                "execution_id": "e1",
                "call_id": "k1",
                "message_id": "message-1",
                "toolName": "bash",
                "toolInput": {"command": "pwd"},
                "eventTimeUs": 3,
                "eventCounter": 0,
                "execution": execution,
            },
            {
                "id": "p1",
                "type": "permission_asked",
                "requestId": "perm",
                "toolName": "bash",
                "riskLevel": "low",
                "description": "run pwd",
                "answered": True,
                "granted": True,
                "autoApproved": True,
                "auto_approved": True,
                "eventTimeUs": 4,
                "eventCounter": 0,
            },
            {
                "id": "o1",
                "type": "observe",
                "execution_id": "e1",
                "call_id": "k1",
                "toolName": "bash",
                "toolOutput": "/workspace",
                "isError": False,
                "eventTimeUs": 5,
                "eventCounter": 0,
            },
            {
                "id": "k1",
                "type": "task_updated",
                "eventTimeUs": 6,
                "eventCounter": 0,
                "timestamp": 6,
            },
            {
                "id": "r1",
                "type": "permission_replied",
                "requestId": "perm",
                "granted": True,
                "autoApproved": True,
                "auto_approved": True,
                "eventTimeUs": 7,
            },
            {
                "id": "e1",
                "type": "error",
                "message": "model override has no provider route",
                "code": "model_override_route_missing",
                "eventTimeUs": 8,
            },
            {
                "id": "v1",
                "type": "env_var_requested",
                "requestId": "env",
                "toolName": "bash",
                "fields": [{"name": "TOKEN", "label": "Token"}],
                "message": "",
                "answered": True,
                "providedVariables": ["TOKEN"],
                "eventTimeUs": 9,
            },
            {"id": "s1", "type": "selection_trace", "eventTimeUs": 10},
            {
                # A recalled memory is shown with its text, score, source and category.
                "id": "mr1",
                "type": "memory_recalled",
                "memories": [
                    {
                        "content": "Earlier report",
                        "score": 0.82,
                        "source": "memory_index",
                        "category": "decision",
                    }
                ],
                "count": 1,
                "searchMs": 1350,
                "eventTimeUs": 11,
            },
            {
                "id": "mc1",
                "type": "memory_captured",
                "capturedCount": 2,
                "categories": ["entity", "episode"],
                "eventTimeUs": 12,
            },
        ],
    }
    # Message text, event payloads and the values of an environment-variable answer
    # stay on the server.
    for kept in (
        "private question",
        "private reasoning",
        "fileMetadata",
        "executionSummary",
        "payload",
        "hidden",
        "context",
        "values",
        "secret",
        "preset",
        "embedding",
        "source_id",
        "digest",
        "builtin",
        "preparing",
        "synthesizeObserve",
        "internal",
    ):
        assert kept not in str(result)


def test_transcript_event_carries_what_the_canvas_opens_as_a_tab():
    from plugins.business.agent.backend import workbench

    row = {
        "id": "canvas-1",
        "type": "canvas_updated",
        "eventTimeUs": 4,
        "action": "created",
        "block_id": "b1",
        "block": {
            "id": "b1",
            "title": "Report",
            "block_type": "code",
            "content": "print(1)",
            "metadata": {
                "language": "python",
                "surface_id": "s",
                "internal": "kept on the server",
            },
            "position": 3,
        },
        "version": 1,
    }
    assert workbench.transcript_event(row) == {
        "id": "canvas-1",
        "type": "canvas_updated",
        "eventTimeUs": 4,
        "action": "created",
        "block_id": "b1",
        "block": {
            "id": "b1",
            "title": "Report",
            "block_type": "code",
            "content": "print(1)",
            "metadata": {"language": "python", "surface_id": "s"},
        },
    }
    # A block without metadata the canvas reads has no metadata at all.
    bare = workbench.transcript_event({**row, "block": {"id": "b2", "block_type": "markdown"}})
    assert bare["block"] == {"id": "b2", "block_type": "markdown"}


def test_transcript_event_carries_what_the_card_of_a_file_reads():
    from plugins.business.agent.backend import workbench

    row = {
        "id": "art-1",
        "type": "artifact_created",
        "eventTimeUs": 5,
        "artifactId": "a1",
        "filename": "report.pdf",
        "mimeType": "application/pdf",
        "category": "document",
        "sizeBytes": 10,
        "url": "",
        "previewUrl": "",
        "sourceTool": "export_artifact",
        "sourcePath": "/tmp/report.pdf",
        "metadata": {"internal": "kept on the server"},
    }
    # The address is left to the artifact view, which signs it anew.
    assert workbench.transcript_event(row) == {
        "id": "art-1",
        "type": "artifact_created",
        "eventTimeUs": 5,
        "artifactId": "a1",
        "filename": "report.pdf",
        "mimeType": "application/pdf",
        "category": "document",
        "sizeBytes": 10,
        "url": "",
        "previewUrl": "",
        "sourceTool": "export_artifact",
    }


async def test_artifact_of_a_conversation_is_signed_again_and_comes_as_a_picture(
    db_session, monkeypatch
):
    from plugins.business.agent.backend import workbench

    ctx = context(FastAPI(), db_session)
    calls = []

    async def owned(*_args):
        return None

    async def http(_ctx, method, path, **_kwargs):
        calls.append((method, path))
        if path == "/api/v1/artifacts/a1":
            return {
                "conversation_id": "c",
                "project_id": "p",
                "status": "ready",
                "mime_type": "image/png",
                "size_bytes": 12,
            }
        assert (method, path) == ("POST", "/api/v1/artifacts/a1/refresh-url")
        return {"artifact_id": "a1", "url": "http://files/a1.png?X-Amz-Signature=new"}

    async def pieces(_ctx, path):
        assert path == "/api/v1/artifacts/a1/content/bytes"
        return "image/png", b"\x89PNG"

    monkeypatch.setattr(workbench, "_own_conversation", owned)
    monkeypatch.setattr(workbench, "_canonical_http", http)
    monkeypatch.setattr(workbench, "canonical_bytes", pieces)

    result = await workbench.interactions(
        ctx, {"conversation_id": "c", "view": "artifact", "artifact_id": "a1"}, None
    )

    assert result == {
        "artifact": {
            "id": "a1",
            "status": "ready",
            "url": "http://files/a1.png?X-Amz-Signature=new",
            "preview": "data:image/png;base64," + base64.b64encode(b"\x89PNG").decode("ascii"),
        }
    }
    assert calls == [
        ("GET", "/api/v1/artifacts/a1"),
        ("POST", "/api/v1/artifacts/a1/refresh-url"),
    ]


async def test_artifact_of_another_conversation_is_not_read(db_session, monkeypatch):
    from plugins.business.agent.backend import workbench

    ctx = context(FastAPI(), db_session)
    calls = []

    async def owned(*_args):
        return None

    async def http(_ctx, method, path, **_kwargs):
        calls.append((method, path))
        return {"conversation_id": "another", "project_id": "p", "status": "ready"}

    async def pieces(*_args):
        raise AssertionError("the bytes of another conversation are not read")

    monkeypatch.setattr(workbench, "_own_conversation", owned)
    monkeypatch.setattr(workbench, "_canonical_http", http)
    monkeypatch.setattr(workbench, "canonical_bytes", pieces)

    with pytest.raises(OptionalBusinessError) as refused:
        await workbench.interactions(
            ctx, {"conversation_id": "c", "view": "artifact", "artifact_id": "a1"}, None
        )

    assert refused.value.code == "forbidden"
    assert calls == [("GET", "/api/v1/artifacts/a1")]


@pytest.mark.parametrize(
    ("row", "expected", "carried"),
    [
        (
            {"status": "pending", "mime_type": "image/png", "size_bytes": 10},
            {"status": "pending"},
            False,
        ),
        (
            {"status": "error", "mime_type": "text/plain", "size_bytes": 10},
            {"status": "error"},
            False,
        ),
        # A picture too large to carry is opened by its address instead.
        (
            {"status": "ready", "mime_type": "image/png", "size_bytes": 3_000_000},
            {"status": "ready", "url": "http://files/a1.png?X-Amz-Signature=new"},
            False,
        ),
        # A document the page cannot show as it is is opened by its address.
        (
            {"status": "ready", "mime_type": "application/pdf", "size_bytes": 10},
            {"status": "ready", "url": "http://files/a1.png?X-Amz-Signature=new"},
            False,
        ),
        (
            {
                "status": "ready",
                "mime_type": "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                "size_bytes": 10,
            },
            {"status": "ready", "url": "http://files/a1.png?X-Amz-Signature=new"},
            False,
        ),
        (
            {"status": "ready", "mime_type": "text/plain", "size_bytes": 10},
            {
                "status": "ready",
                "url": "http://files/a1.png?X-Amz-Signature=new",
                "mime_type": "text/plain",
                "content": "hello",
            },
            True,
        ),
    ],
)
async def test_artifact_is_carried_only_as_what_the_page_can_show(
    db_session, monkeypatch, row, expected, carried
):
    from plugins.business.agent.backend import workbench

    ctx = context(FastAPI(), db_session)
    calls = []
    pieces = []

    async def owned(*_args):
        return None

    async def http(_ctx, method, path, **_kwargs):
        calls.append((method, path))
        if path == "/api/v1/artifacts/a1":
            return {"conversation_id": "c", "project_id": "p", **row}
        return {"artifact_id": "a1", "url": "http://files/a1.png?X-Amz-Signature=new"}

    async def read_pieces(_ctx, path):
        pieces.append(path)
        return "text/plain", b"hello"

    monkeypatch.setattr(workbench, "_own_conversation", owned)
    monkeypatch.setattr(workbench, "_canonical_http", http)
    monkeypatch.setattr(workbench, "canonical_bytes", read_pieces)

    result = await workbench.interactions(
        ctx, {"conversation_id": "c", "view": "artifact", "artifact_id": "a1"}, None
    )

    assert result == {"artifact": {"id": "a1", **expected}}
    assert calls[0] == ("GET", "/api/v1/artifacts/a1")
    assert len(calls) == (2 if row["status"] == "ready" else 1)
    # Only what the page can show is read from the storage.
    assert pieces == (["/api/v1/artifacts/a1/content/bytes"] if carried else [])


async def test_artifact_view_names_a_file(db_session, monkeypatch):
    from plugins.business.agent.backend import workbench

    async def owned(*_args):
        return None

    async def http(*_args, **_kwargs):
        raise AssertionError("no file was named, so nothing is read")

    monkeypatch.setattr(workbench, "_own_conversation", owned)
    monkeypatch.setattr(workbench, "_canonical_http", http)

    with pytest.raises(OptionalBusinessError) as refused:
        await workbench.interactions(
            context(FastAPI(), db_session),
            {"conversation_id": "c", "view": "artifact"},
            None,
        )

    assert refused.value.code == "page_request_invalid"


async def test_canvas_files_list_and_read_the_project_sandbox_with_fixed_tools(
    db_session, monkeypatch
):
    from plugins.business.agent.backend import workbench

    ctx = context(FastAPI(), db_session)
    calls = []

    async def canonical(_ctx, method, path, **options):
        calls.append((method, path, options))
        return {
            "success": True,
            "is_error": False,
            "content": [
                {"type": "text", "text": "Found 2 files\n/workspace/a.py\n/workspace/out/b.txt"}
            ],
        }

    async def http(_ctx, method, path, **options):
        calls.append((method, path, options))
        return {
            "artifacts": [
                {
                    "id": "x",
                    "filename": "a.txt",
                    "mime_type": "text/plain",
                    "category": "text",
                    "size_bytes": 3,
                    "status": "ready",
                    "url": "http://files/signed",
                    "project_id": "p",
                }
            ],
            "total": 1,
        }

    monkeypatch.setattr(workbench, "_canonical", canonical)
    monkeypatch.setattr(workbench, "_canonical_http", http)

    listed = await workbench.canvas_files(ctx, {"view": "sandbox"}, None)

    assert listed == {
        "content": "Found 2 files\n/workspace/a.py\n/workspace/out/b.txt",
        "is_error": False,
    }
    assert calls == [
        (
            "POST",
            "sandbox/execute",
            {
                "project_route": True,
                "body": {
                    "tool_name": "glob",
                    "arguments": {
                        "pattern": "**/*",
                        "path": "/workspace",
                        "max_results": 500,
                    },
                    "timeout": 30,
                },
            },
        )
    ]

    calls.clear()
    read = await workbench.canvas_files(ctx, {"view": "read", "path": "/workspace/out/b.txt"}, None)

    assert read == listed
    method, path, options = calls[0]
    assert (method, path) == ("POST", "sandbox/execute")
    assert options["body"]["tool_name"] == "read"
    assert options["body"]["arguments"] == {
        "file_path": "/workspace/out/b.txt",
        "offset": 0,
        "limit": 50000,
        "raw": True,
    }

    calls.clear()
    produced = await workbench.canvas_files(ctx, {"view": "artifacts"}, None)

    # What the page lists is the file and its kind; where it is stored stays on the server.
    assert produced == {
        "artifacts": [
            {
                "id": "x",
                "filename": "a.txt",
                "mime_type": "text/plain",
                "category": "text",
                "size_bytes": 3,
                "status": "ready",
            }
        ]
    }
    assert calls[0][:2] == ("GET", "/api/v1/artifacts")


@pytest.mark.parametrize(
    "path",
    [
        "/etc/passwd",
        "/workspace",
        "/workspace/",
        "/workspace/../etc/passwd",
        "/workspace//a.txt",
        "workspace/a.txt",
        "/workspace/a\\b.txt",
        "/workspace/a\u0000b.txt",
        "/workspace/./a.txt",
        "/other/workspace/a.txt",
    ],
)
async def test_canvas_files_do_not_read_outside_the_workspace(db_session, monkeypatch, path):
    from plugins.business.agent.backend import workbench

    async def canonical(*_args, **_options):
        raise AssertionError("a path outside the workspace is not sent to the sandbox")

    monkeypatch.setattr(workbench, "_canonical", canonical)

    with pytest.raises(OptionalBusinessError) as refused:
        await workbench.canvas_files(
            context(FastAPI(), db_session), {"view": "read", "path": path}, None
        )

    assert refused.value.code == "page_request_invalid"


async def test_canvas_files_show_what_the_sandbox_answered(db_session, monkeypatch):
    from plugins.business.agent.backend import workbench

    async def canonical(*_args, **_options):
        return {"is_error": True, "content": [{"type": "text", "text": "File not found"}]}

    monkeypatch.setattr(workbench, "_canonical", canonical)

    # An error of the sandbox is the page's to show; it is not a failure of the command.
    assert await workbench.canvas_files(
        context(FastAPI(), db_session), {"view": "read", "path": "/workspace/gone.txt"}, None
    ) == {"content": "File not found", "is_error": True}


async def test_canvas_files_do_not_take_a_tool_from_the_page(db_session):
    from plugins.business.agent.backend import workbench

    with pytest.raises(ValidationError):
        await workbench.canvas_files(
            context(FastAPI(), db_session),
            {"view": "read", "path": "/workspace/a.txt", "tool_name": "bash"},
            None,
        )


async def test_follow_streams_the_running_turn_and_ends_when_it_ends(monkeypatch):
    """Opening a conversation while its turn runs follows it, as the original workbench does."""
    from plugins.business.agent.backend import chat_operations as operations

    app = FastAPI()
    inbound = []

    @app.websocket("/api/v1/agent/ws")
    async def socket(ws: WebSocket):
        await ws.accept()
        await ws.send_json({"type": "connected", "data": {"user_id": "u"}})
        inbound.append(await ws.receive_json())

        async def send(kind, **fields):
            await ws.send_json({"type": kind, "conversation_id": "c", **fields})

        await send("ack", action="subscribe")
        # Another conversation's events do not reach the page.
        await ws.send_json(
            {"type": "text_delta", "conversation_id": "other", "data": {"delta": "x"}}
        )
        await send("thought", data={"thought": "reason"}, event_time_us=101, event_counter=2)
        await send("text_delta", data={"delta": "text"})
        await send("complete")
        await ws.receive()

    frames = []

    async def progress(frame):
        frames.append(frame)

    async def owned(*_args):
        return None

    requests = []

    async def canonical(_ctx, method, path, **_kwargs):
        requests.append((method, path))
        return {"active_run": {"id": "r", "revision": 3, "status": "running"}}

    monkeypatch.setattr(operations, "_own_conversation", owned)
    monkeypatch.setattr(operations, "_canonical", canonical)

    result = await operations.follow(
        context(app), {"conversation_id": "c", "from_time_us": 5, "from_counter": 1}, progress
    )

    assert requests == [("GET", "conversations/c/active-run")]
    assert inbound == [
        {"type": "subscribe", "conversation_id": "c", "from_time_us": 5, "from_counter": 1}
    ]
    assert frames == [
        {"type": "accepted", "run_id": "r", "revision": 3},
        {"type": "thought", "text": "reason", "event_time_us": 101, "event_counter": 2},
        {"type": "text_delta", "text": "text"},
    ]
    assert result == {"status": "complete", "run_id": "r"}


async def test_follow_without_a_running_turn_returns_at_once(monkeypatch):
    from plugins.business.agent.backend import chat_operations as operations

    app = FastAPI()
    opened = []

    @app.websocket("/api/v1/agent/ws")
    async def socket(ws: WebSocket):
        opened.append(1)
        await ws.accept()

    async def owned(*_args):
        return None

    async def canonical(*_args, **_kwargs):
        return {"active_run": None, "reason_code": "no_active_run"}

    monkeypatch.setattr(operations, "_own_conversation", owned)
    monkeypatch.setattr(operations, "_canonical", canonical)

    result = await operations.follow(
        context(app), {"conversation_id": "c", "from_time_us": 0}, None
    )

    assert result == {"status": "idle"}
    assert opened == []


async def test_follow_that_hears_nothing_checks_whether_the_turn_still_runs(monkeypatch):
    """A turn can end between the status read and the subscription."""
    from plugins.business.agent.backend import chat_operations as operations, chat_stream

    app = FastAPI()
    inbound = []

    @app.websocket("/api/v1/agent/ws")
    async def socket(ws: WebSocket):
        await ws.accept()
        await ws.send_json({"type": "connected", "data": {"user_id": "u"}})
        inbound.append(await ws.receive_json())
        # Nothing follows: the turn already ended.
        await ws.receive()

    async def owned(*_args):
        return None

    reads = []

    async def canonical(*_args, **_kwargs):
        reads.append(1)
        running = len(reads) == 1
        return {"active_run": {"id": "r", "revision": 1} if running else None}

    monkeypatch.setattr(operations, "_own_conversation", owned)
    monkeypatch.setattr(operations, "_canonical", canonical)
    monkeypatch.setattr(chat_stream, "FOLLOW_FIRST_IDLE_SECONDS", 0.05)

    result = await operations.follow(
        context(app), {"conversation_id": "c", "from_time_us": 0}, None
    )

    assert result == {"status": "complete", "run_id": "r"}
    assert len(inbound) == 1
    assert len(reads) == 2
