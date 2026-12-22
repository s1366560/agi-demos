// Run with node --test tests/e2e/plugin_ui_upgrade.mjs after building the host, SPA and Electron shell.
import assert from 'node:assert/strict';
import { copyFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import test from 'node:test';
import { REPO_ROOT, assertBinaryExists, randomSecret, waitUntil } from './lib/env.mjs';
import { startHost } from './lib/host_process.mjs';
import { installLocalPluginAndWait, startCloudWithSuperadmin } from './lib/scenario_helpers.mjs';
import { agentRevision, serialReleases, verifyAgentReplacement } from './lib/agent_upgrade.mjs';
import { verifyUpgradeRestart } from './lib/upgrade_restart.mjs';
import { compete } from './lib/resume_clients.mjs';
import { chat, assertGuestBoundary, botSurfaces, clickGuestControl, guest, guestSelector } from './lib/plugin_frames.mjs';
import { signedPackages } from './lib/signed_packages.mjs';

const { chromium, _electron } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');
const desktop = join(REPO_ROOT, 'apps/desktop');
const webDist = process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT, 'apps/web/dist');
const id = 'agistack.memory-graph';
const root = '/api/v1/plugins/' + id;

// Deliberately use a view which is also registered in the legacy SPA. The old
// static-first renderer will display a memory panel instead of either version.
function buildRevision(kit, major) {
  const src = join(kit.stage, 'revision-' + major);
  mkdirSync(join(src, 'ui/src'), { recursive: true });
  mkdirSync(join(src, 'locale'));
  for (const locale of ['en', 'zh-CN']) {
    writeFileSync(join(src, 'locale', locale + '.json'), JSON.stringify({
      meta: { title: 'UI fixture', description: 'Package replacement' }, ui: {},
    }));
  }
  writeFileSync(join(src, 'agistack-plugin.toml'), `
schema_version = "2.1"
id = "${id}"
name = "Signed UI"
version = "${major}.0.0"
[runtime]
kind = "declarative"
[permissions]
required = ["ui:view", "ui:client_module"]
[ui]
isolation = "sandbox"
[[ui.views]]
id = "memory"
title = "Signed view"
renderer = "client_module"
entry = "ui/client.mjs"
[[ui.views]]
id = "broken"
title = "Broken contribution"
renderer = "client_module"
entry = "ui/client.mjs"
[assets]
ui_dir = "ui"
`);
  writeFileSync(join(src, 'ui/src/styles.css'), '.signed-version { letter-spacing: 2.125px }');
  writeFileSync(join(src, 'ui/src/index.tsx'), `
    import { usePluginSdk } from '@agistack/plugin-ui-sdk';
    import './styles.css';
    function Memory() {
      const sdk = usePluginSdk();
      return <div className="signed-version" data-testid="active-package">{sdk.pluginId}@${major}</div>;
    }
    export const agistackUi = { sdkVersion: 1, views: { memory: Memory } };
    export default function Legacy() { return <div>Wrong view</div>; }
  `);
  return kit.pack(id, src);
}

async function seed(kit, host, file, auth) {
  await kit.install(host, ['llm-router', 'agent-runtime', 'bot'], auth);
  const task = await installLocalPluginAndWait(host, file, { auth, acceptRisk: false });
  assert.equal(task.status, 'done', task.error);
}

