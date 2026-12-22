// Run against the production SPA and a fresh Cloud host. No persisted browser profile.
import assert from 'node:assert/strict';
import { mkdir, realpath, writeFile } from 'node:fs/promises';
import path from 'node:path';
import test from 'node:test';

import { createRequire } from 'node:module';
import { chromium, _electron as electron } from 'playwright-core';
import { startHost } from '../../../tests/e2e/lib/host_process.mjs';
import { build } from 'vite';
import { pluginPreset } from '@agistack/plugin-bundler';
import { exerciseSettings } from './settings-client.mjs';
import { exerciseWorkspace } from './workspace-client.mjs';
import { assertGuestBoundary, guestSelector } from '../../../tests/e2e/lib/plugin_frames.mjs';
import { exercisePendingView, seedPendingView } from '../../../tests/e2e/lib/pending_frame.mjs';
import { DEFAULT_TIMEOUT_MS, waitUntil, createEphemeralDirs, randomSecret, REPO_ROOT } from '../../../tests/e2e/lib/env.mjs';
import { signedPackages } from '../../../tests/e2e/lib/signed_packages.mjs';
import { installLocalPluginAndWait, startCloudWithSuperadmin } from '../../../tests/e2e/lib/scenario_helpers.mjs';

const kit = signedPackages();
test.after(kit.cleanup);
const packages = ['llm-router', 'agent-runtime', 'tools-workspace', 'plan-todo', 'bot-agent-bridge', 'bot'];
// No backend is implicitly installed on a fresh profile. Build once before
// either isolated browser starts so compilation does not spend its UI timeout.
test.before(() => {
  for (const plugin of [...packages, 'dev-workspace']) kit.pack(plugin);
});

const id = 'browser.demo';
const webDist = process.env.AGISTACK_WEB_DIST ?? path.join(REPO_ROOT, 'apps/web/dist');

// The desktop seed and Cloud login must use the same isolated model as the UI.
function localModelEnv() {
  const env = { LLM_PROVIDER: 'local', LLM_MODEL: 'echo' };
  for (const name of Object.keys(process.env)) {
    if (name.endsWith('_API_KEY')) env[name] = null;
  }
  return env;
}

async function buildFixture(root) {
  const src = path.join(root, 'src');
  await mkdir(src, { recursive: true });
  await writeFile(path.join(src, 'index.tsx'), `
    import React, { useState } from 'react';
    import { usePluginSdk } from '@agistack/plugin-ui-sdk';
    import './style.css';

    const part = await import('./chunk');
    export function Badge() {
      const [value] = useState(part.value);
      const sdk = usePluginSdk();
      const shared = useState === window.__AGISTACK_SHARED__.react.useState;
      return React.createElement('span', { id: 'browser-fixture', className: 'plugin-style-test' },
        [sdk.pluginId, value, shared].join(':'));
    }
  `);
  await writeFile(path.join(src, 'chunk.ts'), "export const value = 'relative-import';");
  await writeFile(path.join(src, 'style.css'), '.plugin-style-test { letter-spacing: 3.125px; }');
  const options = pluginPreset({ pluginId: id, root });
  await build({ ...options, configFile: false, logLevel: 'error' });
  const pkg = path.join(root, 'dist');
  await writeFile(path.join(pkg, 'agistack-plugin.json'), JSON.stringify({
    schema_version: '2.1', id, version: '1.0.0', name: 'Browser fixture',
    runtime: { kind: 'declarative' }, assets: { ui_dir: 'ui' },
    settings: { placement: 'plugin', category: 'fixture', defaults: {caption:'original'},
      schema: {type:'object',properties:{caption:{type:'string',title:'Caption'}}} },
    permissions: { required: ['ui:client_module', 'ui:slot:header.actions'] },
    ui: { isolation: 'sandbox', slots: [{ id: 'badge', title: 'Test', slot: 'header.actions', renderer: 'client_module',
      entry: 'ui/client.mjs', export_name: 'Badge', scope: 'root' }] },
  }));
  return pkg;
}

