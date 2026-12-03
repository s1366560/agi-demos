"""Real kernel-to-application TCP verification of signed Agent reads on private PostgreSQL."""

from __future__ import annotations

import asyncio
import json
import multiprocessing
import os
import secrets
import socket
from contextlib import asynccontextmanager
from dataclasses import replace
from pathlib import Path
from unittest.mock import AsyncMock, patch

import pytest
import pytest_asyncio
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from fastapi import FastAPI
from httpx import ASGITransport, AsyncClient, TransportError
from sqlalchemy import text
from sqlalchemy.engine import URL
from sqlalchemy.exc import DBAPIError
from sqlalchemy.ext.asyncio import async_sessionmaker, create_async_engine
from sqlalchemy.pool import NullPool

import docker
from plugins.business.agent.release import build_release
from src.host.packages.project_plugin_installation import ProjectPluginInstallationService
from src.host.transport.package_kernel import create_app as create_package_kernel
from src.infrastructure.adapters.primary.web.dependencies import create_api_key
from src.infrastructure.adapters.secondary.persistence.database import get_db, get_read_db
from src.infrastructure.adapters.secondary.persistence.models import (
    AgentExecutionEvent,
    Base,
    Conversation,
    Project,
    Tenant,
    User,
    UserProject,
    UserTenant,
)
from src.infrastructure.plugins.v2 import project_package_execution
from src.infrastructure.plugins.v2.signed_optional_business_v2 import ScopeBindingV2

pytestmark = [
    pytest.mark.integration,
    pytest.mark.skipif(
        os.getenv("AGENT_EVENT_REMOTE_POSTGRES_TESTS") != "1",
        reason="requires explicitly enabled disposable PostgreSQL and loopback child process",
    ),
]
_ROOT = Path(__file__).resolve().parents[3]
_COMMANDS = "/api/v1/platform-plugins/v2/optional-business/memstack-agent/commands"
_LEGACY_PATH = "/api/v1/agent/conversations/chat"
_PROJECT = ScopeBindingV2(tenant_id="tenant", project_id="project")
_EVENT_TOOLS = {"agent.event-replay", "agent.execution-status"}
_EVENT_COMMANDS = {"event-replay", "execution-status"}


@pytest_asyncio.fixture
async def isolated_postgres():
    daemon = docker.from_env(timeout=30)
    try:
        image = daemon.images.get("postgres:16-alpine")
        name = "qa_remote_events_" + secrets.token_hex(6)
        password = secrets.token_hex(16)
        # No imported data, reused port, volume or existing database URL.
        container = daemon.containers.run(
            image.id,
            detach=True,
            auto_remove=True,
            environment={"POSTGRES_PASSWORD": password, "POSTGRES_DB": name},
            ports={"5432/tcp": ("127.0.0.1", None)},
            tmpfs={"/var/lib/postgresql/data": ""},
        )
        try:
            container.reload()
            port = int(container.ports["5432/tcp"][0]["HostPort"])
            dsn = URL.create(
                "postgresql+asyncpg",
                username="postgres",
                password=password,
                host="127.0.0.1",
                port=port,
                database=name,
            )
            engine = create_async_engine(dsn, poolclass=NullPool)
            try:
                await _bootstrap_postgres(engine, name)
                yield dsn, async_sessionmaker(engine, expire_on_commit=False)
            finally:
                await engine.dispose()
        finally:
            container.stop(timeout=1)
    finally:
        daemon.close()


async def _bootstrap_postgres(engine, expected_database):
    tables = {
        Base.metadata.tables[name]
        for name in (
            "users",
            "tenants",
            "projects",
            "user_tenants",
            "user_projects",
            "roles",
            "user_roles",
            "api_keys",
            "user_sessions",
            "conversations",
            "agent_execution_events",
            "agent_run_authorities",
            "project_plugin_installations",
            "project_plugin_releases",
            "platform_plugin_packages",
        )
    }
    pending = list(tables)
    while pending:
        for fk in pending.pop().foreign_keys:
            if fk.column.table not in tables:
                tables.add(fk.column.table)
                pending.append(fk.column.table)
    for _ in range(120):
        try:
            async with engine.begin() as conn:
                assert await conn.scalar(text("select current_database()")) == expected_database
                await conn.run_sync(
                    lambda sync: Base.metadata.create_all(sync, tables=list(tables))
                )
            return
        except (OSError, DBAPIError) as error:
            diagnostic = error
            if not isinstance(error, OSError) and getattr(error.orig, "sqlstate", None) not in {
                "57P03",
                "08006",
                "08001",
            }:
                raise
            await asyncio.sleep(0.25)
    raise AssertionError("isolated PostgreSQL did not become ready") from diagnostic


def _configure_database(app, sessions):
    async def database():
        async with sessions() as db:
            yield db

    app.dependency_overrides[get_db] = database
    app.dependency_overrides[get_read_db] = database


