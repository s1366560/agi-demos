const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

// Exercise the shared directory picker (including Electron's in-window picker)
// with UI actions only. Read back the host state independently after each switch.
module.exports = async function exerciseWorkspace(page, kind, workspace, api, shot, newSession) {
  const root = fs.realpathSync(workspace);
  assert(root.startsWith(fs.realpathSync(os.tmpdir()) + path.sep));
  const info = () => api(page, 'p/agistack.dev-workspace/workspace');
  const initial = await info();
  assert.equal(initial.current_root, root);
  const tree = page.getByTestId('workspace-tree-sidebar');
  const group = tree.getByTestId('ws-group-' + path.basename(root));
  // A new installation now opens a local draft. Seed a persisted conversation
  // for the export checks without sending traffic to the scripted Bot model.
  const { session_id } = await api(page, 'p/agistack.agent-runtime/sessions', {
    title: 'Workspace verification', preset_id: null, workspace_root: root,
  });
  await page.reload();
  await group.locator('.ws-group-header.current').waitFor();
  await group.getByTestId('session-item-' + session_id).locator('.ws-session-main').click();
  const actions = page.locator('.chat-topbar').getByRole('button', { name: 'Session actions' });
  await actions.click();
  const markdown = page.getByRole('link', { name: 'Export Markdown' });
  await markdown.waitFor();
  assert.match(await markdown.getAttribute('href'), /\/export\?format=md$/);
  await page.keyboard.press('Escape');
  await markdown.waitFor({ state: 'hidden' });
  assert(await actions.evaluate(button => button === document.activeElement));
  const composer = page.locator('textarea.composer-textarea').first();
  const before = await composer.inputValue();
  const draft = 'Unsent workspace verification draft';
  await composer.fill(draft);

  const folders = ['review-alpha', 'review-beta'].map(name => path.join(root, name));
  for (const folder of folders) fs.mkdirSync(folder);
  const switchVia = async button => {
    const [response] = await Promise.all([
      page.waitForResponse(r => r.url().endsWith('/agistack.dev-workspace/workspace/switch')
        && r.request().method() === 'POST'),
      button.click(),
    ]);
    assert.equal(response.status(), 200, 'Workspace switch rejected');
  };
  if (kind === 'electron') {
    await tree.getByTestId('ws-filters').click();
    await page.getByTestId('ws-browse-workspace').click();
  } else {
    await tree.getByTestId('add-workspace-btn').click();
  }
  const picker = page.getByTestId('miller-directory-modal');
  const contents = picker.locator('[aria-label="Selected directory contents"]');
  for (const folder of folders) {
    await contents.getByRole('button', { name: 'Add to list ' + path.basename(folder), exact: true }).click();
  }
  assert.equal(await picker.locator('.miller-stage-chip').count(), 2);
  await switchVia(picker.getByTestId('miller-confirm-btn'));
  await picker.waitFor({ state: 'hidden' });
  const selectedGroup = tree.getByTestId('ws-group-review-alpha');
  await selectedGroup.locator('.ws-group-header.current').waitFor();
  await selectedGroup.locator('.ws-group-switch').hover();
  await selectedGroup.getByTestId('ws-edit-review-alpha').click();
  const editor = page.getByTestId('workspace-editor');
  await editor.getByRole('button', { name: 'Remove folder from workspace review-beta', exact: true }).waitFor();
  await shot('workspace-folders');
  await page.keyboard.press('Escape');
  await editor.waitFor({ state:'hidden' });
  const selected = await info();
  assert(selected.workspace_id && Number.isInteger(selected.revision));
  assert.equal(selected.current_root, folders[0]);
  assert.deepEqual(selected.folders.map(f => f.path), folders);
  assert.deepEqual(selected.folders.map(f => f.is_primary), [true, false]);
  assert.equal(await composer.inputValue(), draft);

  await page.getByTestId('open-bot-workspace').click();
  const bot = page.locator('.bot-app');
  const back = bot.getByRole('button', { name: 'Back to workbench' });
  await back.waitFor();
  const sessions = () => api(page, 'p/agistack.agent-runtime/sessions');
  const beforeMenu = await sessions();
  await newSession();
  await page.keyboard.press('Control+k');
  await page.evaluate(() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))));
  assert(await back.isVisible());
  assert.deepEqual(await sessions(), beforeMenu, 'Background menu changed sessions');
  await back.click();
  await bot.waitFor({ state: 'hidden' });
  assert.equal(await composer.inputValue(), draft);
  await switchVia(group.locator('.ws-group-switch'));
  await group.locator('.ws-group-header.current').waitFor();
  const restored = await info();
  assert.equal(restored.workspace_id, initial.workspace_id);
  assert(restored.revision > selected.revision);
  assert.equal(restored.current_root, initial.current_root);
  assert.deepEqual(restored.folders, initial.folders);
  assert.equal(await composer.inputValue(), draft);
  await composer.fill(before);
  const beforeNew = await sessions();
  await newSession();
  await page.getByTestId('environment-workspace').waitFor();
  assert.deepEqual(await sessions(),beforeNew, 'New draft created an empty server session');
  console.log(kind, 'Multi-root switch, stable revisions, draft preservation and active menu dispatch verified.');
};
