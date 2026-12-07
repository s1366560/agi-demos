"""Run-scoped handoff denies stale requests and rechecks live package authority."""

import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest
from pydantic import ValidationError

from src.infrastructure.adapters.secondary.persistence.models import (
    AgentRunAuthorityModel,
    Conversation,
    User,
)
from src.infrastructure.adapters.secondary.persistence.project_plugin_installation import (
    AgentRunPackageSelection,
)
from src.infrastructure.agent.actor import host_signed_loop
from src.infrastructure.agent.actor.host_signed_loop import HostSignedLoopRun
from src.infrastructure.agent.actor.signed_loop_relay import (
    SignedLoopActorMixin,
    SignedLoopCall,
    SignedLoopReply,
    bind_signed_loop_relay,
    current_signed_loop_relay,
)
from src.infrastructure.agent.actor.types import ProjectChatRequest
from src.infrastructure.plugins.v2.runtime import OperationContextV2, RuntimeV2Error

pytestmark = pytest.mark.unit
DIGEST = "sha256:" + "1" * 64
CALL = SignedLoopCall(digest=DIGEST, phase="start", outcome="continue", steps=0)
CAPABILITY = "a" * 64


def test_only_structural_loop_input_and_output_are_admitted() -> None:
    for extra in ({"tool": "write_file"}, {"project_id": "other"}, {"image": "other"}):
        with pytest.raises(ValidationError):
            SignedLoopCall.model_validate({**CALL.model_dump(), **extra})
    with pytest.raises(ValidationError):
        SignedLoopCall.model_validate({**CALL.model_dump(), "steps": True})
    with pytest.raises(ValidationError):
        SignedLoopReply.model_validate({"action": "launch"})


def test_actor_mailbox_matches_run_capability_and_sequence() -> None:
    async def probe() -> None:
        actor = SignedLoopActorMixin()
        request = ProjectChatRequest(
            "chat", "msg", "", "user", host_signed_loop_capability=CAPABILITY
        )
        assert not actor.register_signed_loop(request, busy=False)
        assert actor.register_signed_loop(request, busy=True)
        mailbox = actor._signed_loop_mailboxes["msg"]
        assert await actor.take_host_signed_loop("elsewhere", CAPABILITY) == {"active": False}
        assert await actor.take_host_signed_loop("msg", "b" * 64) == {"active": False}
        operation = Mock(spec=OperationContextV2)
        inherited_child_operation = Mock(spec=OperationContextV2)
        async with bind_signed_loop_relay("msg", operation, mailbox):
            assert current_signed_loop_relay("elsewhere", operation) is None
            assert current_signed_loop_relay("msg", operation) is mailbox

            async def child_cannot_borrow() -> None:
                assert current_signed_loop_relay("msg", inherited_child_operation) is None

            await asyncio.create_task(child_cannot_borrow())
            pending = asyncio.create_task(mailbox.invoke(CALL))
            delivery = await actor.take_host_signed_loop("msg", CAPABILITY)
            sequence = delivery["delivery"]["sequence"]
            assert not await actor.reply_host_signed_loop(
                "msg", CAPABILITY, sequence + 1, {"action": "step"}
            )
            assert await actor.reply_host_signed_loop(
                "msg", CAPABILITY, sequence, {"action": "step"}
            )
            assert not await actor.reply_host_signed_loop(
                "msg", CAPABILITY, sequence, {"action": "step"}
            )
            assert await pending == "step"
            pending = asyncio.create_task(mailbox.invoke(CALL))
            assert (await actor.take_host_signed_loop("msg", CAPABILITY))["delivery"]
            actor.close_signed_loop("msg")
            with pytest.raises(RuntimeV2Error, match="unavailable"):
                await pending
        assert current_signed_loop_relay("msg", operation) is None

    asyncio.run(probe())


@pytest.fixture
def authority(monkeypatch: pytest.MonkeyPatch):
    rows = {
        AgentRunAuthorityModel: SimpleNamespace(
            tenant_id="tenant",
            project_id="project",
            conversation_id="chat",
            message_id="msg",
            run_kind="chat",
            execution_target="cloud",
            status="running",
            revision=3,
            authorization_snapshot={"source": "chat_admission"},
        ),
        Conversation: SimpleNamespace(tenant_id="tenant", project_id="project", user_id="user"),
        User: SimpleNamespace(id="user"),
        AgentRunPackageSelection: SimpleNamespace(
            releases=[
                {
                    "tenant_id": "tenant",
                    "project_id": "project",
                    "plugin_id": "agent",
                    "version": "1",
                    "digest": DIGEST,
                    "authorization_epoch": 2,
                    "drives_agent_loop": True,
                }
            ]
        ),
    }
    db = SimpleNamespace(get=AsyncMock(side_effect=lambda model, *_a, **_kw: rows[model]))
    may_execute = AsyncMock(return_value=True)
    monkeypatch.setattr(host_signed_loop, "project_package_actor_can_execute", may_execute)
    permissions = frozenset({"agent.loop.drive", "tools.execute"})
    package = SimpleNamespace(
        worker=object(),
        approved_permissions=permissions,
        services=SimpleNamespace(requires=[]),
        contribution=SimpleNamespace(
            storage=None, tools=[SimpleNamespace(name="react_loop", permissions=permissions)]
        ),
    )
    service = SimpleNamespace(
        pinned_package=AsyncMock(return_value=package),
        invoke_pinned_tool=AsyncMock(return_value={"action": "step"}),
    )
    monkeypatch.setattr(
        host_signed_loop, "ProjectPluginInstallationService", lambda *_a, **_kw: service
    )
    return (
        HostSignedLoopRun("tenant", "project", "chat", "user", "run", "msg"),
        db,
        rows,
        service,
        may_execute,
    )


def test_host_only_invokes_the_pinned_signed_loop(authority) -> None:
    lease, db, _, service, _ = authority
    assert asyncio.run(lease.execute(db, ("trusted",), CALL)) == SignedLoopReply(action="step")
    pin, tool, args = service.invoke_pinned_tool.await_args.args
    assert (pin.digest, tool, args) == (
        DIGEST,
        "react_loop",
        {"phase": "start", "outcome": "continue", "steps": 0},
    )
    assert service.pinned_package.await_count == 2


@pytest.mark.parametrize("mutation", ["project", "closed", "cancelled", "unapproved", "digest"])
def test_host_denials_have_no_execution(authority, mutation: str) -> None:
    lease, db, rows, service, may_execute = authority
    match mutation:
        case "project":
            rows[AgentRunAuthorityModel].project_id = "another"
        case "closed":
            rows[AgentRunAuthorityModel].status = "completed"
        case "cancelled":
            rows[AgentRunAuthorityModel].authorization_snapshot["cancellation_receipt"] = True
        case "unapproved":
            may_execute.return_value = False
        case "digest":
            rows[AgentRunPackageSelection].releases[0]["digest"] = "sha256:" + "2" * 64
    with pytest.raises(RuntimeV2Error, match="unavailable"):
        asyncio.run(lease.execute(db, (), CALL))
    service.invoke_pinned_tool.assert_not_awaited()


def test_host_drops_late_result_after_run_cancellation(authority) -> None:
    lease, db, rows, service, _ = authority

    async def finish(*_args, **_kwargs):
        rows[AgentRunAuthorityModel].authorization_snapshot["cancellation_receipt"] = True
        return {"action": "step"}

    service.invoke_pinned_tool.side_effect = finish
    with pytest.raises(RuntimeV2Error, match="unavailable"):
        asyncio.run(lease.execute(db, (), CALL))
