"""Signed directory polling uses versioned views with current membership and publisher trust."""

import asyncio
from unittest.mock import patch

import pytest

from src.host.packages import catalog_directory, project_plugin_installation
from src.host.packages.project_installation_view import ReleaseMetadata
from src.tests.unit.routers.test_optional_business_http_v2 import http, publisher

__all__ = ["http", "publisher"]
pytestmark = pytest.mark.unit

BASE = "/api/v1/platform-plugins/v2/optional-business"
SCOPE = {"tenant_id": "t", "project_id": "p"}


async def test_three_windows_reuse_verified_directory(http, publisher) -> None:
    client, keys = http
    owner = {"Authorization": f"Bearer {keys['owner']}"}
    viewer = {"Authorization": f"Bearer {keys['viewer']}"}
    for plugin in ("demo.first", "demo.second"):
        body, _ = publisher[1](plugin_id=plugin)
        assert (await client.post(BASE + "/install", headers=owner, json=body)).is_success
        assert (await client.post(BASE + f"/{plugin}/enable", headers=owner, json=SCOPE)).is_success

    with patch.object(
        project_plugin_installation,
        "admit_package",
        wraps=project_plugin_installation.admit_package,
    ) as verify:
        responses = []
        for _window in range(3):
            responses.append((await client.get(BASE + "/", params=SCOPE, headers=owner)).json())
        assert verify.call_count == 2
        revision = responses[0]["revision"]
        assert all(r == responses[0] for r in responses)
        assert len(responses[0]["items"]) == 2
        conditional = {**SCOPE, "known_revision": revision}
        with patch.object(
            catalog_directory, "installation_metadata_view", autospec=True
        ) as project:
            repeat = await client.get(BASE + "/", params=conditional, headers=owner)
            project.assert_not_called()
        assert repeat.json() == {"principal_id": "owner", "revision": revision, "unchanged": True}
        assert verify.call_count == 2
        second_user = (await client.get(BASE + "/", params=conditional, headers=viewer)).json()
        assert second_user["principal_id"] == "viewer"
        assert second_user["revision"] != revision
        assert len(second_user["items"]) == 2
        await client.post(BASE + "/demo.first/disable", json=SCOPE, headers=owner)
        updated = (await client.get(BASE + "/", params=conditional, headers=owner)).json()
        assert updated["revision"] != revision
        assert [p["status"] for p in updated["items"]] == ["disabled", "enabled"]


async def test_withdrawn_publisher_key_invalidates_cached_metadata_and_command(http, publisher):
    client, keys = http
    owner = {"Authorization": f"Bearer {keys['owner']}"}
    body, digest = publisher[1]()
    assert (await client.post(BASE + "/install", headers=owner, json=body)).is_success
    assert (await client.post(BASE + "/sample.notes/enable", headers=owner, json=SCOPE)).is_success
    full = (await client.get(BASE + "/", params=SCOPE, headers=owner)).json()
    client._transport.app.state.plugin_marketplace_trusted_public_keys_v2 = ()
    current = (
        await client.get(
            BASE + "/", params={**SCOPE, "known_revision": full["revision"]}, headers=owner
        )
    ).json()
    assert current["revision"] != full["revision"]
    assert current["items"][0]["actual_digest"] is None
    invocation = await client.post(
        BASE + "/sample.notes/commands",
        headers=owner,
        json={**SCOPE, "command_id": "ping", "expected_digest": digest},
    )
    assert invocation.status_code in (400, 403)


async def test_concurrent_readers_share_one_successful_admission_after_cancellation():
    cache = catalog_directory.DirectoryCache()
    entered = asyncio.Event()
    resume = asyncio.Event()
    attempts = 0
    result = ReleaseMetadata(kind="business", targets=("web",), renderer={}, commands=[])

    async def admit() -> ReleaseMetadata:
        nonlocal attempts
        attempts += 1
        entered.set()
        await resume.wait()
        return result

    interrupted = asyncio.create_task(cache.get("release", admit))
    await entered.wait()
    readers = [asyncio.create_task(cache.get("release", admit)) for _ in range(3)]
    interrupted.cancel()
    with pytest.raises(asyncio.CancelledError):
        await interrupted
    resume.set()
    assert await asyncio.gather(*readers) == [result] * 3
    assert attempts == 2
