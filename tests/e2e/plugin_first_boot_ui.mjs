// Run after building agistack-host and apps/web. All seed files and keys are ephemeral.
import { chat, guest, assertGuestBoundary } from './lib/plugin_frames.mjs';
import assert from 'node:assert/strict';
import { copyFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import test from 'node:test';

import { DEFAULT_TIMEOUT_MS, randomSecret, REPO_ROOT } from './lib/env.mjs';
import { startCloudWithSuperadmin } from './lib/scenario_helpers.mjs';
import { signedPackages } from './lib/signed_packages.mjs';

const { chromium } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');
const webDist = process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT, 'apps/web/dist');

async function openProfile(t, kit, browser, seeds, skipDefaultPlugins) {
  const dataDir = join(kit.stage, skipDefaultPlugins ? 'market' : 'bootstrap');
  kit.trust(dataDir, 'cloud');
  const { host, adminEmail, adminPassword, adminAuth } = await startCloudWithSuperadmin(t, {
    adminPassword: randomSecret() + '!Aa',
    hostOpts: {
      ...kit.options, dataDir, profile: 'cloud', skipDefaultPlugins,
      extraArgs: ['--web-dist', webDist, '--seed-plugins-dir', seeds],
    },
  });
  const page = await browser.newPage({ locale: 'en-US' });
  t.after(() => page.close());
  page.setDefaultTimeout(30000);
  const errors = [];
  page.on('pageerror', err => errors.push(err.name));
  await page.goto(host.url);
  await page.getByTestId('host-login-email').fill(adminEmail);
  await page.getByTestId('host-login-password').fill(adminPassword);
  await page.getByTestId('host-login-submit').click();
  const core = page.getByTestId('market-pack-core-agent');
  const preview = page.getByTestId('pack-install-plan-preview');
  const verify = async () => {
    await core.getByText('3/3', { exact: true }).waitFor();
    await core.getByText('Installed', { exact: true }).waitFor();
    await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
    await chat(page).getByTestId('composer-plus-btn').waitFor();
    assert.deepEqual(errors, []);
  };
  return { host, adminAuth, page, core, preview, verify };
}

async function launchChrome(t) {
  const browser = await chromium.launch({
    headless: true, ...(process.env.CHROME_BIN ? { executablePath: process.env.CHROME_BIN } : { channel: 'chrome' }),
  });
  t.after(() => browser.close());
  return browser;
}

test('Market search stays compact above starter packs and fits a narrow pane', async t => {
  const kit = signedPackages();
  t.after(kit.cleanup);
  const seeds = join(kit.stage, 'seeds');
  mkdirSync(seeds);
  const { host, adminAuth, page, core } = await openProfile(t, kit, await launchChrome(t), seeds, true);
  const path = '/api/v1/plugins/market/indexes';
  const indexes = await host.json('GET', path, { auth: adminAuth });
  await host.json('PUT', path, {
    auth: adminAuth, json: indexes.map(index => ({ ...index, enabled: index.kind === 'builtin' })),
  });
  await page.getByRole('tab', { name: 'Market' }).click();
  await core.waitFor();
  const search = page.getByRole('search', { name: 'Market' });
  const input = search.getByRole('searchbox');
  const box = await search.boundingBox();
  const field = await input.boundingBox();
  assert.ok(box.height < 150 && field.width > box.width / 2);
  assert.ok(box.y + box.height <= (await core.boundingBox()).y);
  await input.fill('JSON');
  await core.waitFor({ state: 'detached' });
  assert.equal((await input.boundingBox()).y, field.y);
  const synced = page.waitForResponse(res => res.url().endsWith('/market/indexes/refresh'));
  await search.getByRole('button', { name: 'Sync Indexes' }).click();
  assert.ok((await synced).ok());
  await page.setViewportSize({ width: 390, height: 844 });
  await page.waitForFunction(() => {
    const width = document.querySelector('[role="search"]')?.clientWidth;
    return width >= 300 && width <= 390;
  });
  assert.ok(await search.evaluate(el => el.scrollWidth <= el.clientWidth));
});

test('Plugin diagnostics switch languages in place and retain the original audit text', async t => {
  const kit = signedPackages();
  t.after(kit.cleanup);
  const seeds = join(kit.stage, 'seeds');
  mkdirSync(seeds);
  const { host, adminAuth, page } = await openProfile(t, kit, await launchChrome(t), seeds, true);
  const path = '/api/v1/plugins/market/indexes';
  const indexes = await host.json('GET', path, { auth: adminAuth });
  await host.json('PUT', path, {
    auth: adminAuth, json: indexes.filter(index => index.kind === 'builtin'),
  });
  await page.getByRole('tab', { name: 'Indexes, Logs & Diagnostics' }).click();
  await page.getByText(/Updated market indexes/).waitFor();
  await page.getByLabel('Index name').fill('团队索引');
  await page.getByTestId('nav-host:settings').click();
  await page.getByTestId('settings-locale-select').selectOption('zh-CN');
  await page.keyboard.press('Escape');
  await page.getByRole('tab', { name: '索引、日志与诊断', selected: true }).waitFor();
  await page.getByText('插件运行时诊断').waitFor();
  assert.equal(await page.getByLabel('索引名称').inputValue(), '团队索引');
  await page.getByRole('button', { name: '全部刷新' }).click();
  await page.getByText(/已刷新市场索引/).waitFor();
  await page.getByRole('button', { name: '查看原文' }).click();
  await page.getByText(/Refreshed market indexes/).waitFor();
});

