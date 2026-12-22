import { layoutFrame, chat, visibleInShell } from './plugin_frames.mjs';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { assertBinaryExists, REPO_ROOT } from './env.mjs';
import { assertGuestBoundary, botSurfaces, guestSelector } from './plugin_frames.mjs';

const desktop = join(REPO_ROOT, 'apps/desktop');
const { _electron } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');

export function launchSignedDesktop(kit, web) {
  const { PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot, FONTCONFIG_FILE } = process.env;
  const { workspaceDir, dataDir } = kit.options;
  return _electron.launch({
    executablePath: createRequire(join(desktop, 'package.json'))('electron'),
    args: [join(desktop, 'dist/main.js'), '--user-data-dir=' + join(kit.stage, 'profile')],
    cwd: workspaceDir,
    env: {
      ...kit.options.env, PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot, FONTCONFIG_FILE, ZDOTDIR: kit.stage,
      AGISTACK_WORKSPACE: workspaceDir, AGISTACK_ALLOWED_WORKSPACE_ROOTS: workspaceDir,
      AGISTACK_DATA_DIR: dataDir, AGISTACK_HOST_BIN: assertBinaryExists('host'),
      AGISTACK_WEB_DIST: web, AGISTACK_MODELS_DEV_OFFLINE: '1',
    },
  });
}

// A lease proves that the module was fetched. Check the actual rendered DOM
// and its origin independently, including styles and Electron bridge isolation.
export async function checkGuest(root, id, anchor, { slot, styled } = {}) {
  const selector = guestSelector(id, slot) + (slot ? '' : ':not([data-slot])');
  const element = root.locator(selector);
  const frame = root.frameLocator(selector);
  const node = anchor(frame);
  await node.waitFor();
  assert.equal(await element.getAttribute('sandbox'), 'allow-scripts allow-forms', id);
  assert.equal(await element.getAttribute('referrerpolicy'), 'no-referrer', id);
  await assertGuestBoundary(node);
  const state = await node.evaluate(() => ({
    plugin: document.getElementById('root')?.dataset.plugin,
    origin: window.origin,
    styles: [...document.querySelectorAll('style[data-plugin]')].filter(el => !!el.sheet).map(el => el.dataset.plugin),
  }));
  assert.equal(state.plugin, id);
  assert.equal(state.origin, 'null', id);
  if (styled) assert.ok(state.styles.includes(id), id);
  return element.getAttribute('data-lease');
}

