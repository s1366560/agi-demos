// Signed plugins running against the built Web and Electron clients.
import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import test from 'node:test';
import { DEFAULT_TIMEOUT_MS, assertBinaryExists, randomSecret, REPO_ROOT, waitUntil } from './lib/env.mjs';
import { startHost } from './lib/host_process.mjs';
import { startCloudWithSuperadmin } from './lib/scenario_helpers.mjs';
import { signedPackages } from './lib/signed_packages.mjs';

const { chromium, _electron } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');
const desktop = join(REPO_ROOT, 'apps/desktop');
const webDist = process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT, 'apps/web/dist');
const fixtureId = 'example.notes';
const alternative = 'example.compact';
const session = 'panel-session';
const draft = 'Review the changes and update the plan.';
const layout = 'agistack.rightbar';
const pluginApi = '/api/v1/plugins/';

function samplePackage(kit, id, name, slots, code) {
  const source = join(kit.stage, id);
  mkdirSync(join(source, 'ui/src'), { recursive: true });
  mkdirSync(join(source, 'locale'));
  for (const language of ['en', 'zh-CN']) {
    writeFileSync(join(source, 'locale', language + '.json'), JSON.stringify({
      meta: { title: name, description: 'Example ' + name }, ui: {},
    }));
  }
  writeFileSync(join(source, 'agistack-plugin.toml'), `
schema_version = "2.1"
id = "${id}"
name = "${name}"
version = "1.0.0"
[runtime]
kind = "declarative"
[assets]
ui_dir = "ui"
[permissions]
required = ${JSON.stringify(['ui:client_module', ...slots.map(([name]) => 'ui:slot:' + name)])}
${slots.map(([slot, component, scope, options = '']) => `
[[ui.slots]]
slot = "${slot}"
id = "${id.split('.')[1]}"
title = "${name}"
scope = "${scope}"
renderer = "client_module"
entry = "ui/client.mjs"
export_name = "${component}"
${options}
`).join('')}
`);
  writeFileSync(join(source, 'ui/src/index.tsx'), code);
  return kit.pack(id, source);
}

function samplePackages(kit) {
  const notes = samplePackage(kit, fixtureId, 'My notes', [
    ['rightbar.tab.body', 'Notes', 'session', 'tab = { locations = ["right", "bottom", "float"], keep_mounted = true }'],
    ['rightbar.tab.title', 'Title', 'session'],
    ['rightbar.guide', 'Guide', 'session'],
  ], `
    import { usePluginSdk, type PluginSlotProps } from '@agistack/plugin-ui-sdk';
    export function Notes({ sessionId }: PluginSlotProps) {
      const sdk = usePluginSdk();
      return <label data-testid="notes-body" style={{ display: 'grid', padding: 16, gap: 12 }}>
        <small style={{ color: 'var(--text-muted)' }}>{sdk.pluginId}/{sessionId}</small>
        <textarea data-testid="notes-input" aria-label="Notes" rows={8}
          style={{ width: '100%', padding: 12, resize: 'vertical', borderRadius: 8, font: 'inherit' }} />
      </label>;
    }
    export function Title() { return <span data-testid="notes-title">Notes</span>; }
    export function Guide() { return <small data-testid="notes-guide">Write notes for this session</small>; }
  `);
  // This alternative layout has no bottom slot and renders another package's tab.
  const compact = samplePackage(kit, alternative, 'Compact', [
    ['workspace.rightbar', 'Compact', 'root', 'order = 25'],
  ], `
    import { useLayoutEffect, useState } from 'react';
    import { createPortal } from 'react-dom';
    import type { PluginSlotProps, RightbarLayoutProps } from '@agistack/plugin-ui-sdk';
    export function Compact({ props }: PluginSlotProps<RightbarLayoutProps>) {
      const { bind, present, right, renderTab } = props;
      const [open, setOpen] = useState(false);
      useLayoutEffect(() => bind({
        toggleRightbar: () => setOpen(v => !v),
        toggleBottom() {}, focusTab() {}, closeTab() {}, moveTab() {},
        openTab: () => undefined, openResource: () => undefined,
      }), [bind]);
      useLayoutEffect(() => present({
        expanded: open, fullscreen: false, width: 360, bottomHeight: 0,
      }), [present, open]);
      return open && right && createPortal(<aside data-testid="compact-panel">
        {renderTab('${fixtureId}:notes', { id: 'one', revision: 1, visible: true, update() {} })}
      </aside>, right);
    }
  `);
  return { notes, compact };
}

