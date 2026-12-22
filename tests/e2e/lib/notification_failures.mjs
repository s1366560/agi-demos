// Deny only the five optional UI leases. The signed bundles, session, transport
// and each subsequent retry still run through the real host.
import assert from 'node:assert/strict';
import { join } from 'node:path';
import { waitUntil } from './env.mjs';

const optional = new Set(
  ['plan-todo', 'memory-graph', 'cua', 'subagent-team', 'bot'].map((id) => 'agistack.' + id),
);
const leases = '**/api/v1/ui/leases';

export async function exercisePlugins(page, openChat, screenshots) {
  const intercepted = new Set();
  const retries = new Set();
  let fail = true;
  let failedRequests = 0;
  const intercept = async (route) => {
    const request = route.request();
    if (request.method() !== 'POST') return route.fallback();
    const id = request.postDataJSON()?.plugin_id;
    if (!optional.has(id)) return route.fallback();
    if (!fail) {
      retries.add(id);
      return route.fallback();
    }
    intercepted.add(id);
    failedRequests++;
    return route.fulfill({ status: 422, json: { error: 'fixture lease refused' } });
  };
  const panel = page.locator('dialog.host-notifications');
  const bell = page.locator('.chat-topbar .host-bell:visible');
  const group = panel.locator('details');
  const composer = page.locator('.chat-workbench textarea:visible').first();
  const viewport = page.viewportSize() ?? { width: 1280, height: await page.evaluate(() => innerHeight) };
  async function capture(name) {
    if (!screenshots) return;
    const theme = await page.locator('html').getAttribute('data-theme');
    await page.screenshot({ path: join(screenshots, name + '-' + theme + '.png'), scale: 'css' });
  }
  const checkPanel = async () => {
    const rect = await panel.boundingBox();
    const { width, height } = await page.evaluate(() => ({ width: innerWidth, height: innerHeight }));
    assert.ok(
      rect && rect.x >= 0 && rect.y >= 0 && rect.x + rect.width <= width && rect.y + rect.height <= height,
    );
    assert.equal(await panel.evaluate((element) => element.scrollWidth <= element.clientWidth), true);
  };
  await page.route(leases, intercept);
  try {
    await openChat();
    // Memory and CUA only request their page leases on first navigation.
    // Keep both failures active while checking their background notifications in chat.
    for (const [id, view] of [['memory-graph', 'memory'], ['cua', 'computer-use']]) {
      await page.getByTestId('nav-view-agistack.' + id + ':' + view).click();
      await waitUntil(() => intercepted.has('agistack.' + id), { label: id + ' page lease' });
    }
    await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
    await waitUntil(() => intercepted.size === optional.size, { label: 'five optional UI leases' });
    await bell.locator('.host-bell-dot').waitFor();
    assert.match(await bell.ariaSnapshot(), /items need attention|有待处理事项/);
    assert.equal(await page.locator('.main-workspace > .host-banner-strip, .host-feedback').count(), 0);
    await composer.waitFor();
    const top = async () => page.locator('.chat-topbar').evaluate((el) => el.getBoundingClientRect().top);
    const initialTop = await top();
    const typed = 'Unsent notification test draft';
    await composer.fill(typed);
    await capture('chat-with-plugin-failures');

    await bell.focus();
    await page.keyboard.press('Enter');
    await panel.waitFor();
    await group.locator('summary').filter({ hasText: /5/ }).waitFor();
    assert.equal(await group.evaluate((el) => el.open), false);
    await group.locator('summary').focus();
    await page.keyboard.press('Space');
    assert.equal(await group.locator('button:visible').count(), 5);
    const tree = await panel.ariaSnapshot();
    assert.match(tree, /dialog "(Notifications|通知中心)"/);
    assert.equal(new Set(tree.match(/button "(?:Retry |重试加载)[^"]+"/g)).size, 5);
    assert.doesNotMatch(await panel.innerText(), /agistack\.|fixture lease refused|Session UI unavailable/);
    await checkPanel();
    await capture('plugin-failures');
    await page.keyboard.press('Escape');
    await panel.waitFor({ state: 'detached' });
    assert.equal(await bell.evaluate((el) => el === document.activeElement), true);
    assert.equal(await top(), initialTop);
    assert.equal(await composer.inputValue(), typed);

    const collapse = page.locator('[data-testid="host-sidebar"] .brand-header button').first();
    const sidebar = await collapse.isVisible();
    if (sidebar) await collapse.click();
    await page.setViewportSize({ width: 390, height: 760 });
    await bell.click();
    await group.locator('summary').click();
    await checkPanel();
    await capture('plugin-failures-narrow');
    await page.keyboard.press('Escape');
    await page.setViewportSize({ width: 1280, height: viewport.height });
    if (sidebar) await page.locator('.chat-topbar-left button').first().click();
    await bell.click();
    await group.locator('summary').click();
    const before = intercepted.size;
    const attempts = failedRequests;
    await group.locator('button').first().click();
    await waitUntil(() => failedRequests > attempts, { label: 'retry refused by fixture' });
    await group
      .locator('button:visible')
      .nth(before - 1)
      .waitFor();
    assert.equal(await group.locator('button').count(), 5);
    fail = false;
    for (let count = 5; count > 0; count--) {
      await group.locator('button').first().click();
      if (count === 1) await group.waitFor({ state: 'detached' });
      else
        await group
          .locator('summary')
          .filter({ hasText: String(count - 1) })
          .waitFor();
      assert.equal(retries.size, 6 - count);
    }
    assert.deepEqual(retries, optional);
    assert.equal((await panel.locator('section').last().locator('article').count()) >= 5, true);
    await page.keyboard.press('Escape');
    await panel.waitFor({ state: 'detached' });
    assert.equal(await composer.inputValue(), typed);
    assert.equal(await top(), initialTop);
    await composer.fill('');
  } finally {
    await page.unroute(leases, intercept);
    await page.setViewportSize({ width: 1280, height: viewport.height });
  }
}
