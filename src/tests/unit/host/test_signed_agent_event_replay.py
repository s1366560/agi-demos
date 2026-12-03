"""Real signed Agent replay against the pinned SQL provider and application guest."""

import json
from contextlib import asynccontextmanager
from pathlib import Path
from unittest.mock import AsyncMock

import pytest
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from sqlalchemy import insert

from plugins.business.agent.release import build_release
from src.host.operations.agent_package import event_query
from src.host.operations.application_commands import PackageOperationContext
from src.host.packages.project_plugin_installation import ProjectPluginInstallationService
from src.infrastructure.adapters.secondary.persistence.models import (
    AgentExecutionEvent,
    AgentRunAuthorityModel,
)
from src.infrastructure.plugins.v2 import project_package_execution
from src.infrastructure.plugins.v2.boundary import pin_generation_v2
from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2
from src.infrastructure.plugins.v2.runtime_host import PlatformPluginRuntimeHostV2
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    ScopeBindingV2,
)
from src.tests.unit.host.test_signed_agent_execution_status import _conversation, _request

pytestmark = pytest.mark.unit
_ROOT = Path(__file__).resolve().parents[4]


async def _seed_timeline(db_session, user_id, scope, count):
    db_session.add_all(
        [
            _conversation("chat", user_id, scope.project_id, scope.tenant_id),
            _conversation("other-chat", user_id, scope.project_id, scope.tenant_id),
        ]
    )
    await db_session.flush()
    db_session.add(
        AgentRunAuthorityModel(
            id="run",
            tenant_id=scope.tenant_id,
            project_id=scope.project_id,
            conversation_id="chat",
            run_kind="chat",
            idempotency_key="key",
            message_id="message",
            request_message="synthetic",
            permission_profile="read_only",
            authorization_snapshot={},
            execution_target="local",
            execution_machine_id="machine",
            execution_environment_id="environment",
            local_root_label="worktree",
        )
    )
    rows = [
        {
            "id": f"event-{n}",
            "conversation_id": "chat",
            "message_id": "message",
            "event_type": "assistant_message",
            "event_data": {"body": "测试"},
            "event_time_us": n // 2 + 1,
            "event_counter": n % 2,
        }
        for n in range(count)
    ]
    await db_session.execute(
        insert(AgentExecutionEvent),
        [*rows, {**rows[0], "id": "other-event", "conversation_id": "other-chat"}],
    )
    await db_session.commit()
    return rows


@asynccontextmanager
async def _open_signed_agent(db_session, test_user, scope, monkeypatch, *, redis_factory=None):
    # This command's executor is the application guest. No OCI tool negotiation is
    # needed for this unit fixture; the real standalone worker is verified separately.
    monkeypatch.setattr(project_package_execution, "prepare_project_guest", AsyncMock())
    signing_key = Ed25519PrivateKey.generate()
    public = (
        signing_key.public_key()
        .public_bytes(Encoding.PEM, PublicFormat.SubjectPublicKeyInfo)
        .decode()
    )
    version = json.loads((_ROOT / "plugins/business/agent/package.json").read_bytes())["version"]
    archive = build_release("localhost:5000/test@sha256:" + "a" * 64, version, signing_key)
    service = ProjectPluginInstallationService(db_session, scope, (public,), actor_id=test_user.id)
    inspected = await service.inspect(archive)
    await service.record_selection(
        archive, inspected.approved_permissions, test_user.id, activate=True
    )
    context = PackageOperationContext(_request(), db_session, test_user, scope)

    async def run(command, **params):
        return await service.call_active(
            "memstack-agent",
            lambda pkg: project_package_execution.dispatch_project_command(
                pkg,
                scope,
                command,
                {"conversation_id": "chat", **params},
                application=context,
            ),
            application_command=command,
            expected_digest=inspected.digest,
        )

    host = PlatformPluginRuntimeHostV2(
        builtin_runtime_definitions_v2(redis_runtime_factory=redis_factory)
    )
    await host.bootstrap(
        profile_path=_ROOT / "config/plugin-profiles/memstack-default.v2.yaml",
        manifest_paths=(_ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json",),
        generation=999,
        version=999,
    )
    try:
        async with pin_generation_v2(host):
            yield run
    finally:
        await host.close()


async def test_signed_replay_scopes_and_pages_a_real_pinned_sql_timeline(
    db_session, test_user, test_project_db, monkeypatch
):
    scope = ScopeBindingV2(project_id=test_project_db.id, tenant_id=test_project_db.tenant_id)
    count = 10000
    rows = await _seed_timeline(db_session, test_user.id, scope, count)

    async with _open_signed_agent(db_session, test_user, scope, monkeypatch) as run:
        all_rows = await run("event-replay", limit=count)
        assert len(all_rows["events"]) == count
        assert all_rows["has_more"]
        assert [
            (event["event_time_us"], event["event_counter"]) for event in all_rows["events"]
        ] == [(r["event_time_us"], r["event_counter"]) for r in rows]
        first = all_rows["events"][0]
        assert first["message_id"] == "message"
        assert first["execution_target"] == "local"
        assert first["execution_machine_id"] == "machine"
        assert first["execution_environment_id"] == "environment"
        assert first["local_root_label"] == "worktree"
        assert await run("event-replay", from_time_us=5000, from_counter=1) == {
            "events": [],
            "has_more": False,
        }

        one_event_bytes = len(json.dumps(first, separators=(",", ":"))) + 1
        with monkeypatch.context() as small_page:
            small_page.setattr(event_query, "REPLAY_EVENT_BYTES_MAX", one_event_bytes)
            assert await run("event-replay", limit=2) == {
                "events": [first],
                "has_more": True,
            }
            second = await run("event-replay", from_time_us=1, from_counter=0)
            assert second["events"] == [all_rows["events"][1]]
            assert second["has_more"]
            small_page.setattr(event_query, "REPLAY_EVENT_BYTES_MAX", one_event_bytes - 1)
            with pytest.raises(OptionalBusinessError) as error:
                await run("event-replay")
            assert error.value.code == "output_too_large"

        status = await run("execution-status", include_recovery=True, from_time_us=4999)
        assert status["last_event_time_us"] == 5000
        assert status["last_event_counter"] == 1
        assert status["recovery"]["recovery_source"] == "database"
        assert status["recovery"]["can_recover"] is True