export async function checkSignedSurfaces(page, bar, navigate) {
  const model = 'agistack.llm-router';
  const slot = 'composer.model-selector';
  const selector = page.frameLocator(guestSelector(model,slot));
  const trigger = selector.getByTestId('composer-model-selector');
  const menu = selector.getByTestId('composer-model-popover');
  const selectorLease = await checkGuest(page,model,frame=>frame.getByTestId('composer-model-selector'),{slot,styled:true});
  const popup = page.locator(guestSelector(model,slot) + ':popover-open');
  const catalog = page.waitForResponse(response=>new URL(response.url()).pathname === '/api/v1/p/' + model + '/catalog' && response.ok());
  await trigger.press('Enter');
  await Promise.all([menu.waitFor(),popup.waitFor(),catalog]);
  await page.keyboard.press('Escape');
  await Promise.all([menu.waitFor({state:'detached'}),popup.waitFor({state:'detached'})]);
  await trigger.click();
  await popup.waitFor();
  await selector.getByTestId('composer-model-manage-btn').click();
  const modal = page.getByTestId('settings-modal');
  const settingsLease = await checkGuest(modal,model,frame=>frame.getByTestId('llm-models-settings-panel'),{styled:true});
  assert.ok(selectorLease);
  assert.equal(settingsLease,selectorLease);
  const editor = modal.frameLocator(guestSelector(model));
  await editor.getByTestId('llm-advanced').click();
  await editor.getByTestId('llm-tab-runtime').click();
  const dirty = editor.getByTestId('llm-auto-sync');
  const before = await dirty.isChecked();
  await dirty.click();
  const close = modal.getByTestId('settings-close-btn');
  const discard = page.locator('dialog.ui-confirm-dialog[open]');
  await close.click();
  await discard.getByRole('button').first().click();
  assert.equal(await dirty.isChecked(),!before);
  await close.click();
  await discard.locator('button.danger').click();
  await modal.waitFor({state:'detached'});
  const tab = async name => {
    if (!await bar.getByTestId('rightbar-guide').isVisible()) await bar.getByTestId('rightbar-add-btn').click();
    const trigger = bar.getByTestId('rightbar-guide-' + name);
    await trigger.waitFor();
    // The new guide and the previous tab body are independent documents.
    // Wait for the shell to remove the previous body from hit testing.
    await visibleInShell(page,trigger,'layout');
    await trigger.click();
  };
  await tab('browser-live');
  await checkGuest(page, 'agistack.browser', guest => guest.getByTestId('browser-live-tab'), { slot: 'rightbar.tab.body' });
  await tab('cua-live');
  await checkGuest(page, 'agistack.cua', guest => guest.getByTestId('cua-live-tab'), { slot: 'rightbar.tab.body', styled: true });
  const changes = 'agistack.deliverables';
  await tab('changes');
  const changesLease = await checkGuest(page, changes, guest => guest.getByTestId('rightbar-changes-tab'),
    {slot:'rightbar.tab.body', styled:true});
  assert.ok(changesLease);
  await tab('files');
  const workspace = 'agistack.dev-workspace';
  const panel = name=>page.locator('[data-host-tab="'+workspace+':'+name+'"][data-host-surface=body]');
  await checkGuest(panel('files'),workspace,frame=>frame.getByTestId('rightbar-files-tab'),{slot:'rightbar.tab.body'});
  await tab('plan');
  await checkGuest(page.locator('[data-host-tab="agistack.plan-todo:plan"][data-host-surface=body]'),'agistack.plan-todo',frame=>frame.getByTestId('rightbar-plan-tab'),
    {slot:'rightbar.tab.body',styled:true});
  // Terminal opens the bottom workspace slot from the right-hand guide.
  // Exercise the signed tab without creating a terminal process.
  await tab('terminal');
  const bottom = layoutFrame(page).getByTestId('rightbar-bottom');
  await checkGuest(panel('terminal'),workspace,frame=>frame.getByTestId('rightbar-terminal-tab'),{slot:'rightbar.tab.body'});
  const toggle=chat(page).getByTestId('toggle-bottom-btn');
  await visibleInShell(page,toggle,'agent');
  await toggle.click();
  await bottom.waitFor({ state:'hidden' });
  const {header,app:bot} = botSurfaces(page);
  await assertGuestBoundary(header);
  await header.click();
  const viewLease = await checkGuest(page,'agistack.bot', frame=>frame.locator('.bot-app'), {styled:true});
  assert.ok(viewLease);
  assert.equal(await page.locator(guestSelector('agistack.bot','header.actions')).getAttribute('data-lease'),viewLease);
  await bot.getByRole('button',{name:/Back to workbench|返回工作台/}).press('Escape');
  await bot.waitFor({ state:'detached' });
  await navigate('agistack.memory-graph:memory');
  await checkGuest(page, 'agistack.memory-graph', guest =>
    guest.getByText('Save Memory (Hybrid Vector + FTS5)', { exact:false }).first(), { styled:true });
  await navigate('agistack.observability:observability');
  await checkGuest(page, 'agistack.observability', guest => guest.getByTestId('audit-binding'));
  const background = await page.locator(guestSelector('agistack.subagent-team')).elementHandle();
  await navigate('agistack.subagent-team:team');
  await checkGuest(page, 'agistack.subagent-team', guest =>
    guest.getByText('No Team DAG tasks in this session yet.', {exact:false}).first(), {styled:true});
  const team = page.frameLocator(guestSelector('agistack.subagent-team'));
  await page.getByTestId('nav-host:settings').click();
  const locale = page.getByTestId('settings-locale-select');
  await locale.selectOption('zh-CN');
  await team.locator('html[lang="zh-CN"]').getByText('当前会话暂无团队 DAG 任务。', {exact:false}).first().waitFor();
  await locale.selectOption('en');
  await team.locator('html[lang="en"]').getByText('No Team DAG tasks in this session yet.', {exact:false}).first().waitFor();
  await page.getByTestId('settings-close-btn').click();
  assert.ok(await background.evaluate(node => node.isConnected), 'Team keeps its background document');
  await background.dispose();
  await navigate('agistack.mcp:mcp');
  await checkGuest(page, 'agistack.skills-rules', guest =>
    guest.getByText('Progressive Skills',{exact:false}).first(), {slot:'workspace.resources'});
  await checkGuest(page, 'agistack.mcp', guest => guest.getByText('MCP Servers', {exact:true}));
  await navigate('agistack.orchestration:schedules');
  await checkGuest(page, 'agistack.orchestration', guest =>
    guest.getByText('New Civil-Time Schedule', {exact:false}).first(), {styled:true});
  await checkGuest(page, 'agistack.workflows', guest =>
    guest.getByText('Declarative Workflows',{exact:false}).first(), {slot:'orchestration.workflows',styled:true});
  await navigate(changes + ':changes');
  const pageLease = await checkGuest(page, changes, guest =>
    guest.getByText('Workspace Git Changes', {exact:false}).first(), {styled:true});
  assert.ok(pageLease);
  assert.notEqual(pageLease,changesLease,'Changes page and tab must not share a provider');
  await navigate('agistack.dev-workspace:terminal');
  const terminal=page.frameLocator('iframe[data-workspace-role="terminal"]');
  await terminal.getByTestId('rightbar-terminal-tab').first().waitFor();
  await terminal.getByLabel('Execd transport mode').waitFor();
}

