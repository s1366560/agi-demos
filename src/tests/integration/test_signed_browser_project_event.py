"""An actual signed iframe receives an Agent event and cancels its server-side subscription."""

import asyncio
import base64
import hashlib
import json
import os
import secrets
from pathlib import Path

import pytest
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from fastapi import FastAPI
from fastapi.staticfiles import StaticFiles
from httpx import ASGITransport, AsyncClient
from memstack_plugin_sdk.pack import build
from playwright.async_api import async_playwright, expect
from sqlalchemy.ext.asyncio import async_sessionmaker
from wasmtime import wat2wasm

from src.host.identity.desktop_catalog import router as desktop_catalog_router
from src.host.identity.initial_owner import create_initial_owner
from src.host.identity.project_package_scope import router as scope_router
from src.host.identity.workspace_context import router as workspace_context_router
from src.host.transport.project_package_routes import project_package_router
from src.host.transport.tenant_packages import router as tenant_packages_router
from src.infrastructure.adapters.primary.web.dependencies import create_api_key
from src.infrastructure.adapters.primary.web.routers.auth import router as auth_router
from src.infrastructure.adapters.secondary.persistence.database import get_db
from src.tests.integration.test_signed_page_catalog_lifecycle import BASE, open_page, serve
from src.tests.integration.test_signed_project_notification_stream import configure_event_router

pytestmark = pytest.mark.integration
PLUGIN = "memstack-agent"
EVENT = "agent.project.lifecycle"
ROUTE = "/agent/observed-lifecycle"
AGENT = Path(__file__).resolve().parents[3] / "plugins/business/agent"

PAGE = b"""
const root = document.querySelector('#root');
root.innerHTML = '<button>Connect</button><button>Cancel</button><output aria-label="Lifecycle"></output>';
const [connect, cancel] = root.querySelectorAll('button');
const output = root.querySelector('output');
let controller;
connect.onclick = async () => {
  controller = new AbortController();
  try {
    await window.memstack.subscribeEvent('chat-socket', 'agent.project.lifecycle', {
      signal: controller.signal,
      onEvent(frame) {
        if (frame.type !== 'package.event') return;
        output.dataset.envelope = JSON.stringify(frame);
        output.textContent = frame.payload.data.lifecycle_state;
      }
    });
  } catch (error) {
    output.textContent = error.name === 'AbortError' ? 'closed' : String(error);
  }
};
cancel.onclick = () => controller.abort();
"""


def signed_event_page(directory: Path, key: Ed25519PrivateKey) -> bytes:
    """Use the release's signed command and event schema with a small source-controlled page."""
    source = json.loads((AGENT / "contributions.json").read_text())
    command = next(row for row in source["commands"] if row["id"] == "chat-socket")
    tool = next(row for row in source["tools"] if row["name"] == command["tool"])
    declared_events = set(command.get("subscribes", [EVENT]))
    emitters = [row for row in source["events"]["emits"] if row["event"] in declared_events]
    document = {
        **{k: source[k] for k in ("schema", "scope", "config_schema", "generation")},
        "events": {"emits": emitters, "handles": []},
        # The chat command uses the Agent host adapter. Its archive needs no OCI test dependency.
        "tools": [{**tool, "abi": "invoke"}],
        "commands": [command],
        "pages": [
            {
                "id": "observed-lifecycle",
                "title": "Agent lifecycle",
                "routes": [ROUTE],
                "targets": ["web", "desktop-renderer"],
                "entry": {
                    "path": "events.js",
                    "digest": "sha256:" + hashlib.sha256(PAGE).hexdigest(),
                },
                "commands": [command["id"]],
                "device_tools": [],
            }
        ],
    }
    (directory / "events.js").write_bytes(PAGE)
    (directory / "contributions.json").write_text(json.dumps(document))
    (directory / "events.wasm").write_bytes(
        wat2wasm(
            '(module (memory (export "memory") 2) (data (i32.const 65536) "{}")'
            ' (func (export "invoke") (param i32) (result i32) (i32.const 2)))'
        )
    )
    descriptor = directory / "package.json"
    descriptor.write_text(
        json.dumps(
            {
                "plugin_id": PLUGIN,
                "kind": "business",
                "version": "1.0.0",
                "target": "python",
                "tool_name": "events",
                "wasm": "events.wasm",
                "contribution": "contributions.json",
            }
        )
    )
    return build(descriptor, key)


