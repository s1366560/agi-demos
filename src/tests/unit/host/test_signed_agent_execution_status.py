"""Exercise the signed Agent status read with a real guest process and scoped DB."""

import json
from contextlib import asynccontextmanager
from pathlib import Path
from unittest.mock import AsyncMock

import pytest
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from fastapi import FastAPI, Request

from plugins.business.agent.release import build_release
from src.host.operations.agent_package import event_query
from src.host.operations.agent_package.bridge import HostBridge
from src.host.operations.agent_package.runtime import _serve
from src.host.operations.application_commands import PackageOperationContext
from src.host.operations.business_guest.grant import issue_grant, snapshot_witness
from src.host.packages.project_plugin_installation import ProjectPluginInstallationService
from src.infrastructure.adapters.secondary.persistence.models import (
    Conversation,
    Project,
    UserTenant,
)
from src.infrastructure.plugins.v2 import project_package_execution
from src.infrastructure.plugins.v2.agent_event_query_contract import (
    AgentEventExecutionStatusV2,
    AgentEventRecoveryStateV2,
)
from src.infrastructure.plugins.v2.bundle_archive import BundleArchiveV2Error
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    ScopeBindingV2,
)

pytestmark = pytest.mark.unit
_PLUGIN = "memstack-agent"
_COMMAND = "execution-status"
_OPERATION = "app.agent.execution_status.read"
_ROOT = Path(__file__).resolve().parents[4]


def _request():
    return Request(
        {"type": "http", "method": "POST", "path": "/commands", "app": FastAPI(), "headers": []}
    )


@pytest.fixture
def status_query(monkeypatch):
    query = AsyncMock()
    query.get_execution_status.return_value = AgentEventExecutionStatusV2(
        is_running=True,
        last_event_time_us=42,
        last_event_counter=2,
        current_message_id="message-a",
        recovery=AgentEventRecoveryStateV2(can_recover=True, recovery_source="database"),
    )

    @asynccontextmanager
    async def open_authority(*_args):
        yield type("Authority", (), {"service": query})()

    monkeypatch.setattr(event_query, "open_agent_event_query_authority_v2", open_authority)
    return query.get_execution_status


def _conversation(conversation_id, user_id, project_id, tenant_id):
    return Conversation(
        id=conversation_id,
        user_id=user_id,
        tenant_id=tenant_id,
        project_id=project_id,
        title="Synthetic conversation",
        status="active",
        agent_config={},
        meta={},
        message_count=0,
    )


