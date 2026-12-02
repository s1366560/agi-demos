"""Exercise signed event contracts and the cancellable project source behind the Agent page."""

import asyncio
import json
from dataclasses import asdict
from pathlib import Path
from types import SimpleNamespace

import pytest
import wasmtime
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

from src.host.operations.agent_package.runtime import run_agent_command
from src.host.operations.business_guest.grant import issue_grant
from src.infrastructure.plugins.v2.project_notifications import notification_delivery
from src.infrastructure.plugins.v2.project_plugin_package import admit_package
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    ScopeBindingV2,
)

pytestmark = pytest.mark.unit
SCOPE = ScopeBindingV2(tenant_id="tenant", project_id="project")
DIALECT = "https://json-schema.org/draft/2020-12/schema"


def _signed_package(tmp_path, mode, *, subscribes=None, provider=None):
    from memstack_plugin_sdk.pack import build

    event = {
        "event": "agent.project.status",
        "mode": mode,
        "payload_schema": {
            "$schema": DIALECT,
            "type": "object",
            "required": ["type", "data"],
            "properties": {"type": {"const": "status_update"}, "data": {"type": "object"}},
        },
        "result_schema": {"$schema": DIALECT, "type": "null"},
    }
    document = {
        "schema": "memstack.plugin.contributions/2",
        "scope": {"kind": "shared"},
        "generation": 1,
        "config_schema": {"type": "object"},
        "events": {"emits": [event], "handles": []},
        "tools": [
            {
                "name": "read",
                "abi": "invoke",
                "permissions": ["tools.execute"],
                "input_schema": {"type": "object"},
                "output_schema": {"type": "object"},
            }
        ],
    }
    if subscribes is not None:
        document["commands"] = [
            {
                "id": "watch",
                "tool": "read",
                "kind": "guest" if provider else "tool",
                "scope": "project",
                "accepts_input": True,
                "subscribes": subscribes,
                "payload": {},
                "host_capabilities": [provider] if provider else [],
                "permissions": [provider] if provider else ["tools.execute"],
                "input_schema": {"type": "object"},
                "output_schema": {"type": "object"},
            }
        ]
    (tmp_path / "module.wasm").write_bytes(
        wasmtime.wat2wasm(
            '(module (memory (export "memory") 2) (func (export "invoke") (param i32) (result i32) i32.const 0))'
        )
    )
    (tmp_path / "contributions.json").write_text(json.dumps(document))
    spec = tmp_path / "package.json"
    spec.write_text(
        json.dumps(
            {
                "plugin_id": "qa.notifications",
                "version": "1.0.0",
                "target": "python",
                "tool_name": "read",
                "wasm": "module.wasm",
                "contribution": "contributions.json",
            }
        )
    )
    key = Ed25519PrivateKey.generate()
    public = (
        key.public_key()
        .public_bytes(serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo)
        .decode()
    )
    grants = frozenset({"tools.execute", provider} if provider else {"tools.execute"})
    return admit_package(build(spec, key), (public,), grants, SCOPE), event


@pytest.mark.parametrize("mode", ["serial", "bail", "waterfall"])
def test_unsupported_dispatch_modes_are_rejected_after_signing(tmp_path: Path, mode: str) -> None:
    with pytest.raises(OptionalBusinessError, match="unsupported project event mode"):
        _signed_package(tmp_path, mode)


async def test_host_checks_event_payload_and_assigns_authenticated_scope(tmp_path: Path) -> None:
    package, event = _signed_package(tmp_path, "emit")
    assert asdict(package.contribution.event_emits[0]) == event
    output = asyncio.Queue()
    deliver = notification_delivery(package, SCOPE, output.put)
    assert deliver is not None
    frame = {
        "type": "package.event",
        "event": event["event"],
        "project_id": "other",
        "payload": {"type": "status_update", "data": {}},
    }
    await deliver(frame)
    assert output.get_nowait() == {
        **frame,
        "tenant_id": SCOPE.tenant_id,
        "project_id": SCOPE.project_id,
        "release_digest": package.digest,
        "plugin_id": package.plugin_id,
    }
    with pytest.raises(OptionalBusinessError, match="undeclared"):
        await deliver({**frame, "event": "unlisted"})
    with pytest.raises(OptionalBusinessError, match="schema"):
        await deliver({**frame, "payload": {"type": "wrong"}})
    assert output.empty()


