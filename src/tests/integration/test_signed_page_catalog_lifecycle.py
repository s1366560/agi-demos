"""Exercise a signed iframe across a transient directory outage and an explicit disable."""

import asyncio
import base64
import os
import re
import secrets
import socket
from contextlib import asynccontextmanager

import pytest
import uvicorn
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from fastapi.responses import JSONResponse
from fastapi.staticfiles import StaticFiles
from httpx import ASGITransport, AsyncClient
from playwright.async_api import async_playwright, expect
from sqlalchemy.ext.asyncio import async_sessionmaker

from src.host.identity.initial_owner import create_initial_owner
from src.host.transport.package_kernel import create_app
from src.infrastructure.adapters.primary.web.dependencies import create_api_key
from src.infrastructure.adapters.secondary.persistence.database import get_db
from src.tests.integration.rich_page_publisher import publish_page

pytestmark = pytest.mark.integration
BASE = "/api/v1/platform-plugins/v2/optional-business/"
PLUGIN = "qa.catalog"


@asynccontextmanager
async def serve(app):
    server = uvicorn.Server(uvicorn.Config(app, log_level="error", lifespan="off"))
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        task = asyncio.create_task(server.serve(sockets=[listener]))
        try:
            async with asyncio.timeout(10):
                while not server.started:
                    await asyncio.sleep(0.02)
            yield f"http://127.0.0.1:{listener.getsockname()[1]}"
        finally:
            server.should_exit = True
            await asyncio.wait_for(task, 10)


@asynccontextmanager
async def open_page(playwright, target, desktop_cdp, origin, email, password, scope):
    tenant, project = scope["tenant_id"], scope["project_id"]
    if target == "web":
        browser = await playwright.chromium.launch()
        context = await browser.new_context(locale="en-US")
        page = await context.new_page()
        await page.goto(origin + "/project-packages.html?tenant=" + tenant + "&project=" + project)
        await page.get_by_label("Email", exact=True).fill(email)
        await page.get_by_label("Password", exact=True).fill(password)
        await page.get_by_role("button", name="Sign In", exact=True).click()
    else:
        browser = await playwright.chromium.connect_over_cdp(desktop_cdp)
        page = browser.contexts[0].pages[0]
        await page.locator("input[name=origin]").fill(origin)
        await page.locator("input[name=email]").fill(email)
        await page.locator("input[name=password]").fill(password)
        await page.locator("form button[type=submit], form button:not([type])").click()
        project_select = (
            page.locator("select").filter(has=page.locator(f'option[value="{project}"]')).first
        )
        await expect(project_select).to_be_visible(timeout=20000)
        if await project_select.input_value() != project:
            await project_select.select_option(project)
    try:
        yield page
    finally:
        if target == "web":
            await browser.close()
        else:
            # Remove only the session created by this fixture before its server shuts down.
            await page.get_by_role(
                "button", name=re.compile("退出登录|Sign out|Log ?out", re.I)
            ).click()


async def verify_lifecycle(
    target,
    page,
    api,
    app,
    scope,
    digest,
    command_started,
    hold_command,
    outage,
    returned_503,
):
    menu = page.locator(".project-business-navigation select").first
    await expect(menu.locator('option[value="/qa.catalog/labels"]')).to_be_attached(timeout=20000)
    await menu.select_option("/qa.catalog/labels")
    frame = page.frame_locator("iframe[data-page-ready=true]").first.frame_locator("iframe")
    await expect(frame.get_by_role("heading", name="Inventory labels 1")).to_be_visible(
        timeout=30000
    )
    draft = frame.get_by_label("Draft")
    capabilities = await draft.evaluate(
        "field => field.ownerDocument.defaultView.memstack.handshake.capabilities"
    )
    assert "device" not in capabilities
    assert ("review-device" in capabilities) == (target == "desktop-renderer")
    await draft.fill("unfinished draft")
    action = frame.get_by_role("button", name="Cloud label")
    await action.click()
    await asyncio.wait_for(command_started.wait(), 8)
    outage.set()
    await page.evaluate("window.dispatchEvent(new Event('focus'))")
    await asyncio.wait_for(returned_503.wait(), 8)
    await expect(
        page.get_by_role("status").filter(
            has_text=re.compile("could not be refreshed|暂时无法更新")
        )
    ).to_be_visible()
    await expect(draft).to_have_value("unfinished draft")
    outage.clear()
    hold_command.set()
    await page.evaluate("window.dispatchEvent(new Event('focus'))")
    await expect(action.locator("xpath=following-sibling::output[1]")).to_contain_text("python-1")
    await expect(draft).to_have_value("unfinished draft")
    assert (await api.post(BASE + PLUGIN + "/disable", json=scope)).is_success
    await page.evaluate("window.dispatchEvent(new Event('focus'))")
    await expect(page.locator("iframe[data-page-ready=true]")).to_have_count(0, timeout=10000)
    denied = await api.post(
        BASE + PLUGIN + "/commands",
        json={**scope, "command_id": "get-label", "expected_digest": digest},
    )
    assert denied.status_code == 403

    # The same signed version can be enabled again. Removing its signer ends this new mount.
    assert (await api.post(BASE + PLUGIN + "/enable", json=scope)).is_success
    await page.evaluate("window.dispatchEvent(new Event('focus'))")
    await expect(draft).to_be_visible(timeout=10000)
    app.state.plugin_marketplace_trusted_public_keys_v2 = ()
    await page.evaluate("window.dispatchEvent(new Event('focus'))")
    await expect(page.locator("iframe[data-page-ready=true]")).to_have_count(0, timeout=10000)
    rejected = await api.post(
        BASE + PLUGIN + "/commands",
        json={**scope, "command_id": "get-label", "expected_digest": digest},
    )
    assert rejected.status_code in {400, 403}