async def test_signed_status_command_installs_dispatches_and_checks_acl(
    monkeypatch, db_session, test_user, another_user, test_project_db, status_query
):
    # OCI worker negotiation is separate; this tests real signature admission, release
    # pinning, the app guest process, ACL, and callback with an isolated query service.
    monkeypatch.setattr(project_package_execution, "prepare_project_guest", AsyncMock())
    project = test_project_db
    foreign_project = Project(
        id="other-project", name="Other", tenant_id=project.tenant_id, owner_id=test_user.id
    )
    db_session.add(foreign_project)
    await db_session.flush()
    db_session.add_all(
        [
            _conversation("chat", test_user.id, project.id, project.tenant_id),
            _conversation("foreign-chat", test_user.id, foreign_project.id, project.tenant_id),
            UserTenant(
                id="other-member",
                user_id=another_user.id,
                tenant_id=project.tenant_id,
                role="member",
            ),
        ]
    )
    await db_session.commit()
    scope = ScopeBindingV2(project_id=project.id, tenant_id=project.tenant_id)
    signing_key = Ed25519PrivateKey.generate()
    public_key = (
        signing_key.public_key()
        .public_bytes(Encoding.PEM, PublicFormat.SubjectPublicKeyInfo)
        .decode()
    )
    version = json.loads((_ROOT / "plugins/business/agent/package.json").read_bytes())["version"]
    archive = build_release("localhost:5000/test@sha256:" + "a" * 64, version, signing_key)
    installer = ProjectPluginInstallationService(
        db_session, scope, (public_key,), actor_id=test_user.id
    )
    release = await installer.inspect(archive)
    await installer.record_selection(
        archive, release.approved_permissions, test_user.id, activate=True
    )
    assert _OPERATION in release.approved_permissions
    with pytest.raises(BundleArchiveV2Error, match="no matching trusted signing key"):
        await ProjectPluginInstallationService(db_session, scope, ()).inspect(archive)

    async def run(user, payload):
        ctx = PackageOperationContext(_request(), db_session, user, scope)
        return await installer.call_active(
            _PLUGIN,
            lambda pkg: project_package_execution.dispatch_project_command(
                pkg, scope, _COMMAND, payload, application=ctx
            ),
            application_command=_COMMAND,
            expected_digest=release.digest,
        )

    expected = {
        "conversation_id": "chat",
        "is_running": True,
        "last_event_time_us": 42,
        "last_event_counter": 2,
        "current_message_id": "message-a",
        "recovery": {
            "can_recover": True,
            "stream_exists": False,
            "recovery_source": "database",
            "missed_events_count": 0,
        },
    }
    payload = {"conversation_id": "chat", "include_recovery": True, "from_time_us": 10}
    assert await run(test_user, payload) == expected
    status_query.assert_awaited_once_with(
        conversation_id="chat", include_recovery=True, from_time_us=10
    )
    status_query.reset_mock()

    for user, conversation_id in [
        (test_user, "foreign-chat"),
        (test_user, "missing-chat"),
        (another_user, "chat"),
    ]:
        with pytest.raises(OptionalBusinessError) as error:
            await run(user, {**payload, "conversation_id": conversation_id})
        assert error.value.code == "forbidden"
    status_query.assert_not_awaited()

    membership = await db_session.get(UserTenant, "other-member")
    assert membership is not None
    membership.role = "admin"
    await db_session.commit()
    assert await run(another_user, payload) == expected
    membership.role = "member"
    await db_session.commit()
    status_query.reset_mock()
    with pytest.raises(OptionalBusinessError, match="event query is not available"):
        await run(another_user, payload)
    status_query.assert_not_awaited()


@pytest.mark.parametrize(
    "method,command,operation",
    [
        ("execution_status", _COMMAND, _OPERATION),
        ("event_replay", "event-replay", "app.agent.event_replay.read"),
    ],
)
async def test_event_rpc_uses_admitted_input_and_rechecks_grant(
    monkeypatch, method, command, operation
):
    read = AsyncMock(return_value={"conversation_id": "admitted"})
    monkeypatch.setattr(event_query, f"read_{method}", read)
    grant = issue_grant(
        plugin_id=_PLUGIN,
        release_digest="sha256:" + "a" * 64,
        command_id=command,
        operation=operation,
        approved_permissions=frozenset({operation}),
    )
    assert grant.allowed_data == {f"agent.{command}"}
    assert not grant.allowed_http_routes
    assert not grant.allowed_writes

    from types import SimpleNamespace

    ctx = SimpleNamespace(
        user=SimpleNamespace(id="user"),
        scope=ScopeBindingV2(project_id="project", tenant_id="tenant"),
    )
    args = {"event_query_input": {"conversation_id": "admitted"}}
    frame = {"method": method, "params": {"conversation_id": "other"}}
    admitted = HostBridge(ctx, grant, snapshot_witness(grant), **args)
    assert await _serve(admitted, frame, None) == ({"conversation_id": "admitted"}, None, None)
    read.assert_awaited_once_with(ctx, {"conversation_id": "admitted"})

    read.reset_mock()
    stale = HostBridge(
        ctx, grant, SimpleNamespace(current=AsyncMock(return_value=("retired", []))), **args
    )
    assert (await _serve(stale, frame, None))[1] == "forbidden"
    other = issue_grant(
        plugin_id=_PLUGIN,
        release_digest=grant.release_digest,
        command_id="chat-list",
        operation="app.agent.list",
        approved_permissions=frozenset({"app.agent.list"}),
    )
    ungranted = HostBridge(ctx, other, snapshot_witness(other), **args)
    assert (await _serve(ungranted, frame, None))[1] == "forbidden"
    read.assert_not_awaited()
