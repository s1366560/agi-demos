"""Signed page ports bind routes to the admitted tenant and project."""

from typing import Any

import pytest
from pydantic import ValidationError

from plugins.business.agent.backend import page_ports
from plugins.business.agent.guest.binding import CommandError, bind, reset
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

pytestmark = pytest.mark.unit


class _Port:
    def __init__(self) -> None:
        self.tenant_id = "tenant"
        self.project_id = "project"
        self.calls: list[tuple[Any, ...]] = []

    async def http(
        self,
        method: str,
        path: str,
        *,
        project_route: bool = False,
        body: dict[str, Any] | None = None,
        query: dict[str, Any] | None = None,
        absolute: bool = False,
    ) -> dict[str, Any]:
        self.calls.append((method, path, project_route, absolute, body, query))
        if path == "sandbox" and method == "GET":
            raise OptionalBusinessError("page_not_found", "missing")
        return {"ok": True, "tasks": [], "mode": "plan", "definitions": []}

    async def own(self, conversation_id: str) -> None:
        if conversation_id != "owned":
            raise CommandError("forbidden", "conversation unavailable for this project")

    async def http_bytes(self, path: str, query: dict[str, Any] | None = None) -> dict[str, Any]:
        self.calls.append(("BYTES", path, query))
        return {"content_type": "text/plain", "content_base64": "aGVsbG8="}

    async def follow(self, request: dict[str, Any], progress: object) -> dict[str, Any]:
        del progress
        self.calls.append(("follow", request))
        return {"status": "idle"}

    async def stream(self, message: dict[str, Any], progress: object) -> dict[str, Any]:
        del progress
        self.calls.append(("stream", message))
        return {"status": "complete"}

    async def actor(self, action: str) -> str:
        self.calls.append(("actor", action))
        return action


def _ctx() -> object:
    return object()


async def test_plan_read_uses_the_owned_conversation_only() -> None:
    port = _Port()
    token = bind(port)  # type: ignore[arg-type]
    try:
        result = await page_ports.read_plan(
            _ctx(),
            {"conversation_id": "owned", "view": "tasks"},
            None,  # type: ignore[arg-type]
        )
        assert result["tasks"] == []
        assert port.calls[0][1] == "plan/tasks/owned"
        with pytest.raises(CommandError, match="conversation unavailable"):
            await page_ports.read_plan(
                _ctx(),
                {"conversation_id": "other", "view": "mode"},
                None,  # type: ignore[arg-type]
            )
        with pytest.raises(ValidationError):
            await page_ports.read_plan(
                _ctx(),  # type: ignore[arg-type]
                {"conversation_id": "owned", "view": "tasks", "project_id": "other"},
                None,
            )
    finally:
        reset(token)


async def test_sandbox_bytes_ignore_a_caller_project_and_cap_the_download() -> None:
    port = _Port()
    token = bind(port)  # type: ignore[arg-type]
    try:
        with pytest.raises(ValidationError):
            await page_ports.sandbox_bytes(
                _ctx(),  # type: ignore[arg-type]
                {"action": "read", "path": "/workspace/notes.txt", "project_id": "other"},
                None,
            )
        await page_ports.sandbox_bytes(
            _ctx(),  # type: ignore[arg-type]
            {"action": "read", "path": "/workspace/notes.txt"},
            None,
        )
        method, path, project_route, absolute, _body, query = port.calls[-1]
        assert (method, path, project_route, absolute) == (
            "GET",
            "sandbox/files/content",
            True,
            False,
        )
        assert "project" not in path
        assert query["path"] == "/workspace/notes.txt"
        assert "project_id" not in query
        missing = await page_ports.sandbox_bytes(_ctx(), {"action": "status"}, None)  # type: ignore[arg-type]
        assert missing == {"sandbox": None}
        downloaded = await page_ports.sandbox_bytes(
            _ctx(),  # type: ignore[arg-type]
            {"action": "download", "path": "/workspace/notes.txt"},
            None,
        )
        assert downloaded["content_base64"] == "aGVsbG8="
        assert port.calls[-1][1] == "/api/v1/projects/project/sandbox/files/download"
    finally:
        reset(token)


async def test_subagent_control_uses_the_admitted_tenant() -> None:
    port = _Port()
    token = bind(port)  # type: ignore[arg-type]
    try:
        await page_ports.control_subagent(
            _ctx(),  # type: ignore[arg-type]
            {"action": "list", "query": {"tenant_id": "other", "limit": 10}},
            None,
        )
        _method, path, _project_route, absolute, _body, query = port.calls[-1]
        assert absolute is True
        assert path == "/api/v1/subagents/"
        assert query["tenant_id"] == "tenant"
        assert "project_id" not in query
        with pytest.raises(CommandError, match="conversation unavailable"):
            await page_ports.control_subagent(
                _ctx(),  # type: ignore[arg-type]
                {
                    "action": "kill_run",
                    "conversation_id": "other",
                    "run_id": "run",
                    "expected_control_revision": 1,
                    "idempotency_key": "once",
                },
                None,
            )
    finally:
        reset(token)


async def test_chat_socket_send_drops_a_foreign_project_id() -> None:
    port = _Port()
    token = bind(port)  # type: ignore[arg-type]
    try:
        await page_ports.chat_socket(
            _ctx(),  # type: ignore[arg-type]
            {
                "action": "send",
                "frame": {
                    "type": "send_message",
                    "conversation_id": "owned",
                    "message": "hello",
                    "project_id": "other",
                    "message_id": "m1",
                },
            },
            None,
        )
        kind, message = port.calls[-1]
        assert kind == "stream"
        assert message["conversation_id"] == "owned"
        assert message["message"] == "hello"
        assert "project_id" not in message
        with pytest.raises(CommandError, match="unsupported chat read"):
            await page_ports.chat_socket(
                _ctx(),  # type: ignore[arg-type]
                {"action": "read", "op": "admin", "conversation_id": "owned"},
                None,
            )
    finally:
        reset(token)