async function seed(kit, host, auth) {
  await kit.install(host, [
    'llm-router', 'agent-runtime',
    ...(host.profile === 'desktop' ? [] : ['plan-todo', 'deliverables', 'rightbar']),
  ], auth);
  await host.createSession({ session_id: session, title: 'Panels' }, auth);
}

// Use the running desktop's install queue. Each intermediate UI must work
// without restarting Electron, even when the workspace provider arrives last.
async function installPanels(page, api, packages) {
  const sidebar = page.getByTestId('right-sidebar-host');
  const guide = sidebar.getByTestId('rightbar-guide');
  const nav = page.getByTestId('host-sidebar');
  const panels = page.getByTestId('toggle-rightbar-btn');
  const bottom = page.getByTestId('toggle-bottom-btn');
  const menu = nav.locator('[data-testid^="session-item-"] .session-action-btn').first();
  const checkMenu = async () => {
    await menu.click();
    const panel = nav.locator('.session-action-panel');
    await panel.waitFor();
    await waitUntil(async () => await panel.evaluate(el => getComputedStyle(el).position) === 'fixed',
      { label: 'signed session menu stylesheet' });
    assert.equal(await panel.evaluate(el => getComputedStyle(el).position), 'fixed');
    await page.keyboard.press('Escape');
    await panel.waitFor({ state: 'detached' });
  };
  await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
  await page.getByTestId('composer-plus-btn').waitFor();
  assert.equal(await panels.count(), 0);
  await nav.getByRole('searchbox', { name: /search sessions/i }).waitFor();
  await checkMenu();
  await install(api, packages.layout);
  await panels.click();
  await guide.waitFor();
  assert.equal(await guide.locator('button[data-testid^="rightbar-guide-"]').count(), 0);
  await install(api, packages.plan);
  await guide.getByTestId('rightbar-guide-plan').waitFor();
  assert.equal(await bottom.count(), 0);
  await install(api, packages.changes);
  await guide.getByTestId('rightbar-guide-changes').click();
  const changes = sidebar.getByTestId('rightbar-changes-tab');
  await changes.waitFor();
  await changes.getByText(/workspace plugin/i).waitFor();
  assert.equal(await guide.getByTestId('rightbar-guide-files').count(), 0);
  await install(api, packages.workspace);
  await bottom.waitFor();
  await changes.getByText(/working tree is clean/i).waitFor();
  await page.getByTestId('workspace-tree-sidebar').waitFor();
  await checkMenu();
  await sidebar.getByTestId('rightbar-tab-changes').getByRole('button', { name: /close tab/i }).click();
  await guide.getByTestId('rightbar-guide-files').waitFor();
  await panels.click();
  await sidebar.waitFor({ state: 'hidden' });
}

async function checkShell(page, container, command, expected) {
  const output = container.locator('[data-testid="pty-output"][data-status="online"]');
  await output.locator('.xterm-helper-textarea').focus();
  await page.keyboard.type(command);
  await page.keyboard.press('Enter');
  await waitUntil(async () => (await output.locator('.xterm-rows').textContent()).includes(expected), {
    label: 'PTY shell evaluated expression',
  });
}

async function install(api, archive) {
  const queued = await api('POST', pluginApi + 'install', {
    spec: archive, allow_incompatible: false, accept_risk: false,
  });
  const completed = await waitUntil(async () => {
    const task = await api('GET', pluginApi + 'tasks/' + queued.id);
    return ['done', 'failed', 'cancelled'].includes(task.status) && task;
  }, { label: 'install signed UI plugin' });
  assert.equal(completed.status, 'done', completed.error);
}

