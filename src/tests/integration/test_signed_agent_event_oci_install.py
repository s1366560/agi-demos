"""Activate real Agent OCI worker releases before running signed and OCI commands."""

import os
from pathlib import Path

import pytest
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from httpx import ASGITransport, AsyncClient

from plugins.business.agent.release import build_release
from src.host.packages.project_plugin_installation import ProjectPluginInstallationService
from src.host.transport.package_kernel import create_app as create_package_kernel
from src.infrastructure.adapters.secondary.persistence.models import UserTenant
from src.infrastructure.plugins.v2 import project_package_execution
from src.tests.integration.test_oci_mcp_worker_docker import disposable_worker_registry
from src.tests.integration.test_signed_agent_event_remote_http import (
    _COMMANDS,
    _LEGACY_PATH,
    _PROJECT,
    _application_client,
    _configure_database,
    _fixture_accounts,
    _select_release,
    isolated_postgres as _isolated_postgres,
)

isolated_postgres = _isolated_postgres
pytestmark = [
    pytest.mark.integration,
    pytest.mark.skipif(
        os.getenv("AGENT_EVENT_OCI_DOCKER_TESTS") != "1",
        reason="requires explicitly enabled disposable Agent OCI registry and PostgreSQL",
    ),
]
_ROOT = Path(__file__).resolve().parents[3]
_AGENT_ROOT = _ROOT / "plugins/business/agent"
_PLUGIN = "memstack-agent"


@pytest.fixture
def agent_worker_release():
    with disposable_worker_registry() as (publish, registry, _engine):
        # Build the checked-in Agent Dockerfile and push only to the disposable registry.
        image = publish(_AGENT_ROOT)
        assert image.startswith(registry.removeprefix("http://") + "/")
        assert "@sha256:" in image
        yield image, registry


async def _rollback(sessions, public_key):
    async with sessions() as db:
        installer = ProjectPluginInstallationService(db, _PROJECT, (public_key,), actor_id="owner")
        return await installer.mutate(_PLUGIN, "rollback")


async def test_real_agent_worker_install_remote_event_commands_and_rollback(
    isolated_postgres, agent_worker_release, monkeypatch
):
    dsn, sessions = isolated_postgres
    actors = await _fixture_accounts(sessions)
    image, registry = agent_worker_release
    monkeypatch.setattr(
        project_package_execution, "allowed_worker_registries", lambda: frozenset({registry})
    )
    key = Ed25519PrivateKey.generate()
    public = key.public_key().public_bytes(Encoding.PEM, PublicFormat.SubjectPublicKeyInfo).decode()
    # The sandbox worker must pass actual MCP initialize/tools-list during activation.
    first = await _select_release(sessions, public, build_release(image, "0.0.93", key))

    kernel = create_package_kernel()
    _configure_database(kernel, sessions)
    kernel.state.plugin_marketplace_trusted_public_keys_v2 = (public,)
    async with (
        _application_client(dsn, public) as app,
        AsyncClient(transport=ASGITransport(app=kernel), base_url="http://kernel.test") as client,
    ):
        kernel.state.package_application_runtime_origin = str(app.base_url).rstrip("/")
        scope = {"tenant_id": _PROJECT.tenant_id, "project_id": _PROJECT.project_id}
        headers = actors["owner"]

        async def call(command, digest, *, actor="owner"):
            return await client.post(
                _COMMANDS,
                headers=actors[actor],
                json={
                    **scope,
                    "command_id": command,
                    "expected_digest": digest,
                    "payload": {"conversation_id": "chat"},
                },
            )

        async def validate_skill(digest):
            return await client.post(
                _COMMANDS.removesuffix("/commands") + "/invoke",
                headers=headers,
                json={
                    **scope,
                    "tool_name": "validate_skill",
                    "expected_digest": digest,
                    "payload": {
                        "content": "---\nname: qa-check\ndescription: Validate a synthetic fixture.\n---\n\n# QA Check\n",
                    },
                },
            )

        status = await call("execution-status", first)
        assert status.status_code == 200, status.text
        assert status.json()["current_message_id"] == "reply-chat"
        validate = await validate_skill(first)
        assert validate.status_code == 200, validate.text
        assert validate.json()["skill_name"] == "qa-check"

        second = await _select_release(sessions, public, build_release(image, "0.0.94", key))
        assert first != second
        assert (await call("event-replay", first)).status_code == 409
        replay = await call("event-replay", second)
        assert replay.status_code == 200, replay.text
        assert [event["event_counter"] for event in replay.json()["events"]] == [0, 1]

        await _rollback(sessions, public)
        restored = await call("execution-status", first)
        assert restored.status_code == 200, restored.text
        assert restored.json() == status.json()
        assert (await call("execution-status", second)).status_code == 409

        # Existing conversation reads recognize tenant administration. Generic
        # package execution still requires an executor role on the project.
        async with sessions() as db:
            tenant_admin = await db.get(UserTenant, "tenant-viewer")
            assert tenant_admin is not None
            tenant_admin.role = "admin"
            await db.commit()
        allowed_legacy = await app.get(f"{_LEGACY_PATH}/execution-status", headers=actors["viewer"])
        assert allowed_legacy.status_code == 200, allowed_legacy.text
        assert allowed_legacy.json() == status.json()
        assert (await call("execution-status", first, actor="viewer")).status_code == 403
