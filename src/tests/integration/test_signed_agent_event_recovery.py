"""Exercise live recovery through the signed Agent guest and a private Redis server."""

import asyncio
import os

import pytest
import pytest_asyncio
from redis.asyncio import Redis
from redis.exceptions import ConnectionError as RedisConnectionError

import docker
from src.infrastructure.plugins.v2.signed_optional_business_v2 import ScopeBindingV2
from src.tests.unit.host.test_signed_agent_event_replay import _open_signed_agent, _seed_timeline

pytestmark = [
    pytest.mark.integration,
    pytest.mark.skipif(
        os.getenv("AGENT_EVENT_REDIS_DOCKER_TESTS") != "1",
        reason="requires explicitly enabled disposable Docker Redis",
    ),
]


@pytest_asyncio.fixture
async def isolated_redis_url():
    engine = docker.from_env(timeout=30)
    try:
        # Use only a local image. No existing container, data volume, port, or URL is reused.
        image = engine.images.get("redis:7-alpine")
        container = engine.containers.run(
            image.id,
            ["redis-server", "--save", "", "--appendonly", "no"],
            detach=True,
            auto_remove=True,
            ports={"6379/tcp": ("127.0.0.1", None)},
            tmpfs={"/data": ""},
        )
        try:
            container.reload()
            host_port = container.ports["6379/tcp"][0]["HostPort"]
            url = f"redis://127.0.0.1:{host_port}/0"
            async with Redis.from_url(url) as client:
                for _ in range(50):
                    try:
                        if await client.ping():
                            break
                    except RedisConnectionError:
                        pass
                    await asyncio.sleep(0.1)
                else:
                    pytest.fail("disposable Redis did not become ready")
            yield url
        finally:
            container.stop(timeout=1)
    finally:
        engine.close()


async def test_signed_status_prefers_live_stream_and_recovers_after_stream_removal(
    isolated_redis_url, db_session, test_user, test_project_db, monkeypatch
):
    scope = ScopeBindingV2(project_id=test_project_db.id, tenant_id=test_project_db.tenant_id)
    await _seed_timeline(db_session, test_user.id, scope, 2)
    async with (
        Redis.from_url(isolated_redis_url) as seed,
        _open_signed_agent(
            db_session,
            test_user,
            scope,
            monkeypatch,
            redis_factory=lambda: Redis.from_url(isolated_redis_url),
        ) as run,
    ):
        await seed.set("agent:running:chat", "live-message")
        await seed.xadd("agent:events:chat", {"event_time_us": "5"})
        live = await run("execution-status", include_recovery=True, from_time_us=1)
        assert live["is_running"]
        assert live["current_message_id"] == "live-message"
        assert live["recovery"]["recovery_source"] == "stream"
        assert live["recovery"]["can_recover"]
        assert live["recovery"]["stream_exists"]

        await seed.delete("agent:running:chat", "agent:events:chat")
        persisted = await run("execution-status", include_recovery=True, from_time_us=0)
        assert not persisted["is_running"]
        assert persisted["current_message_id"] == "message"
        assert persisted["recovery"]["recovery_source"] == "database"
        assert persisted["recovery"]["can_recover"]
        assert not persisted["recovery"]["stream_exists"]