@pytest.mark.parametrize("target", ["web", "desktop-renderer"])
async def test_refresh_keeps_draft_and_command_until_disable(target, db_session, tmp_path):
    web_dist = os.getenv("MEMSTACK_QA_PACKAGE_WEB_DIST")
    desktop_cdp = os.getenv("MEMSTACK_QA_PACKAGE_DESKTOP_CDP")
    if not (desktop_cdp if target == "desktop-renderer" else web_dist):
        pytest.skip("Requires the built package Web client or an isolated native package host")

    email, password = "catalog-owner@example.org", secrets.token_urlsafe(24)
    principal, tenant, project = await create_initial_owner(
        db_session, email=email, password=password, tenant_name="Catalog", project_name="Fixture"
    )
    token, _ = await create_api_key(db_session, principal, "disposable test", [])
    await db_session.commit()
    key = Ed25519PrivateKey.generate()
    archive = publish_page(tmp_path / "publisher", PLUGIN, 1, key)
    app = create_app()
    app.state.plugin_marketplace_trusted_public_keys_v2 = (
        key.public_key().public_bytes(Encoding.PEM, PublicFormat.SubjectPublicKeyInfo).decode(),
    )
    sessions = async_sessionmaker(db_session.bind, expire_on_commit=False)

    async def database():
        async with sessions() as db:
            yield db

    app.dependency_overrides[get_db] = database
    hold_command, command_started, outage, returned_503 = (asyncio.Event() for _ in range(4))

    @app.middleware("http")
    async def fault_injection(request, next_handler):
        if request.url.path == BASE and outage.is_set():
            returned_503.set()
            return JSONResponse({"detail": "temporary catalog outage"}, status_code=503)
        if request.url.path == BASE + PLUGIN + "/commands":
            command_started.set()
            await asyncio.wait_for(hold_command.wait(), 25)
        return await next_handler(request)

    if target == "web":
        app.mount("/", StaticFiles(directory=web_dist), name="portal")
    scope = {"tenant_id": tenant, "project_id": project}
    async with AsyncClient(
        transport=ASGITransport(app=app),
        base_url="http://test",
        headers={"Authorization": f"Bearer {token}"},
    ) as api:
        body = {**scope, "archive_base64": base64.b64encode(archive).decode()}
        inspected = await api.post(BASE + "inspect", json=body)
        assert inspected.is_success, inspected.status_code
        installed = await api.post(
            BASE + "install", json={**body, "approved_permissions": inspected.json()["permissions"]}
        )
        assert installed.is_success, installed.status_code
        assert (await api.post(BASE + PLUGIN + "/enable", json=scope)).is_success
        async with (
            serve(app) as origin,
            async_playwright() as playwright,
            open_page(playwright, target, desktop_cdp, origin, email, password, scope) as page,
        ):
            try:
                await verify_lifecycle(
                    target,
                    page,
                    api,
                    app,
                    scope,
                    inspected.json()["digest"],
                    command_started,
                    hold_command,
                    outage,
                    returned_503,
                )
            finally:
                hold_command.set()