async def install_event_page(app, token, scope, archive) -> str:
    async with AsyncClient(
        transport=ASGITransport(app=app),
        base_url="http://test",
        headers={"Authorization": f"Bearer {token}"},
    ) as api:
        body = {**scope, "archive_base64": base64.b64encode(archive).decode()}
        inspected = await api.post(BASE + "inspect", json=body)
        inspected.raise_for_status()
        installed = await api.post(
            BASE + "install",
            json={
                **body,
                "approved_permissions": inspected.json()["permissions"],
            },
        )
        installed.raise_for_status()
        enabled = await api.post(BASE + PLUGIN + "/enable", json=scope)
        enabled.raise_for_status()
        return inspected.json()["digest"]


async def observe_and_cancel(page, target, manager, origin, tenant, project, digest):
    menu = page.locator(".project-business-navigation select").first
    await expect(menu.locator(f'option[value="{ROUTE}"]')).to_be_attached(timeout=20000)
    await menu.select_option(ROUTE)
    frame = page.frame_locator("iframe[data-page-ready=true]").first.frame_locator("iframe")
    responses = []
    if target == "web":
        page.on("response", lambda response: responses.append((response.url, response.status)))
    await frame.get_by_role("button", name="Connect").click()
    state = frame.get_by_label("Lifecycle")
    await expect(state).to_have_text("uninitialized", timeout=10000)
    if target == "web":
        assert (f"{origin}{BASE}{PLUGIN}/commands?stream=true", 200) in responses
    assert len(manager.active_connections) == 1
    assert (
        await manager.broadcast_lifecycle_state(tenant, project, {"lifecycle_state": "ready"})
        == 1
    )
    await expect(state).to_have_text("ready")
    envelope = json.loads(await state.get_attribute("data-envelope"))
    assert envelope["event"] == EVENT
    assert envelope["release_digest"] == digest
    assert envelope["plugin_id"] == PLUGIN
    assert envelope["tenant_id"] == tenant
    assert envelope["project_id"] == project
    await frame.get_by_role("button", name="Cancel").click()
    await expect(state).to_have_text("closed")
    async with asyncio.timeout(8):
        while manager.active_connections:
            await asyncio.sleep(0.02)
    assert (
        await manager.broadcast_lifecycle_state(tenant, project, {"lifecycle_state": "paused"})
        == 0
    )


@pytest.mark.parametrize("target", ["web", "desktop-renderer"])
async def test_signed_page_observes_agent_broadcast_and_releases_socket(
    target, db_session, tmp_path, monkeypatch
):
    web_dist = os.getenv("MEMSTACK_QA_PACKAGE_WEB_DIST")
    desktop_cdp = os.getenv("MEMSTACK_QA_PACKAGE_DESKTOP_CDP")
    if not (desktop_cdp if target == "desktop-renderer" else web_dist):
        pytest.skip("Requires the built package Web client or an isolated native package host")

    email, password = "events@example.org", secrets.token_urlsafe(24)
    principal, tenant, project = await create_initial_owner(
        db_session, email=email, password=password, tenant_name="Events", project_name="Browser"
    )
    token, _ = await create_api_key(db_session, principal, "event test", [])
    await db_session.commit()
    scope = {"tenant_id": tenant, "project_id": project}
    key = Ed25519PrivateKey.generate()
    archive = signed_event_page(tmp_path, key)
    app = FastAPI()
    app.include_router(auth_router, prefix="/api/v1")
    app.include_router(workspace_context_router)
    app.include_router(desktop_catalog_router)
    app.include_router(tenant_packages_router)
    app.include_router(scope_router)
    app.include_router(project_package_router)
    app.state.plugin_marketplace_trusted_public_keys_v2 = (
        key.public_key().public_bytes(Encoding.PEM, PublicFormat.SubjectPublicKeyInfo).decode(),
    )
    sessions = async_sessionmaker(db_session.bind, expire_on_commit=False)
    manager = configure_event_router(app, sessions, monkeypatch)
    if target == "web":
        app.mount("/", StaticFiles(directory=web_dist), name="portal")

    async def database():
        async with sessions() as db:
            yield db

    app.dependency_overrides[get_db] = database
    digest = await install_event_page(app, token, scope, archive)
    async with (
        serve(app) as origin,
        async_playwright() as playwright,
        open_page(playwright, target, desktop_cdp, origin, email, password, scope) as page,
    ):
        await observe_and_cancel(page, target, manager, origin, tenant, project, digest)