export async function checkSettingsSurfaces(page) {
  const modal = page.getByTestId('settings-modal');
  await modal.getByTestId('settings-cat-agent-loop').click();
  await checkGuest(modal,'agistack.agent-runtime',frame=>frame.locator('.permission-controls select').first(),{styled:true});
  await modal.getByTestId('settings-cat-models').click();
  await checkGuest(modal, 'agistack.llm-router', frame=>frame.getByTestId('llm-models-settings-panel'),{styled:true});
  await modal.getByTestId('settings-cat-section:agistack.skills-rules').click();
  await checkGuest(modal, 'agistack.skills-rules', guest =>
    guest.getByText('Progressive Skills',{exact:false}).first());
  await modal.getByTestId('settings-cat-section:agistack.cloud-edge').click();
  await checkGuest(modal, 'agistack.cloud-edge', guest => guest.getByTestId('edge-refresh'));

  // Hold the write at the browser boundary. The host must keep the settings
  // frame alive through both a section change and an attempt to close it.
  const edge = modal.frameLocator(guestSelector('agistack.cloud-edge'));
  const endpoint = '**/api/v1/p/agistack.cloud-edge/cloud/connect*';
  const release = Promise.withResolvers();
  const cloudUrl = 'https://cloud.invalid';
  const respond = async route => {
    await release.promise;
    await route.fulfill({ json: { connected: true, cloud_url: cloudUrl } });
  };
  await page.route(endpoint, respond);
  try {
    await edge.getByTestId('edge-url').fill(cloudUrl);
    await edge.getByTestId('edge-token').fill('synthetic');
    await Promise.all([page.waitForRequest(endpoint), edge.getByTestId('edge-connect').click()]);
    const refresh = edge.getByTestId('edge-refresh');
    assert.equal(await refresh.isDisabled(), true);
    await modal.getByTestId('settings-cat-models').click();
    assert.equal(await refresh.isVisible(), true, 'cannot switch sections during a connection change');
    await modal.getByTestId('settings-close-btn').click();
    assert.equal(await refresh.isVisible(), true, 'cannot close settings during a connection change');
    release.resolve();
    await edge.locator('[data-testid="edge-refresh"]:enabled').waitFor();
  } finally {
    release.resolve();
    await page.unroute(endpoint, respond);
  }
}