def _serve_application(dsn, key: str, listener: socket.socket) -> None:
    """Run production package/public event handlers in a separate fixture application process."""
    import uvicorn

    from plugins.business.guest_runtime.bind_host import bind_host
    from src.host.transport.project_package_routes import project_package_router
    from src.infrastructure.adapters.primary.web.routers.agent.events import router as events_router
    from src.infrastructure.plugins.v2.boundary import PluginGenerationMiddlewareV2
    from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2
    from src.infrastructure.plugins.v2.runtime_host import PlatformPluginRuntimeHostV2

    engine = create_async_engine(dsn, poolclass=NullPool)
    host = PlatformPluginRuntimeHostV2(builtin_runtime_definitions_v2())

    def select_event_profile(document):
        names = {
            "runtime-generation-boundary",
            "builtin-redis-runtime",
            "builtin-agent-event-query-repository-provider",
            "builtin-agent-event-query",
        }
        entries = tuple(e for e in document.entries if e.entry_id in names)
        assert {e.entry_id for e in entries} == names
        return replace(document, entries=entries)

    @asynccontextmanager
    async def lifespan(_app):
        bind_host()
        published = await host.bootstrap(
            profile_path=_ROOT / "config/plugin-profiles/memstack-default.v2.yaml",
            manifest_paths=(_ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json",),
            generation=1,
            version=1,
            profile_projector=select_event_profile,
        )
        assert published.accepted, published.receipt.error_code
        try:
            yield
        finally:
            await host.close()
            await engine.dispose()

    app = FastAPI(lifespan=lifespan)
    app.state.plugin_marketplace_trusted_public_keys_v2 = (key,)
    _configure_database(app, async_sessionmaker(engine, expire_on_commit=False))
    app.add_middleware(PluginGenerationMiddlewareV2, host_provider=lambda _scope: host)
    app.include_router(project_package_router)
    app.include_router(events_router, prefix="/api/v1/agent")
    app.add_api_route("/health", lambda: {"pid": os.getpid()}, methods=["GET"])
    server = uvicorn.Server(uvicorn.Config(app, access_log=False, log_level="error"))
    asyncio.run(server.serve(sockets=[listener]))


@asynccontextmanager
async def _application_client(dsn, key):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(16)
        origin = f"http://127.0.0.1:{listener.getsockname()[1]}"
        process = multiprocessing.get_context("spawn").Process(
            target=_serve_application, args=(dsn, key, listener)
        )
        # The child resolves repository Settings during import. Pin those too, so
        # an unexpected dependency cannot target a configured/local user database.
        database_url = dsn.set(drivername="postgresql").render_as_string(hide_password=False)
        with patch.dict(
            os.environ,
            {
                "DATABASE_URL": database_url,
                "MEMSTACK_RELATIONAL_STORE": "postgres",
                "POSTGRES_READ_REPLICA_HOST": "",
            },
        ):
            process.start()
        try:
            async with AsyncClient(base_url=origin, trust_env=False, timeout=15) as client:
                async with asyncio.timeout(35):
                    while process.is_alive():
                        try:
                            response = await client.get("/health", timeout=0.5)
                        except TransportError:
                            await asyncio.sleep(0.15)
                            continue
                        if response.is_success:
                            assert response.json()["pid"] == process.pid != os.getpid()
                            break
                        await asyncio.sleep(0.15)
                    else:
                        pytest.fail("fixture application process exited during startup")
                yield client
        finally:
            if process.is_alive():
                process.terminate()
            process.join(10)
            if process.is_alive():
                process.kill()
                process.join(10)
            process.close()


async def _fixture_accounts(sessions):
    async with sessions() as db:
        db.add_all(
            [
                User(id=uid, email=f"{uid}@example.test", hashed_password="unused", is_active=True)
                for uid in ("owner", "viewer")
            ]
        )
        await db.flush()
        db.add(Tenant(id="tenant", name="QA", slug="qa", owner_id="owner"))
        await db.flush()
        db.add_all(
            [
                Project(id=pid, tenant_id="tenant", name=pid, owner_id="owner")
                for pid in ("project", "other-project")
            ]
        )
        await db.flush()
        db.add_all(
            [
                UserTenant(id=f"tenant-{uid}", user_id=uid, tenant_id="tenant", role="member")
                for uid in ("owner", "viewer")
            ]
        )
        db.add_all(
            [
                UserProject(id=f"project-{uid}", user_id=uid, project_id="project", role=role)
                for uid, role in (("owner", "owner"), ("viewer", "viewer"))
            ]
        )
        db.add_all(
            [
                Conversation(
                    id=identifier,
                    project_id=pid,
                    tenant_id="tenant",
                    user_id="owner",
                    title="Synthetic event fixture",
                    status="active",
                    agent_config={},
                    meta={},
                    message_count=0,
                )
                for identifier, pid in (("chat", "project"), ("foreign-chat", "other-project"))
            ]
        )
        await db.flush()
        db.add_all(
            [
                AgentExecutionEvent(
                    id=f"{cid}-{counter}",
                    conversation_id=cid,
                    message_id=f"reply-{cid}",
                    event_type="assistant_message",
                    event_data={"body": f"synthetic-{cid}-{counter}"},
                    event_time_us=100,
                    event_counter=counter,
                )
                for cid in ("chat", "foreign-chat")
                for counter in (0, 1)
            ]
        )
        keys = {}
        for uid in ("owner", "viewer"):
            secret, _ = await create_api_key(db, uid, "synthetic-remote-event-test", [])
            keys[uid] = {"Authorization": f"Bearer {secret}"}
        await db.commit()
    return keys


def _release_archives(monkeypatch, signer):
    from memstack_plugin_sdk import pack

    digest = "localhost:5000/test@sha256:" + "a" * 64
    stage = pack.stage_contribution

    def _legacy(stage_source, stage_root):
        stage(stage_source, stage_root)
        path = stage_root / "contributions.json"
        source = json.loads(path.read_text())
        source["commands"] = [row for row in source["commands"] if row["id"] not in _EVENT_COMMANDS]
        source["tools"] = [row for row in source["tools"] if row["name"] not in _EVENT_TOOLS]
        path.write_text(json.dumps(source))

    with monkeypatch.context() as patch:
        patch.setattr(pack, "stage_contribution", _legacy)
        prior = build_release(digest, "0.0.91", signer)
    return prior, build_release(digest, "0.0.92", signer)


async def _select_release(sessions, public_key, archive):
    async with sessions() as db:
        service = ProjectPluginInstallationService(db, _PROJECT, (public_key,), actor_id="owner")
        package = await service.inspect(archive)
        await service.record_selection(
            archive, package.approved_permissions, "owner", activate=True
        )
        return package.digest


async def test_signed_event_queries_across_processes_with_postgres(isolated_postgres, monkeypatch):
    dsn, sessions = isolated_postgres
    keys = await _fixture_accounts(sessions)
    signer = Ed25519PrivateKey.generate()
    public_key = (
        signer.public_key().public_bytes(Encoding.PEM, PublicFormat.SubjectPublicKeyInfo).decode()
    )
    before, current = _release_archives(monkeypatch, signer)
    # OCI negotiation is outside this fixture; signature admission, actual stdio,
    # both HTTP authorities, generation pinning and the PostgreSQL provider are real.
    monkeypatch.setattr(project_package_execution, "prepare_project_guest", AsyncMock())
    legacy_digest = await _select_release(sessions, public_key, before)
    kernel = create_package_kernel()
    _configure_database(kernel, sessions)
    kernel.state.plugin_marketplace_trusted_public_keys_v2 = (public_key,)
    async with (
        _application_client(dsn, public_key) as app,
        AsyncClient(transport=ASGITransport(app=kernel), base_url="http://kernel.test") as client,
    ):
        kernel.state.package_application_runtime_origin = str(app.base_url).rstrip("/")

        async def call(
            command, digest, *, conversation="chat", payload=None, actor="owner", through=client
        ):
            return await through.post(
                _COMMANDS,
                headers=keys[actor],
                json={
                    "tenant_id": _PROJECT.tenant_id,
                    "project_id": _PROJECT.project_id,
                    "command_id": command,
                    "expected_digest": digest,
                    "payload": {"conversation_id": conversation, **(payload or {})},
                },
            )

        old_reply = await call("execution-status", legacy_digest)
        assert old_reply.status_code == 403, old_reply.text
        legacy_route = await app.get(f"{_LEGACY_PATH}/execution-status", headers=keys["owner"])
        assert legacy_route.status_code == 200, legacy_route.text
        digest = await _select_release(sessions, public_key, current)
        assert (await call("execution-status", legacy_digest)).status_code == 409
        assert (await call("execution-status", legacy_digest, through=app)).status_code == 409
        status = await call("execution-status", digest)
        assert status.status_code == 200, status.text
        assert status.json() == legacy_route.json()
        replay = await call(
            "event-replay", digest, payload={"from_time_us": 100, "from_counter": 0}
        )
        assert replay.status_code == 200, replay.text
        http_replay = await app.get(
            f"{_LEGACY_PATH}/events?from_time_us=100&from_counter=0", headers=keys["owner"]
        )
        assert http_replay.status_code == 200, http_replay.text
        assert replay.json() == http_replay.json()
        assert [event["event_counter"] for event in replay.json()["events"]] == [1]
        assert (await call("event-replay", digest, conversation="foreign-chat")).status_code == 403
        assert (await call("event-replay", digest, actor="viewer")).status_code == 403

        async with sessions() as db:
            service = ProjectPluginInstallationService(
                db, _PROJECT, (public_key,), actor_id="owner"
            )
            await service.mutate("memstack-agent", "disable")
        assert not (await call("execution-status", digest)).is_success
        public_after_disable = await app.get(
            f"{_LEGACY_PATH}/execution-status", headers=keys["owner"]
        )
        assert public_after_disable.json() == legacy_route.json()