async function exercise(page, api, archives, isDesktop) {
  page.setDefaultTimeout(15000);
  const errors = [];
  page.on('pageerror', error => errors.push(error.name));
  const toggle = async (id, enabled) => {
    const state = await api('POST', pluginApi + id + '/toggle', { enabled, cascade: false });
    assert.equal(state.enabled, enabled);
  };
  const sidebar = page.getByTestId('right-sidebar-host');
  const panel = name => sidebar.getByTestId('rightbar-' + name);
  const screenshot = async name => {
    const dir = process.env.AGISTACK_E2E_SCREENSHOTS;
    if (dir) await page.screenshot({ path: join(dir, (isDesktop ? 'electron-' : 'chrome-') + name + '.png') });
  };
  const select = async name => {
    if (!await panel('guide').isVisible()) await panel('add-btn').click();
    await panel('guide-' + name).click();
  };

  await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
  await page.locator('[data-session-id="' + session + '"]').first().waitFor();
  await page.getByTestId('toggle-rightbar-btn').click();
  await panel('guide').waitFor();
  assert.equal(await panel('guide-notes').count(), 0);

  // No client rebuild or page reload between installation and first use.
  await install(api, archives.notes);
  await panel('guide-notes').getByTestId('notes-guide').waitFor();
  await screenshot('guide');
  await select('notes');
  const notes = page.getByTestId('notes-body');
  await notes.waitFor();
  assert.equal(await notes.textContent(), fixtureId + '/' + session);
  await panel('tab-notes').getByTestId('notes-title').waitFor();
  const input = page.getByTestId('notes-input');
  await input.fill(draft);
  await select('changes');
  await page.getByTestId('rightbar-changes-tab').waitFor();
  await select('plan');
  await page.getByTestId('rightbar-plan-tab').waitFor();

  await panel('fullscreen-btn').click();
  await panel('tab-plan').dragTo(panel('tab-changes'));
  const tabOrder = await sidebar.locator('[data-testid^="rightbar-tab-"]').evaluateAll(nodes =>
    nodes.map(node => node.dataset.testid));
  assert.deepEqual(tabOrder, ['rightbar-tab-notes', 'rightbar-tab-plan', 'rightbar-tab-changes']);
  await panel('split-btn').click();
  await panel('secondary-pane').waitFor();
  await panel('split-btn').click();
  await panel('secondary-pane').waitFor({ state: 'hidden' });
  await panel('fullscreen-btn').click();

  await panel('tab-notes').click({ button: 'right' });
  await screenshot('menu');
  await page.getByTestId('rightbar-move-float').click();
  const floating = page.getByTestId('rightbar-window');
  await floating.waitFor();
  assert.equal(await input.inputValue(), draft);
  const title = await floating.getByTestId('rightbar-window-title').boundingBox();
  assert.ok(title);
  const x = title.x + 50;
  const y = title.y + title.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x + 58, y + 32, { steps: 6 });
  await page.mouse.up();
  await waitUntil(async () => (await floating.boundingBox())?.x > title.x + 40, { label: 'drag floating window' });
  await screenshot('float');
  await floating.getByTestId('rightbar-dock-right').click();
  await floating.waitFor({ state: 'hidden' });
  await input.waitFor();
  assert.equal(await input.inputValue(), draft);
  await toggle(fixtureId, false);
  await notes.waitFor({ state: 'detached' });
  await panel('add-btn').click();
  assert.equal(await panel('guide-notes').count(), 0);
  await toggle(fixtureId, true);
  await select('notes');
  await notes.waitFor();
  assert.equal(await input.inputValue(), '');

  if (isDesktop) {
    await select('files');
    await page.getByTestId('rightbar-files-tab').waitFor();
    const primary = panel('primary-pane');
    const openFile = async (name, content) => {
      await primary.getByRole('button', { name, exact: true }).click();
      await primary.getByText(content, { exact: true }).waitFor();
    };
    await openFile('first.txt', 'First preview');
    await openFile('second.txt', 'Second preview');
    await openFile('first.txt', 'First preview');
    // The explorer and two file previews keep independent state.
    assert.equal(await panel('tab-files').count(), 3);
    await panel('fullscreen-btn').click();
    await panel('tab-files').filter({ hasText: 'second.txt' }).dragTo(primary, {
      targetPosition: { x: 12, y: 200 },
    });
    await panel('secondary-pane').waitFor();
    await sidebar.getByText('First preview', { exact: true }).waitFor();
    await sidebar.getByText('Second preview', { exact: true }).waitFor();
    await screenshot('files');
    await panel('split-btn').click();
    await panel('fullscreen-btn').click();
    await select('terminal');
    const bottom = page.getByTestId('rightbar-bottom');
    await bottom.getByTestId('rightbar-terminal-tab').waitFor();
    await bottom.getByTestId('terminal-create').click();
    await checkShell(page, bottom, 'a=29; echo result=$((a * 31))', 'result=899');
    await bottom.getByTestId('rightbar-tab-terminal').click({ button: 'right' });
    await page.getByTestId('rightbar-move-float').click();
    await checkShell(page, floating, 'echo result=$((a * 32))', 'result=928');
    await floating.getByTestId('rightbar-dock-bottom').click();
    await checkShell(page, bottom, 'echo result=$((a * 33))', 'result=957');
    await screenshot('terminal');
    await bottom.getByTestId('terminal-terminate').click();
    await bottom.getByTestId('terminal-terminate').waitFor({ state: 'detached' });
  } else {
    const viewport = page.viewportSize();
    await input.fill('responsive draft');
    await page.setViewportSize({ width: 390, height: 780 });
    await panel('fullscreen-btn').waitFor({ state: 'detached' });
    await input.waitFor();
    assert.equal((await sidebar.boundingBox()).width, 390);
    await screenshot('narrow');
    await page.setViewportSize(viewport);
    await panel('fullscreen-btn').waitFor();
    assert.ok((await sidebar.boundingBox()).width < viewport.width);
    assert.equal(await input.inputValue(), 'responsive draft');
    await panel('add-btn').click();
    assert.equal(await panel('guide-files').count(), 0);
    assert.equal(await panel('guide-terminal').count(), 0);
  }

  await panel('collapse-btn').click();
  await sidebar.waitFor({ state: 'hidden' });
  await toggle(layout, false);
  await sidebar.waitFor({ state: 'detached' });
  await page.getByTestId('toggle-rightbar-btn').waitFor({ state: 'detached' });
  await page.getByTestId('composer-plus-btn').waitFor();
  const button = page.getByTestId('toggle-rightbar-btn');
  if (!isDesktop) {
    await install(api, archives.compact);
    await button.click();
    const compact = page.getByTestId('compact-panel');
    await compact.getByTestId('notes-body').waitFor();
    assert.equal(await notes.textContent(), fixtureId + '/' + session);
    await toggle(alternative, false);
    await compact.waitFor({ state: 'detached' });
    await button.waitFor({ state: 'detached' });
  }
  await toggle(layout, true);
  await button.waitFor();
  await button.click();
  await sidebar.waitFor();
  await panel('collapse-btn').click();
  await sidebar.waitFor({ state: 'hidden' });
  assert.deepEqual(errors, []);
}