async function verify(page, api, feed, versions, nextAgent) {
  page.setDefaultTimeout(15000);
  const errors = [];
  page.on('pageerror', error => errors.push(error.name));
  const nav = page.getByTestId('nav-view-' + id + ':memory');
  const value = guest(page,id).getByTestId('active-package');
  const assertVersion = async version => {
    await nav.click();
    await value.waitFor();
    assert.equal(await value.textContent(), id + '@' + version);
    await assertGuestBoundary(value);
    await waitUntil(async () => await value.evaluate(el=>getComputedStyle(el).letterSpacing)==='2.125px',
      {label:'version-specific stylesheet in the isolated view'});
  };
  const openBot = async () => {
    // The launcher is replaced when its page lease arrives. The early-click
    // case is exercised separately with a gated lease in plugin_bot_upgrade_ui.
    const launcher = page.locator(guestSelector('agistack.bot','header.actions')+'[data-lease]');
    await launcher.waitFor();
    const {header, app:dialog} = botSurfaces(page);
    await clickGuestControl(header);
    const shell = page.locator('dialog.standalone-view[open]');
    await shell.waitFor();
    await dialog.waitFor();
    assert.equal(await shell.locator(guestSelector('agistack.bot')).getAttribute('data-lease'),
      await launcher.getAttribute('data-lease'));
    await dialog.getByRole('button',{name:/Back to workbench|返回工作台/}).press('Escape');
    await dialog.waitFor({ state: 'detached' });
  };
  const replace = async (major, downgrade) => {
    // Force one real module fetch to fail. Retry must obtain another graph
    // and a new import URL even if this browser cached the rejection.
    if (!downgrade) await page.route('**/plugins/' + id + '/modules/*/ui/client.mjs',
      route => route.abort('failed'), { times: 1 });
    copyFileSync(versions[major - 1], feed);
    const queued = await api('POST', root + '/update', {
      allow_incompatible: false, accept_risk: false, allow_downgrade: downgrade, force: false,
    });
    const task = await waitUntil(async () => {
      const item = await api('GET', '/api/v1/plugins/tasks/' + queued.id);
      return ['done', 'failed', 'cancelled'].includes(item.status) && item;
    });
    assert.equal(task.status, 'done', task.error);
    await page.locator(guestSelector(id,undefined,(major===2 ? 1 : 2)+'.0.0')).waitFor({state:'detached'});
    if (!downgrade) {
      await nav.click();
      await page.getByTestId('external-module-error-' + id + ':memory').getByRole('button').click();
    }
    await assertVersion(major);
  };

  await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
  await chat(page).getByTestId('composer-plus-btn').waitFor();
  await guest(page,'agistack.llm-router','composer.model-selector').getByTestId('composer-model-selector').click();
  await guest(page,'agistack.llm-router','composer.model-selector')
    .getByTestId('composer-model-popover').getByTestId('composer-model-manage-btn').click();
  await guest(page.getByTestId('settings-modal'),'agistack.llm-router').getByTestId('llm-models-settings-panel').waitFor();
  await page.keyboard.press('Escape');
  await page.getByTestId('settings-modal').waitFor({ state: 'detached' });
  await openBot();
  await chat(page).getByTestId('composer-plus-btn').waitFor();
  const draft = 'unsent-private-draft';
  const composer = chat(page).locator('textarea.composer-textarea');
  await composer.fill(draft);
  const update = await api('POST', '/api/v1/plugins/install', {
    spec: nextAgent, allow_incompatible: false, accept_risk: false,
  });
  const result = await waitUntil(async () => {
    const task = await api('GET', '/api/v1/plugins/tasks/' + update.id);
    return ['failed', 'done', 'cancelled'].includes(task.status) && task;
  });
  assert.equal(result.status, 'done', result.error);
  await waitUntil(async()=>await composer.inputValue()===draft,{label:'the leased chat retains the draft'});
  await assertVersion(1);
  await page.getByTestId('nav-view-' + id + ':broken').click();
  const isolated = page.getByTestId('external-module-error-' + id + ':broken');
  await isolated.waitFor();
  await isolated.getByRole('button').click();
  await isolated.waitFor();
  await openBot();
  await assertVersion(1);
  await replace(2, false);
  const toggle = async enabled => {
    const result = await api('POST', root + '/toggle', { enabled, cascade: false });
    assert.equal(result.enabled, enabled);
  };
  await toggle(false);
  await nav.waitFor({ state: 'detached' });
  assert.equal(await page.locator(guestSelector(id)).count(), 0);
  assert.equal(await page.locator('head link[data-plugin="' + id + '"]').count(), 0);
  await toggle(true);
  await assertVersion(2);
  await replace(1, true);
  await openBot();
  assert.deepEqual(errors, []);
}