async function checkBadge(page) {
  const frame = page.locator(guestSelector(id,'header.actions')).first();
  const badge = frame.contentFrame().locator('#browser-fixture');
  await badge.waitFor({state:'attached',timeout:15000});
  assert.equal(await badge.textContent(), 'browser.demo:relative-import:true');
  await assertGuestBoundary(badge);
  await waitUntil(async () => await badge.evaluate(el=>getComputedStyle(el).letterSpacing)==='3.125px',
    {label:'isolated fixture styles'});
  assert.equal(await page.locator('#browser-fixture').count(),0);
  return frame;
}

async function inspectDevelopmentPackage(page, pkg, profile) {
  await page.getByTestId('nav-host:plugins').click({ timeout: 12000 });
  const panel = page.getByTestId('plugins-panel');
  await panel.getByTestId('details-agistack.plan-todo').click({timeout:5000});
  assert.equal(await panel.getByTestId('edit-config-agistack.plan-todo').count(), 0);
  await panel.getByTestId('details-' + id).click({timeout:5000});
  await panel.getByTestId('edit-config-' + id).click({timeout:5000});
  const form = page.getByTestId('schema-settings-' + id);
  await form.getByLabel('Caption').fill('Configured');
  const saved = page.waitForResponse(res => new URL(res.url()).pathname.endsWith('/plugins/' + id + '/config')
    && res.request().method() === 'PUT', {timeout:5000});
  await form.getByRole('button', {name:'Save Settings'}).click();
  const response = await saved;
  assert.equal(response.status(), 200);
  const body = response.request().postDataJSON();
  assert.ok(Number.isSafeInteger(body.expected_revision) && Number.isSafeInteger(body.expected_patch_revision));
  if (profile === 'cloud') assert.equal((await response.json()).applied, false);
  await form.getByRole('status').waitFor({timeout:5000});
  await page.keyboard.press('Escape');
  await panel.getByTestId('edit-config-' + id).click({timeout:5000});
  await form.getByLabel('Caption').waitFor({timeout:5000});
  assert.equal(await form.getByLabel('Caption').inputValue(), 'Configured');
  await page.keyboard.press('Escape');
  // Saving a plugin changes the profile version used by the next lifecycle operation.
  const toggle = page.waitForResponse(res => new URL(res.url()).pathname.endsWith('/plugins/' + id + '/toggle')
    && res.request().method() === 'POST', {timeout:5000});
  await panel.getByTestId('toggle-plugin-' + id).click({timeout:5000});
  if (profile === 'desktop') {
    const confirm = page.getByRole('dialog', {name: 'Disable Browser fixture?'});
    await confirm.getByRole('button', {name: 'Disable', exact: true}).click();
  }
  const toggled = await toggle;
  assert.equal(toggled.status(), 200);
  assert.equal(toggled.request().postDataJSON().expected_patch_revision, body.expected_patch_revision + 1);
  assert.equal((await toggled.json()).enabled, profile === 'cloud');
  await panel.getByText('Custom Install', { exact: true }).click();
  const spec = panel.getByLabel('Custom plugin spec or local path');
  const inspect = panel.getByRole('button', { name: 'Preflight Inspect' });
  await spec.fill(pkg);
  await inspect.click();
  const preview = panel.getByTestId('custom-inspect-preview');
  await preview.getByText('Unsigned package', { exact: true }).waitFor({ timeout: 10000 });
  const install = preview.getByRole('button', { name: 'Accept Risk & Install' });
  assert.ok(await install.isDisabled());
  const consent = preview.getByRole('checkbox', { name: /Accept development risk/ });
  if (profile === 'desktop') {
    await consent.check();
    assert.ok(await install.isEnabled());
    await consent.uncheck();
    assert.ok(await install.isDisabled());
  } else {
    assert.equal(await consent.count(), 0);
    assert.match(await preview.getByRole('alert').textContent(), /requires a trusted publisher/);
  }
  return { spec, inspect, preview };
}