test('Cloud first boot and starter packs in Chrome', { timeout: Math.max(480000, 6 * DEFAULT_TIMEOUT_MS) }, async t => {
  const kit = signedPackages();
  t.after(kit.cleanup);
  const seeds = join(kit.stage, 'seeds');
  mkdirSync(seeds);
  const seed = id => join(seeds, 'agistack.' + id + '.agipkg');
  // Seed the entire Cloud profile. Only tools-workspace is intentionally invalid.
  const validSeeds = ['llm-router', 'agent-runtime', 'cloud-sandbox', 'cloud-edge', 'rightbar', 'skills-rules'];
  for (const id of validSeeds) {
    copyFileSync(kit.pack(id), seed(id));
  }
  const workspace = kit.pack('tools-workspace');
  const browser = await launchChrome(t);

  await t.test('recovers a failed local seed from Tasks via the notification bell and refreshes the market', async child => {
    // A present but invalid archive forces local failure without a network fallback.
    writeFileSync(seed('tools-workspace'), 'invalid local seed');
    const { host, adminAuth, page, core, preview, verify } = await openProfile(child, kit, browser, seeds, false);
    const setup = page.getByTestId('first-boot-setup-overlay');
    const badge = page.getByRole('button', { name: 'Notifications, items need attention' });
    const importLocal = setup.getByRole('button', { name: 'Import Local .agipkg' });
    await importLocal.or(badge).first().waitFor();
    const showSetup = async () => {
      await badge.click();
      await page.locator('.host-notifications article').filter({ hasText: 'Startup setup is incomplete' })
        .getByRole('button', { name: 'View details' }).click();
      await page.getByRole('tab', { name: /Tasks/, selected: true }).waitFor();
      await page.getByTestId('plugins-panel').getByTestId('first-boot-setup-overlay').waitFor();
    };
    if (!await importLocal.isVisible()) await showSetup();
    const failed = await host.json('GET', '/api/v1/plugins/bootstrap', { auth: adminAuth });
    const expected = [...validSeeds, 'tools-workspace'].map(id => 'agistack.' + id).sort();
    assert.deepEqual([...failed.requested_plugins].sort(), expected);
    assert.deepEqual(Object.keys(failed.failed_plugins), ['agistack.tools-workspace']);
    await importLocal.click();
    await page.getByLabel('Custom plugin spec or local path').waitFor();
    assert.equal(await setup.count(), 0);
    await showSetup();
    await setup.getByRole('button', { name: 'Browse Market' }).click();
    await core.getByText('2/3', { exact: true }).waitFor();
    await core.getByRole('button', { name: 'Install Pack' }).click();
    await preview.getByRole('alert').waitFor();
    assert.ok(await preview.getByRole('button', { name: /Confirm & Install/ }).isDisabled());
    await preview.getByRole('button', { name: 'Cancel' }).click();

    copyFileSync(workspace, seed('tools-workspace'));
    assert.equal(await setup.count(), 0);
    await showSetup();
    const retry = page.waitForResponse(res => res.url().endsWith('/plugins/bootstrap/retry'));
    await setup.getByRole('button', { name: 'Retry Core Setup' }).click();
    assert.ok((await retry).ok());
    await setup.waitFor({ state: 'detached', timeout: DEFAULT_TIMEOUT_MS });
    await page.getByRole('tab', { name: 'Market' }).click();
    await verify();
    const target = guest(page, 'agistack.cloud-edge', 'composer.toolbar').getByTestId('edge-target');
    await target.waitFor();
    await assertGuestBoundary(target);
    assert.ok(await target.evaluate(el => {
      const r = el.getBoundingClientRect();
      return r.top >= 0 && r.bottom <= innerHeight;
    }), 'The execution target fits its toolbar document');
    const box = await target.boundingBox();
    const editor = await chat(page).locator('textarea.composer-textarea').boundingBox();
    assert.ok(box.y + box.height <= editor.y, 'Execution target sits above the message');
    const state = await host.json('GET', '/api/v1/plugins/bootstrap', { auth: adminAuth });
    assert.equal(state.status, 'completed');
    assert.deepEqual(state.failed_plugins, {});
    assert.deepEqual([...state.installed_plugins].sort(), expected);
  });

  await t.test('installs all three signed packages from a reviewed plan on an empty profile', async child => {
    copyFileSync(workspace, seed('tools-workspace'));
    const { page, core, preview, verify } = await openProfile(child, kit, browser, seeds, true);
    await page.getByRole('tab', { name: 'Market' }).click();
    await core.getByText('0/3', { exact: true }).waitFor();
    const plan = page.waitForResponse(res => res.url().endsWith('/plugins/market/plan'));
    await core.getByRole('button', { name: 'Install Pack' }).click();
    const { plan_sha256 } = await (await plan).json();
    assert.match(plan_sha256, /^[a-f0-9]{64}$/);
    await preview.getByText(/event:request:host.service.agent-runtime/).waitFor();
    const batch = page.waitForResponse(res => res.url().endsWith('/plugins/install/batch'));
    await preview.getByRole('button', { name: /Confirm & Install/ }).click();
    const response = await batch;
    assert.ok(response.ok(), 'batch install HTTP ' + response.status());
    assert.deepEqual(response.request().postDataJSON(), {
      specs: ['pack:core-agent'], plan_sha256, accept_risk: false, accept_compat_exception: false,
    });
    const result = await response.json();
    assert.equal(result.enqueued_tasks.length, 3);
    for (const task of result.enqueued_tasks) {
      await page.getByTestId('plugin-task-' + task.id).getByText(/^done \(100%\)$/).waitFor();
    }
    await page.getByRole('tab', { name: 'Market' }).click();
    await verify();
  });
});
