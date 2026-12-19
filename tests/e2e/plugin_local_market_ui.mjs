// Exercise the built SPA through its own consent flow on both HTTP profiles.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import test from 'node:test';
import { assertBinaryExists, randomSecret, REPO_ROOT } from './lib/env.mjs';
import { startHost } from './lib/host_process.mjs';
import { installLocalPluginAndWait, startCloudWithSuperadmin } from './lib/scenario_helpers.mjs';
import { api, indexId, localId, localProject } from './lib/local_market.mjs';

const { chromium, _electron } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');
const desktop = join(REPO_ROOT, 'apps/desktop');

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
    const path = revision === 1 ? '/install' : '/' + localId + '/update';
    const response = page.waitForResponse(res => new URL(res.url()).pathname === api + path);
    await confirm.click();
    const res = await response;
    assert.ok(res.ok(), 'install HTTP ' + res.status());
    const body = res.request().postDataJSON();
    if (revision > 1) assert.equal(body.force, true);
    assert.match(body.local_spec ?? body.spec, /^local-market:demo\.local-market@0\.1\.0#[a-f0-9]{64}$/);
    assert.match(body.expected_sha256, /^[a-f0-9]{64}$/);
    const task = await res.json();
    await page.getByTestId('plugin-task-' + task.id).getByText(/^(done \(100%\)|已完成（100%）)$/).waitFor();
    await page.getByTestId('nav-view-' + localId + ':hello').click();
    await page.getByTestId('local-market-active').filter({hasText:'Revision ' + revision}).waitFor();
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
  assert.deepEqual(unexpected, []);
}

test('Chrome installs and reloads a rebuilt local plugin without changing its version', async t => {
  const {kit, archives, publish, webDist} = localProject(t);
  publish(1);
  kit.trust(kit.options.dataDir, 'cloud');
  const {host, adminEmail, adminPassword} = await startCloudWithSuperadmin(t, {
    adminPassword: randomSecret() + '!Aa',
    hostOpts: { ...kit.options, profile:'cloud', extraArgs:['--web-dist',webDist,'--local-market-dir',archives] },
  });
  const browser = await chromium.launch({
    headless:true, ...(process.env.CHROME_BIN ? {executablePath:process.env.CHROME_BIN} : {channel:'chrome'}),
  });
  try {
    const page = await browser.newPage({locale:'en-US'});
    await page.goto(host.url);
    await page.getByTestId('host-login-email').fill(adminEmail);
    await page.getByTestId('host-login-password').fill(adminPassword);
    await page.getByTestId('host-login-submit').click();
    await exercise(page, publish);
  } finally {
    await browser.close();
  }
});

test('Electron passes the local market directory to its isolated host and replaces the live UI', async t => {
  const {kit, archives, publish, webDist} = localProject(t);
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
  const app = await _electron.launch({
    executablePath: createRequire(join(desktop, 'package.json'))('electron'),
    args:[join(desktop, 'dist/main.js'), '--user-data-dir=' + join(kit.stage, 'profile')],
    cwd:workspaceDir,
    env:{...kit.options.env, PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot, FONTCONFIG_FILE, ZDOTDIR:kit.stage,
      AGISTACK_WORKSPACE:workspaceDir, AGISTACK_ALLOWED_WORKSPACE_ROOTS:workspaceDir,
      AGISTACK_DATA_DIR:dataDir, AGISTACK_HOST_BIN:assertBinaryExists('host'),
      AGISTACK_WEB_DIST:webDist, AGISTACK_MODELS_DEV_OFFLINE:'1', AGISTACK_LOCAL_MARKET_DIR:archives},
  });
  try {
    await exercise(await app.firstWindow(), publish);
  } finally {
    await app.close();
  }
});