test('signed workspace panels accept live contributions and release them on disable', { timeout: Math.max(480000, 6 * DEFAULT_TIMEOUT_MS) }, async t => {
  const kit = signedPackages();
  t.after(kit.cleanup);
  const archives = samplePackages(kit);
  await t.test('Chrome with Cloud authentication', async t => {
    const { host, adminAuth, adminEmail, adminPassword } = await startCloudWithSuperadmin(t, {
      adminPassword: randomSecret() + '!Aa',
      hostOpts: { env: kit.options.env, extraArgs: ['--web-dist', webDist] },
    });
    await seed(kit, host, adminAuth);
    const browser = await chromium.launch({
      headless: true, ...(process.env.CHROME_BIN ? { executablePath: process.env.CHROME_BIN } : { channel: 'chrome' }),
    });
    try {
      const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, locale: 'en-US' });
      await page.goto(host.url);
      await page.getByTestId('host-login-email').fill(adminEmail);
      await page.getByTestId('host-login-password').fill(adminPassword);
      await page.getByTestId('host-login-submit').click();
      await exercise(page, (method, path, json) => host.json(method, path, { auth: adminAuth, json }), archives, false);
    } finally { await browser.close(); }
  });

  await t.test('Electron with Desktop IPC and a real PTY', async () => {
    const seedHost = await startHost(kit.options);
    try { await seed(kit, seedHost); } finally { await seedHost.stop({ keepDirs: true }); }
    const packages = {
      layout: kit.pack('rightbar'), plan: kit.pack('plan-todo'),
      changes: kit.pack('deliverables'), workspace: kit.pack('dev-workspace'),
    };
    const { PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot, FONTCONFIG_FILE } = process.env;
    const { workspaceDir, dataDir } = kit.options;
    writeFileSync(join(workspaceDir, 'first.txt'), 'First preview');
    writeFileSync(join(workspaceDir, 'second.txt'), 'Second preview');
    const launch = () => _electron.launch({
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
    // The assertions below use English accessible names. Each Desktop launch
    // has an isolated loopback origin and can inherit a non-English OS locale.
    const englishWindow = async app => {
      const page = await app.firstWindow();
      await page.getByTestId('host-sidebar').waitFor();
      if (await page.locator('html').getAttribute('lang') !== 'en') {
        await page.evaluate(() => localStorage.setItem('agistack.locale', 'en'));
        await page.reload();
      }
      return page;
    };
    const app = await launch();
    try {
      const page = await englishWindow(app);
      const api = (method, path, body) => page.evaluate(async ({ method, path, body }) => {
        const response = await fetch(path, {
          method, headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body),
        });
        if (!response.ok) throw Error(path + ' ' + response.status);
        return response.json();
      }, { method, path, body });
      page.setDefaultTimeout(15000);
      const errors = [];
      page.on('pageerror', error => errors.push(error.message));
      await installPanels(page, api, packages);
      assert.deepEqual(errors, []);
      await exercise(page, api, archives, true);
      await page.getByTestId('toggle-rightbar-btn').click();
      const panel = page.getByTestId('right-sidebar-host');
      if (!await panel.getByTestId('rightbar-guide').isVisible()) {
        await panel.getByTestId('rightbar-add-btn').click();
      }
      await panel.getByTestId('rightbar-settings-btn').click();
      await panel.getByRole('button', { name: 'Hide Plan' }).click();
      await panel.getByRole('button', { name: 'Done' }).click();
      await panel.getByTestId('rightbar-guide-files').click();
      await panel.getByRole('button', { name: 'first.txt', exact: true }).click();
      await panel.getByText('First preview', { exact: true }).waitFor();
    } finally { await app.close(); }

    // A new localhost port starts with empty browser storage.
    const restarted = await launch();
    try {
      const page = await englishWindow(restarted);
      await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
      const panel = page.getByTestId('right-sidebar-host');
      await panel.getByText('First preview', { exact: true }).waitFor();
      await panel.getByTestId('rightbar-add-btn').click();
      await panel.getByTestId('rightbar-guide-files').waitFor();
      assert.equal(await panel.getByTestId('rightbar-guide-plan').count(), 0);
      await panel.getByTestId('rightbar-settings-btn').click();
      await panel.getByRole('button', { name: 'Show Plan' }).waitFor();
    } finally { await restarted.close(); }
  });
});