@pytest.mark.parametrize(
    ("name", "subscribe", "frame_type"),
    [
        ("agent.project.status", "subscribe_status", "status_update"),
        ("agent.project.lifecycle", "subscribe_lifecycle_state", "lifecycle_state_change"),
        ("agent.project.sandbox", "subscribe_sandbox", "sandbox_event"),
    ],
)
async def test_guest_subscribes_to_scoped_actor_source_and_cancels(name, subscribe, frame_type):
    disconnected = asyncio.Event()

    async def app(scope, receive, send):
        assert scope["path"] == "/api/v1/agent/ws"
        assert (await receive())["type"] == "websocket.connect"

        async def frame(**data):
            await send({"type": "websocket.send", "text": json.dumps(data)})

        await send({"type": "websocket.accept"})
        await frame(type="connected", data={"user_id": "user"})
        assert json.loads((await receive())["text"]) == {
            "type": subscribe,
            "tenant_id": "tenant",
            "project_id": "project",
        }
        await frame(type=frame_type, project_id="other", data={"value": "other project"})
        await frame(
            type=frame_type,
            project_id="project",
            tenant_id="foreign",
            data={"value": "other tenant"},
        )
        await frame(type=frame_type, project_id="project", data={"value": "current"})
        assert (await receive())["type"] == "websocket.disconnect"
        disconnected.set()

    application = SimpleNamespace(
        request=SimpleNamespace(app=app), user=SimpleNamespace(id="user"), scope=SCOPE
    )
    operation = "app.agent.chat.socket"
    grant = issue_grant(
        plugin_id="memstack-agent",
        command_id="chat-socket",
        release_digest="digest",
        operation=operation,
        approved_permissions=frozenset({operation}),
    )
    output = asyncio.Queue()
    task = asyncio.create_task(
        run_agent_command(
            application,
            operation,
            {"action": "subscribe_event", "event": name},
            output.put,
            grant=grant,
        )
    )
    try:
        first = await asyncio.wait_for(output.get(), 8)
        assert first == {
            "type": "package.event",
            "event": name,
            "payload": {"type": frame_type, "data": {"value": "current"}},
        }
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)
    assert disconnected.is_set()


@pytest.mark.parametrize(
    ("names", "reason"),
    [(["unregistered"], "invalid project event"), (["agent.project.status"], "cannot stream")],
)
def test_signed_subscription_requires_a_declared_event_and_streaming_executor(
    tmp_path, names, reason
):
    with pytest.raises(OptionalBusinessError, match=reason):
        _signed_package(tmp_path, "emit", subscribes=names)


async def test_forwarded_notification_retirement_preserves_status_and_error_code(monkeypatch):
    import httpx

    from src.host.operations import remote_application_commands
    from src.infrastructure.adapters.primary.web.routers.optional_business_http_v2 import (
        _stream_error,
    )

    def stream(request):
        return httpx.Response(
            200,
            text=json.dumps(
                {
                    "type": "error",
                    "code": "page_release_retired",
                    "status": 403,
                    "detail": "Package release retired",
                }
            ),
        )

    client_type = httpx.AsyncClient
    monkeypatch.setattr(
        remote_application_commands.httpx,
        "AsyncClient",
        lambda **options: client_type(transport=httpx.MockTransport(stream), **options),
    )
    ctx = SimpleNamespace(request=SimpleNamespace(headers={}), scope=SCOPE)
    with pytest.raises(OptionalBusinessError) as denied:
        await remote_application_commands.forward_command(
            "https://runtime.test",
            ctx,
            plugin="notes",
            digest="sha256:release",
            command="watch",
            payload={"action": "subscribe_event", "event": "notes.saved"},
            progress=asyncio.Queue().put,
        )
    assert _stream_error(denied.value) == {
        "type": "error",
        "code": "page_release_retired",
        "status": 403,
        "detail": "Package release retired",
    }


async def test_unavailable_event_provider_is_staged_but_rejected_at_activation(tmp_path: Path):
    from src.infrastructure.plugins.v2.project_package_execution import prepare_project_guest

    package, _ = _signed_package(
        tmp_path, "emit", subscribes=["agent.project.status"], provider="app.external.notifications"
    )
    assert package.contribution.commands[0].subscribes == ("agent.project.status",)
    with pytest.raises(OptionalBusinessError) as denied:
        await prepare_project_guest(package, SCOPE)
    assert denied.value.code == "provider_unavailable"
