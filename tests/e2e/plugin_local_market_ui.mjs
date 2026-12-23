// Exercise the built SPA through its own consent flow on both HTTP profiles.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import test from 'node:test';
import { assertBinaryExists, randomSecret, REPO_ROOT } from './lib/env.mjs';
import { startHost } from './lib/host_process.mjs';
import { installLocalPluginAndWait, startCloudWithSuperadmin } from './lib/scenario_helpers.mjs';
import { api, indexId, localId, localProject } from './lib/local_market.mjs';
import { pgFixture } from './lib/plan_pg.mjs';
import {
  checkSettings, exerciseSignedNotice, loginChrome, openPreferences, revokeNotifications,
} from './lib/notification_preferences.mjs';

const { chromium, _electron } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');
const desktop = join(REPO_ROOT, 'apps/desktop');
const launchChrome = () => chromium.launch({
  headless:true, ...(process.env.CHROME_BIN ? {executablePath:process.env.CHROME_BIN} : {channel:'chrome'}),
});

async function exercise(page, publish) {
  page.setDefaultTimeout(20000);
  const unexpected = [];
  page.on('pageerror', error => unexpected.push(error.name));
  page.on('request', request => {
    const { pathname, searchParams } = new URL(request.url());
    if (pathname === api + '/diagnostics' || pathname === api + '/market/packs' ||
        (pathname === api + '/market/search' && searchParams.get('index_id') !== indexId)) {
      unexpected.push(pathname);
    }
  });
  const market = page.getByRole('tab', { name: /^(Market|市场)$/ });
  const card = page.getByTestId('market-card-' + localId);
  const open = async () => {
    await page.getByTestId('nav-host:plugins').click();
    await market.click();
    await card.waitFor();
    assert.equal(await page.getByTestId('market-source-local').getAttribute('aria-pressed'), 'true');
  };
  const install = async revision => {
    await page.getByTestId('market-install-' + localId).click();
    const confirm = page.getByTestId('plugin-confirm-install');
    const grant = page.getByTestId('notification-grant');
    assert.equal(await grant.isChecked(), false);
    await grant.check();
    if (revision === 1) await grant.uncheck();
    const path = revision === 1 ? '/install' : '/' + localId + '/update';
    const response = page.waitForResponse(res => new URL(res.url()).pathname === api + path);
    await confirm.click();
    const res = await response;
    assert.ok(res.ok(), 'install HTTP ' + res.status());
    const body = res.request().postDataJSON();
    assert.equal(body.allow_notifications, revision === 2);
    if (revision > 1) assert.equal(body.force, true);
    assert.match(body.local_spec ?? body.spec, /^local-market:demo\.local-market@0\.1\.0#[a-f0-9]{64}$/);
    assert.match(body.expected_sha256, /^[a-f0-9]{64}$/);
    const task = await res.json();
    await page.getByTestId('plugin-task-' + task.id).getByText(/^(done \(100%\)|已完成（100%）)$/).waitFor();
    // The task row is the immediate receipt. No queued toast or top strip
    // should compete with it, and completion remains in the host's history.
    assert.equal(await page.locator('.host-banner-strip, .host-feedback, .host-issue[role=status]').count(), 0);
    const bell = page.locator('.host-bell:visible');
    await bell.click();
    const inbox = page.locator('dialog.host-notifications');
    await inbox.locator('section').last().locator('article')
      .filter({ hasText: /Plugin task completed|插件任务已完成/ }).first().waitFor();
    assert.doesNotMatch(await inbox.innerText(), /local-market:|[0-9a-f]{64}/);
    await page.keyboard.press('Escape');
    await inbox.waitFor({state: 'detached'});
    await page.getByTestId('nav-view-' + localId + ':hello').click();
    await exerciseSignedNotice(page, revision, revision === 2);
    await checkSettings(page, revision);
    return body.expected_sha256;
  };
  await open();
  const first = await install(1);
  await open();
  publish(2);
  const refreshed = page.waitForResponse(res => res.url().includes('/market/search?'));
  await page.getByTestId('local-market-refresh').click();
  const data = await (await refreshed).json();
  assert.equal(data.items[0].installed_version, '0.1.0');
  await card.locator('code[title="' + data.items[0].versions[0].sha256 + '"]').waitFor();
  assert.notEqual(await install(2), first);
  // Personal mute should not change the host's prior consent, even when
  // reviewing a same-version reinstall without an upgrade review token.
  await open();
  await page.getByTestId('market-install-' + localId).click();
  assert.equal(await page.getByTestId('notification-grant').isChecked(), true);
  await page.getByTestId('plugin-install-review-card').getByRole('button', { name: /Cancel|取消/ }).click();
  assert.deepEqual(unexpected, []);
}

test('Chrome installs and reloads a rebuilt local plugin without changing its version', async t => {
  const {kit, archives, publish, webDist} = localProject(t, { notifications: true });
  publish(1);
  kit.trust(kit.options.dataDir, 'cloud');
  const {host, adminEmail, adminPassword, adminAuth, adminLogin} = await startCloudWithSuperadmin(t, {
    adminPassword: randomSecret() + '!Aa',
    hostOpts: { ...kit.options, profile:'cloud', extraArgs:['--web-dist',webDist,'--local-market-dir',archives] },
  });
  const browser = await launchChrome();
  try {
    const page = await loginChrome(browser, host, adminEmail, adminPassword);
    await exercise(page, publish);
    // Each new page uses an independent browser context with no shared storage.
    await openPreferences(await loginChrome(browser, host, adminEmail, adminPassword), false);
    const email = 'member@agistack.test';
    const password = randomSecret() + '!Aa';
    await host.createUser({ email, password, display_name: 'Member', tenant_id: adminLogin.tenant_id, role: 'member' },
      adminAuth);
    const member = await loginChrome(browser, host, email, password);
    await openPreferences(member, true);
    await member.getByTestId('settings-close-btn').click();
    await member.getByTestId('nav-view-' + localId + ':hello').click();
    await exerciseSignedNotice(member, 2, true);
    await revokeNotifications(page);
    // The running member session must retire existing notices and refuse
    // further publication without requiring a reload or a new sign-in.
    await member.bringToFront();
    await openPreferences(member, false, false);
    await member.getByTestId('settings-close-btn').click();
    await member.getByTestId('nav-view-' + localId + ':hello').click();
    await exerciseSignedNotice(member, 2, false);
    await openPreferences(await loginChrome(browser, host, email, password), false, false);
    await host.createTenant({ id: 'tenant-b', name: 'Team B' }, adminAuth);
    await host.json('POST', '/api/v1/tenants/tenant-b/members', {
      auth: adminAuth, json: { user_id: adminLogin.user_id, role: 'member' },
    });
    const other = await host.login({ email: adminEmail, password: adminPassword, tenant_id: 'tenant-b' });
    const prefs = await host.json('GET', '/api/v1/auth/me/notification-preferences', {
      auth: { bearer: other.json.token },
    });
    assert.equal(prefs.tenant_id, 'tenant-b');
    assert.deepEqual(prefs.preferences, []);
  } finally {
    await browser.close();
  }
});

test('Chrome keeps personal preferences and signed plugin consent after restarting PostgreSQL and MinIO Cloud', {
  skip: !process.env.AGISTACK_MINIO_FIXTURE_ENDPOINT && 'requires dedicated PostgreSQL and MinIO fixtures',
}, async t => {
  const storage = pgFixture();
  const { kit, archives, publish, webDist } = localProject(t, { notifications: true });
  publish(2);
  kit.trust(kit.options.dataDir, 'cloud');
  const adminPassword = randomSecret() + '!Aa';
  // Strict Cloud forbids the development market. Inspect the signed archive
  // through Custom Install instead, with no implicit trust or risk exception.
  const start = async () => {
    const cloud = await startCloudWithSuperadmin(t, {
      adminPassword,
      hostOpts: {
        ...kit.options, profile: 'cloud', extraArgs: ['--web-dist', webDist],
        env: { ...kit.options.env, ...storage, AGISTACK_STORAGE_BACKEND: 'postgres' },
      },
    });
    const principal = await cloud.host.json('GET', '/api/v1/auth/me', { auth: cloud.adminAuth });
    assert.equal(principal.project_id, storage.AGISTACK_PG_PROJECT_ID);
    return cloud;
  };
  const browser = await launchChrome();
  try {
    const { host, adminEmail } = await start();
    const page = await loginChrome(browser, host, adminEmail, adminPassword);
    await page.getByTestId('nav-host:plugins').click();
    await page.getByRole('tab', { name: 'Custom Install' }).click();
    await page.getByLabel('Custom plugin spec or local path').fill(join(archives, localId + '-0.1.0.agipkg'));
    await page.getByRole('button', { name: 'Preflight Inspect' }).click();
    const review = page.getByTestId('custom-inspect-preview');
    const grant = review.getByTestId('notification-grant');
    assert.equal(await grant.isChecked(), false);
    await grant.check();
    const queued = page.waitForResponse(response => new URL(response.url()).pathname === api + '/install');
    await review.getByTestId('plugin-confirm-install').click();
    const response = await queued;
    assert.ok(response.ok());
    const request = response.request().postDataJSON();
    assert.equal(request.allow_notifications, true);
    assert.equal(request.accept_risk, false);
    assert.match(request.expected_sha256, /^[a-f0-9]{64}$/);
    const task = await response.json();
    await page.getByTestId('plugin-task-' + task.id).getByText('done (100%)').waitFor();
    await page.getByTestId('nav-view-' + localId + ':hello').click();
    await exerciseSignedNotice(page, 2, true);
    await checkSettings(page, 2);
    await openPreferences(await loginChrome(browser, host, adminEmail, adminPassword), false);
    for (const context of browser.contexts()) await context.close();
    await host.stop({ keepDirs: true });
    const restarted = await start();
    const restored = await loginChrome(browser, restarted.host, adminEmail, adminPassword);
    await openPreferences(restored, false);
    await restored.getByTestId('settings-close-btn').click();
    await restored.getByTestId('nav-view-' + localId + ':hello').click();
    await exerciseSignedNotice(restored, 2, false);
    await restored.getByTestId('nav-host:plugins').click();
    await revokeNotifications(restored);
  } finally {
    await browser.close();
  }
});

test('Electron passes the local market directory to its isolated host and replaces the live UI', async t => {
  const {kit, archives, publish, webDist} = localProject(t, { notifications: true });
  publish(1);
  const {workspaceDir, dataDir} = kit.options;
  kit.trust(dataDir, 'desktop');
  // Populate the profile to avoid automatic default provisioning on Electron startup.
  const source = join(kit.stage, 'demo.initial');
  kit.cli('init', source, '--template', 'declarative');
  const host = await startHost(kit.options);
  try {
    const task = await installLocalPluginAndWait(host, kit.pack('initial',source), {acceptRisk:false});
    assert.equal(task.status, 'done', task.error);
  } finally {
    await host.stop({keepDirs:true});
  }
  const {PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot, FONTCONFIG_FILE} = process.env;
  const launch = () => _electron.launch({
    executablePath: createRequire(join(desktop, 'package.json'))('electron'),
    args:[join(desktop, 'dist/main.js'), '--user-data-dir=' + join(kit.stage, 'profile')],
    cwd:workspaceDir,
    env:{...kit.options.env, PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot, FONTCONFIG_FILE, ZDOTDIR:kit.stage,
      AGISTACK_WORKSPACE:workspaceDir, AGISTACK_ALLOWED_WORKSPACE_ROOTS:workspaceDir,
      AGISTACK_DATA_DIR:dataDir, AGISTACK_HOST_BIN:assertBinaryExists('host'),
      AGISTACK_WEB_DIST:webDist, AGISTACK_MODELS_DEV_OFFLINE:'1', AGISTACK_LOCAL_MARKET_DIR:archives},
  });
  const app = await launch();
  try {
    await exercise(await app.firstWindow(), publish);
  } finally {
    await app.close();
  }
  const restarted = await launch();
  try {
    await openPreferences(await restarted.firstWindow(), false);
  } finally {
    await restarted.close();
  }
});