test('Same signed view on Chrome and Electron opens, upgrades, disables, restores and rolls back', {
  // Two cold Wasm builds plus three independent host profiles.
  timeout: 1800000,
}, async t => {
  const kit = signedPackages();
  t.after(kit.cleanup);
  const versions = [buildRevision(kit, 1), buildRevision(kit, 2)];
  const feed = join(kit.stage, 'current.agipkg');
  const nextAgent = agentRevision(kit, '0.3.901', { parallel: true });
  const { serial, second, incompatible } = serialReleases(kit);
  await t.test('Signed Agent waits for a step boundary and rolls back a guest activation failure', async () => {
    const isolated = signedPackages();
    try {
      // Use the original temporary signing key with an independent data directory.
      await verifyAgentReplacement({ ...serial, options: isolated.options }, second, incompatible);
    } finally { isolated.cleanup(); }
  });
  for (const [mode, provider, replacement] of [['serial', serial, second], ['parallel', kit, nextAgent]]) {
    await t.test('Two independent clients continue one build after restart and ' + mode + ' upgrade', async () => {
      const isolated = signedPackages();
      try {
        await compete({ ...provider, stage: isolated.stage, options: isolated.options }, replacement, mode);
      } finally { isolated.cleanup(); }
    });
  }
  await t.test('Crash during signed agent upgrade', async () => verifyUpgradeRestart(serial, second));
  await t.test('Chrome with Cloud authentication', async t => {
    copyFileSync(versions[0], feed);
    const { host, adminAuth, adminEmail, adminPassword } = await startCloudWithSuperadmin(t, {
      adminPassword: randomSecret() + '!Aa',
      hostOpts: { env: kit.options.env, extraArgs: ['--web-dist', webDist] },
    });
    await seed(kit, host, feed, adminAuth);
    const browser = await chromium.launch({
      headless: true, ...(process.env.CHROME_BIN ? { executablePath: process.env.CHROME_BIN } : { channel: 'chrome' }),
    });
    try {
      const page = await browser.newPage();
      await page.goto(host.url);
      await page.locator('input[name=email]').fill(adminEmail);
      await page.locator('input[name=password]').fill(adminPassword);
      await page.getByTestId('host-login-submit').click();
      await verify(page, (method, path, json) => host.json(method, path, { auth: adminAuth, json }), feed, versions, nextAgent);
    } finally { await browser.close(); }
  });

  await t.test('Electron with Desktop IPC', async () => {
    copyFileSync(versions[0], feed);
    const host = await startHost(kit.options);
    try { await seed(kit, host, feed); } finally { await host.stop({ keepDirs: true }); }
    const { PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot, FONTCONFIG_FILE } = process.env;
    const { workspaceDir, dataDir } = kit.options;
    const app = await _electron.launch({
      executablePath: createRequire(join(desktop, 'package.json'))('electron'),
      args: [join(desktop, 'dist/main.js'), '--user-data-dir=' + join(kit.stage, 'profile')],
      cwd: workspaceDir,
      env: {
        ...kit.options.env, PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot, FONTCONFIG_FILE, ZDOTDIR: kit.stage,
        AGISTACK_WORKSPACE: workspaceDir, AGISTACK_ALLOWED_WORKSPACE_ROOTS: workspaceDir,
        AGISTACK_DATA_DIR: dataDir, AGISTACK_HOST_BIN: assertBinaryExists('host'),
        AGISTACK_WEB_DIST: webDist, AGISTACK_MODELS_DEV_OFFLINE: '1',
      },
    });
    try {
      const page = await app.firstWindow();
      await verify(page, (method, path, body) => page.evaluate(async ({ method, path, body }) => {
        const response = await fetch(path, {
          method, headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body),
        });
        if (!response.ok) throw Error(path + ' ' + response.status);
        return response.json();
      }, { method, path, body }), feed, versions, nextAgent);
    } finally { await app.close(); }
  });
});