test('Cloud JWT login loads a real code-split slot with shared React, scoped CSS and live disable', { timeout: Math.max(90000, 3 * DEFAULT_TIMEOUT_MS) }, async t => {
  const dirs = await createEphemeralDirs('agistack-browser-');
  t.after(() => dirs.cleanup());
  const pkg = await buildFixture(dirs.rootDir);
  const { host, adminAuth, adminEmail, adminPassword, cleanup } = await startCloudWithSuperadmin(t, {
    adminPassword: randomSecret(), hostOpts: { env: localModelEnv(), extraArgs: ['--web-dist', webDist] },
  });
  await kit.install(host, packages, adminAuth);
  await seedPendingView(kit,host,adminAuth);
  const task = await installLocalPluginAndWait(host, kit.pack(id, pkg, { prebuilt: true }), {
    auth: adminAuth, acceptRisk: false,
  });
  assert.equal(task.status, 'done', task.error);
  const executablePath = process.env.CHROME_BIN || (process.platform === 'darwin'
    ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' : undefined);
  const browser = await chromium.launch({
    headless: true, ...(executablePath ? { executablePath } : { channel: 'chrome' }),
  });
  cleanup.add(() => browser.close());
  const page = await browser.newPage();
  const assetPaths = new Set();
  const failures = [];
  page.on('response', response => {
    const { pathname } = new URL(response.url());
    if (pathname.startsWith('/api/v1/plugins/' + id + '/modules/')) assetPaths.add(pathname);
    if (response.status() >= 400 && (pathname.includes('/modules/') || pathname.includes('boot-graph'))) {
      failures.push([pathname, response.status()]);
    }
  });
  const documentResponse = await page.goto(host.url);
  const policy = await documentResponse.headerValue('content-security-policy');
  const nonce = await page.locator('meta[property="csp-nonce"]').evaluate(meta => meta.nonce);
  assert.ok(nonce && policy?.includes(`'nonce-${nonce}'`), 'expected the host to bind the Vite nonce');
  assert.ok(await page.locator('script:not([src])').evaluateAll(
    (scripts, expected) => scripts.length > 0 && scripts.every(script => script.nonce === expected),
    nonce,
  ), 'the inline startup script and import map must use the document nonce');
  await page.locator('input[name=email]').fill(adminEmail);
  await page.locator('input[name=password]').fill(adminPassword);
  await page.getByTestId('host-login-submit').click();
  const frame = await checkBadge(page);
  await exercisePendingView(page);
  const outsideSpacing = await page.evaluate(() => {
    const outside = document.createElement('span');
    outside.className = 'plugin-style-test';
    document.body.append(outside);
    return getComputedStyle(outside).letterSpacing;
  });
  assert.notEqual(outsideSpacing, '3.125px');
  assert.deepEqual(failures, []);
  assert.ok([...assetPaths].filter(p => /\.m?js$/.test(p)).length >= 2, 'expected a separate JS chunk');
  const ticket = (await page.context().cookies()).find(c => c.name === 'agistack_modules');
  assert.ok(ticket?.httpOnly && ticket.sameSite === 'Strict');
  const entry = [...assetPaths].find(p => p.endsWith('/client.mjs'));
  assert.ok(entry);
  const result = await host.json('POST', '/api/v1/plugins/' + id + '/toggle', {
    auth: adminAuth, json: { enabled: false, cascade: false },
  });
  assert.equal(result.enabled, false);
  await frame.waitFor({ state: 'detached', timeout: 8000 });
  assert.equal(await page.locator('head link[data-plugin="browser.demo"]').count(), 0);
  const status = await page.evaluate(async url => (await fetch(url, { cache: 'no-store' })).status, entry);
  assert.equal(status, 404);
  await exerciseSettings(page);
  const { spec, inspect, preview } = await inspectDevelopmentPackage(page, pkg, 'cloud');
  await spec.fill(path.join(host.dataDir, 'profiles/cloud/installed', id));
  await inspect.click();
  await preview.getByText('Trusted publisher', { exact: true }).waitFor({ timeout: 10000 });
  assert.match(await preview.textContent(), /Inspection SHA-256 [a-f0-9]{64}/);
  assert.ok(await preview.getByRole('button', { name: 'Install', exact: true }).isEnabled());
});

test('Electron edits workspace folders atomically, restores session checkouts and verifies plugin consent and IPC', {timeout: Math.max(90000, 3 * DEFAULT_TIMEOUT_MS)}, async t => {
  const dirs = await createEphemeralDirs('agistack-electron-');
  t.after(() => dirs.cleanup());
  const desktop = path.join(REPO_ROOT, 'apps/desktop');
  const pkg = await buildFixture(dirs.rootDir);
  const secondary = path.join(await realpath(dirs.workspaceDir), 'secondary-project');
  await mkdir(secondary);
  const workspace = '/api/v1/p/agistack.dev-workspace/workspace';
  const seed = await startHost({
    profile: 'desktop', dataDir: dirs.dataDir, workspaceDir: dirs.workspaceDir, env: localModelEnv(),
  });
  try {
    await kit.install(seed, ['dev-workspace', ...packages]);
    await seedPendingView(kit,seed);
    const current = await seed.json('GET', workspace);
    const snapshot = await seed.json('POST', workspace + '/folders', {
      json: { path: secondary, revision: current.revision },
    });
    assert.equal(snapshot.folders.length, 2);
    const task = await installLocalPluginAndWait(seed, pkg);
    assert.equal(task.status, 'done', task.error);
  } finally {
    await seed.stop({ keepDirs: true });
  }
  const { PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot, FONTCONFIG_FILE } = process.env;
  const app = await electron.launch({
    executablePath: createRequire(path.join(desktop, 'package.json'))('electron'),
    args: [path.join(desktop, 'dist/main.js'), '--user-data-dir=' + path.join(dirs.rootDir,'profile')],
    cwd: dirs.workspaceDir,
    env: {
      PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot, FONTCONFIG_FILE,
      HOME: dirs.rootDir, ZDOTDIR: dirs.rootDir,
      AGISTACK_WORKSPACE: dirs.workspaceDir,
      AGISTACK_ALLOWED_WORKSPACE_ROOTS: dirs.workspaceDir,
      AGISTACK_DATA_DIR: dirs.dataDir,
      AGISTACK_HOST_BIN: process.env.AGISTACK_HOST_BIN || path.join(REPO_ROOT, 'target/debug/agistack-host'),
      AGISTACK_WEB_DIST: webDist,
      LLM_PROVIDER: 'local', LLM_MODEL: 'echo',
      AGISTACK_MODELS_DEV_OFFLINE: '1',
    },
  });
  try {
    const page = await app.firstWindow();
    await checkBadge(page);
    assert.equal(await page.evaluate(() => Notification.permission), 'denied',
      'renderer notifications cannot bypass the host bell');
    assert.equal(await page.evaluate(() => Notification.requestPermission()), 'denied');
    await exercisePendingView(page);
    assert.ok(await page.evaluate(() => Boolean(window.agistackDesktop) && typeof window.require === 'undefined'));
    await exerciseWorkspace(page, app, dirs.workspaceDir);
    await exerciseSettings(page, app);
    await inspectDevelopmentPackage(page, pkg, 'desktop');
    assert.equal(await realpath(secondary), secondary);
  } catch (error) {
    const screenshot = process.env.AGISTACK_EDITOR_SCREENSHOT || process.env.AGISTACK_SIDEBAR_SCREENSHOT ||
      process.env.AGISTACK_SELECTOR_SCREENSHOT;
    if (screenshot && app.windows().length) {
      await app.windows()[0].screenshot({path: screenshot + '.failed.png'});
    }
    throw error;
  } finally {
    await app.close();
  }
});
