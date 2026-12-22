// Exercise the production Electron bridge, the signed workspace and agent
// plugins, and actual Git checkouts under a disposable desktop profile.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdir, readFile, realpath, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { assertGuestBoundary, chat, sessionList } from '../../../tests/e2e/lib/plugin_frames.mjs';

const workspace = '/api/v1/p/agistack.dev-workspace/workspace';
const trees = '/api/v1/p/agistack.dev-workspace/worktrees';
const sessions = '/api/v1/p/agistack.agent-runtime/sessions';

function read(page, url) {
  return page.evaluate(async url => {
    const response = await fetch(url);
    if (!response.ok) throw new Error(url + ' HTTP ' + response.status);
    return response.json();
  }, url);
}

async function editInactiveWorkspace(page, root) {
  const sidebar = sessionList(page).getByTestId('workspace-tree-sidebar');
  const before = await read(page, workspace);
  const original = before.workspaces.find(w => w.primary_root === root);
  assert.notEqual(before.workspace_id, original.workspace_id);
  const group = sidebar.getByTestId('ws-group-' + original.name);
  const editor = sessionList(page).getByTestId('workspace-editor');
  const name = editor.getByTestId('workspace-name-input');
  const remove = editor.getByRole('button', {
    name: /^(Remove folder from workspace|从工作区移除文件夹) secondary-project$/,
  });
  const mutations = [];
  const observe = req => {
    const pathname = new URL(req.url()).pathname;
    if (pathname.startsWith(workspace + '/') && req.method() !== 'GET') {
      mutations.push([req.method(), pathname]);
    }
  };
  page.on('request', observe);
  const search = sidebar.getByRole('searchbox');
  assert.equal(await search.isVisible(), false);
  await sidebar.getByTestId('ws-search').click();
  await search.waitFor();
  await sidebar.getByTestId('ws-search').click();
  await search.waitFor({state: 'hidden'});
  const picker = sessionList(page).getByTestId('miller-directory-modal');
  await sidebar.getByTestId('ws-filters').click();
  await sessionList(page).getByTestId('ws-browse-workspace').click();
  await picker.waitFor();
  await page.keyboard.press('Escape');
  await picker.waitFor({state:'hidden'});
  // The desktop package also provides the localized workspace controls.
  await page.getByTestId('nav-host:settings').click();
  const settings = page.getByTestId('settings-modal');
  await settings.getByTestId('settings-locale-select').selectOption('zh-CN');
  await settings.getByTestId('theme-card-dark').click();
  await settings.getByTestId('settings-cat-workspace').click();
  await settings.getByTestId('schema-settings-agistack.tools-workspace')
    .locator('[data-setting=docker_image]').waitFor();
  await page.keyboard.press('Escape');
  await settings.waitFor({state:'hidden'});
  await sidebar.getByText('工作区', {exact:true}).waitFor();
  assert.ok(await sidebar.evaluate(el => el.scrollWidth <= el.clientWidth));
  if (process.env.AGISTACK_SIDEBAR_SCREENSHOT) {
    await chat(page).getByTestId('agent-timeline').hover();
    await sidebar.screenshot({path: process.env.AGISTACK_SIDEBAR_SCREENSHOT, animations:'disabled'});
  }
  const open = async () => {
    await group.locator('.ws-group-switch').hover();
    await group.getByTestId('ws-edit-' + original.name).click();
    await editor.waitFor();
    assert.equal(await name.inputValue(), original.name);
    assert.ok(await name.evaluate(input => input === document.activeElement));
    await editor.getByRole('heading', { name: '编辑工作区' }).waitFor();
    await remove.waitFor();
    assert.ok(await editor.evaluate(el => el.scrollWidth <= el.clientWidth));
  };

  // The nested picker only stages folders. Cancelling discards all edits.
  await mkdir(path.join(root, 'docs'));
  await open();
  assert.equal(await editor.getByTestId('workspace-save').isDisabled(), true);
  await name.fill('Unsaved changes');
  await editor.getByTestId('ws-browse-folders').click();
  await picker.waitFor();
  await page.keyboard.press('Escape');
  await picker.waitFor({state:'hidden'});
  assert.equal(await name.inputValue(), 'Unsaved changes');
  await editor.getByTestId('ws-browse-folders').click();
  await picker.locator('[aria-label="Selected directory contents"]')
    .getByRole('button', {name: /^(Add to list|加入列表) docs$/}).click();
  await picker.getByTestId('miller-confirm-btn').click();
  await picker.waitFor({state:'hidden'});
  const docs = editor.getByRole('button', {name: /^(Remove folder from workspace|从工作区移除文件夹) docs$/});
  await docs.waitFor();
  assert.equal(await name.inputValue(), 'Unsaved changes');
  await remove.click();
  await remove.waitFor({state:'hidden'});
  await page.keyboard.press('Escape');
  await editor.waitFor({state:'hidden'});
  assert.deepEqual(await read(page, workspace), before);
  assert.deepEqual(mutations, []);

  // A rename and removal are a single versioned update to the inactive profile.
  await open();
  assert.equal(await docs.count(), 0);
  const renamed = '发布计划';
  await name.fill(renamed);
  if (process.env.AGISTACK_EDITOR_SCREENSHOT) {
    await editor.getByRole('heading').click();
    await page.screenshot({path: process.env.AGISTACK_EDITOR_SCREENSHOT, animations:'disabled', scale:'css'});
  }
  await remove.click();
  await remove.waitFor({state:'hidden'});
  assert.deepEqual(mutations, []);
  const [saved] = await Promise.all([
    page.waitForResponse(res => res.request().method() === 'PUT' &&
      new URL(res.url()).pathname === workspace + '/folders'),
    editor.getByTestId('workspace-save').click(),
  ]);
  assert.equal(saved.status(), 200);
  assert.deepEqual(saved.request().postDataJSON(), {
    workspace_root: root, revision: before.revision, name: renamed, folders: [root],
  });
  await editor.waitFor({state:'hidden'});
  const updated = sidebar.getByTestId('ws-group-' + renamed);
  await updated.waitFor();
  const after = await read(page, workspace);
  assert.deepEqual(mutations, [['PUT', workspace + '/folders']]);
  page.off('request', observe);
  assert.equal(after.workspace_id, before.workspace_id);
  assert.equal(after.current_root, before.current_root);
  assert.deepEqual(after.folders, before.folders);
  assert.equal(after.revision, before.revision + 1);
  const edited = after.workspaces.find(w => w.workspace_id === original.workspace_id);
  assert.equal(edited.name, renamed);
  assert.deepEqual(edited.folders.map(f => f.path), [root]);
  return updated;
}

async function repositories(directory) {
  const root = await realpath(directory);
  const client = path.join(root, 'frontend');
  const server = path.join(root, 'backend');
  const notes = path.join(root, 'notes');
  const linked = path.join(root, 'frontend-review');
  const git = (cwd, ...args) => execFileSync('git', ['-c', 'core.hooksPath=/dev/null', ...args], {
    cwd, encoding: 'utf8', env: { HOME: root, PATH: process.env.PATH, GIT_CONFIG_NOSYSTEM: '1' },
  }).trim();
  await mkdir(notes);
  for (const dir of [client, server]) {
    await mkdir(dir);
    git(dir, 'init', '-q', '-b', 'main');
    await writeFile(path.join(dir, 'README.md'), 'Project\n');
    git(dir, 'add', 'README.md');
    git(dir, '-c', 'user.name=Test', '-c', 'user.email=test@example.com', 'commit', '-qm', 'initial');
  }
  git(client, 'worktree', 'add', '-q', '-b', 'review/ui', linked);
  git(server, 'branch', 'release');
  await writeFile(path.join(server, 'README.md'), 'Keep these local changes\n');
  return { client, server, notes, linked, git };
}

export async function exerciseWorkspace(page, app, directory) {
  const { client, server, notes, linked, git } = await repositories(directory);
  page.setDefaultTimeout(10000);
  await app.evaluate(({BrowserWindow}) => BrowserWindow.getAllWindows()[0].setContentSize(1280, 860));
  await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
  await sessionList(page).getByTestId('workspace-tree-sidebar').waitFor();
  const environment = page.frameLocator('iframe[data-workspace-role="selector"]').getByTestId('workspace-environment');
  await assertGuestBoundary(environment);
  await assertGuestBoundary(sessionList(page).getByTestId('workspace-tree-sidebar'));
  const panel = environment.getByRole('dialog');
  const composer = chat(page).locator('textarea.composer-textarea');
  const list = () => read(page, sessions);
  const writes = [];
  const isUpload = pathname => pathname.startsWith(sessions + '/') && pathname.endsWith('/attachments');
  const observe = request => {
    const pathname = new URL(request.url()).pathname;
    if (request.method() === 'POST' && ([sessions, trees].includes(pathname) || isUpload(pathname))) {
      writes.push(pathname);
    }
  };
  page.on('request', observe);
  const errors = [];
  const onError = error => errors.push(error.name);
  page.on('pageerror', onError);
  const responseFor = pathname => page.waitForResponse(res =>
    res.request().method() === 'POST' && new URL(res.url()).pathname === pathname);
  const group = sessionList(page).getByTestId('ws-group-frontend');
  // Replace only the native OS dialog. The click, IPC, batch request, and
  // mounted folders all use the installed app's actual implementation.
  const choose = paths => app.evaluate(({dialog}, paths) => {
    const original = dialog.showOpenDialog;
    dialog.showOpenDialog = async (...args) => {
      dialog.showOpenDialog = original;
      const {properties} = args.at(-1);
      if (!properties.includes('openDirectory') || !properties.includes('multiSelections')) {
        throw new Error('The workspace picker must support multiple directories');
      }
      return {canceled: false, filePaths: paths};
    };
  }, paths);
  await choose([client, server, notes]);
  const [switched] = await Promise.all([
    responseFor(workspace + '/switch'), sessionList(page).getByTestId('add-workspace-btn').click(),
  ]);
  assert.equal(switched.status(), 200);
  assert.deepEqual(switched.request().postDataJSON().folders, [client, server, notes]);
  const profile = await switched.json();
  assert.deepEqual(profile.folders.map(f => f.path), [client, server, notes]);
  await group.locator('.ws-group-header.current').waitFor();
  await sessionList(page).getByTestId('ws-new-session').click();
  const targets = environment.getByTestId('environment-git');
  const newBranch = panel.getByRole('textbox', {name: /New branch|新建分支/});
  const base = panel.getByLabel(/Base branch|基准分支/);
  const done = panel.getByRole('button', { name: /^(Done|完成)$/ });
  await targets.click();
  await panel.getByLabel('Worktree · frontend').selectOption(linked);
  const branch = name => panel.getByLabel(new RegExp('^(Branch|分支) · ' + name + '$'));
  assert.equal(await branch('frontend').inputValue(), 'refs/heads/review/ui');
  await branch('backend').selectOption('new');
  await newBranch.fill('feature/api');
  await base.selectOption('refs/heads/release');
  await panel.getByRole('button', {name: /^(Set as primary folder|设为主目录) · backend$/}).click();
  assert.equal(await panel.getByRole('checkbox', {name: 'notes'}).isChecked(), true);
  assert.equal(await panel.getByRole('combobox', {name:/notes/}).count(), 0);
  assert.equal(await panel.getByLabel('Worktree · frontend').inputValue(), linked);
  assert.equal(await panel.getByLabel('Worktree · backend').inputValue(), 'pending');
  assert.equal(await panel.evaluate(el => el.getBoundingClientRect().bottom <= window.innerHeight &&
    el.getBoundingClientRect().left >= 0 && el.scrollWidth <= el.clientWidth), true);
  if (process.env.AGISTACK_SELECTOR_SCREENSHOT) {
    await page.screenshot({path: process.env.AGISTACK_SELECTOR_SCREENSHOT});
  }
  await done.click();
  const prompt = 'Check the API integration.';
  await composer.fill(prompt);
  assert.deepEqual(await list(), []);
  assert.deepEqual(writes, []);

  // Reload the unsent draft. No server session or worktree is needed to
  // recover the composer text, the linked checkout, or the proposed branch.
  await page.reload();
  await composer.waitFor();
  await composer.evaluate((element,value)=>new Promise((resolve,reject)=>{
    const end=performance.now()+10000;
    function verify(){
      if (element.value===value) return resolve();
      if (!element.isConnected || performance.now()>end) return reject(Error('Workspace draft failed to restore'));
      requestAnimationFrame(verify);
    }
    verify();
  }),prompt);
  await targets.click();
  assert.equal(await panel.getByLabel('Worktree · frontend').inputValue(), linked);
  assert.equal(await panel.getByLabel('Worktree · backend').inputValue(), 'pending');
  assert.equal(await newBranch.inputValue(), 'feature/api');
  assert.equal(await base.inputValue(), 'refs/heads/release');
  await done.click();
  const attachment = 'integration.txt';
  await chat(page).getByTestId('composer-plus-btn').click();
  const [chooser] = await Promise.all([
    page.waitForEvent('filechooser'),
    chat(page).getByTestId('plus-command-popover').getByRole('button', {name: /Attach file or image|上传文件或图片/}).click(),
  ]);
  await chooser.setFiles({
    name: attachment, mimeType: 'text/plain', buffer: Buffer.from('Verify the API contract.'),
  });
  await chat(page).locator('.composer-attachments').getByText(attachment, {exact:true}).waitFor();
  assert.deepEqual(await list(), []);
  assert.deepEqual(writes, []);
  assert.equal(git(server, 'branch', '--list', 'feature/api'), '');

  const [prepared, created, uploaded] = await Promise.all([
    responseFor(trees), responseFor(sessions),
    page.waitForResponse(res => res.request().method() === 'POST' && isUpload(new URL(res.url()).pathname)),
    chat(page).locator('.composer-send-btn').click(),
  ]);
  assert.equal(prepared.status(), 200);
  assert.equal(created.status(), 200);
  assert.equal(uploaded.status(), 200);
  const tree = await prepared.json();
  const { session_id } = await created.json();
  const file = await uploaded.json();
  const expectedWrites = [trees, sessions, sessions + '/' + session_id + '/attachments'];
  assert.deepEqual(writes, expectedWrites);
  assert.equal(file.session_id, session_id);
  assert.equal(file.filename, attachment);
  const request = prepared.request().postDataJSON();
  assert.equal(request.folder_root, server);
  assert.equal(request.base_ref, 'refs/heads/release');
  assert.equal(git(tree.path, 'branch', '--show-current'), 'feature/api');
  assert.equal(git(server, 'branch', '--show-current'), 'main');
  assert.equal(await readFile(path.join(server, 'README.md'), 'utf8'), 'Keep these local changes\n');
  assert.equal(await readFile(path.join(tree.path, 'README.md'), 'utf8'), 'Project\n');
  await chat(page).getByTestId('agent-timeline').getByText(/Received: Check the API integration/).first().waitFor();
  await page.reload();
  const row = group.getByTestId('session-item-' + session_id);
  await row.locator('.ws-session-main').click();
  const menuFrame = page.frameLocator('iframe[data-channel="agent-menu"]');
  await row.getByRole('button',{name:/^(Manage |管理会话 )/}).click();
  const rename = menuFrame.getByRole('button',{name:/^(Rename|重命名)$/});
  await rename.waitFor();
  await assertGuestBoundary(rename);
  await rename.click();
  await menuFrame.getByRole('textbox').waitFor();
  await menuFrame.getByRole('button',{name:/^(Cancel|取消)$/}).click();
  await page.locator('iframe[data-channel="agent-menu"]').waitFor({state:'detached'});
  const saved = await list();
  assert.equal(saved.length, 1);
  assert.equal(saved[0].workspace_binding.workspace_id, profile.workspace_id);
  assert.deepEqual(saved[0].workspace_binding.folders.map(f => [f.source_root, f.path, f.branch]), [
    [server, tree.path, 'feature/api'], [client, linked, 'review/ui'], [notes, notes, null],
  ]);
  await environment.getByTestId('environment-folders').click();
  await panel.getByText(tree.path, {exact:true}).waitFor();
  assert.equal(await panel.getByRole('combobox').count(), 0);
  await panel.getByRole('button', {name: /New chat with this setup|使用此配置新建会话/}).click();
  await chat(page).locator('.welcome-stage').waitFor();
  await targets.click();
  assert.equal(await panel.getByLabel('Worktree · backend').inputValue(), tree.path);
  assert.equal(await panel.getByLabel('Worktree · frontend').inputValue(), linked);
  assert.deepEqual(writes, expectedWrites);
  assert.equal((await list()).length, 1);
  await page.keyboard.press('Escape');
  await row.locator('.ws-session-main').click();
  await chat(page).getByTestId('agent-timeline').waitFor();
  const menu = accelerator => app.evaluate(({Menu}, accelerator) => {
    const command = Menu.getApplicationMenu().items.flatMap(item=>item.submenu?.items ?? [])
      .find(item=>item.accelerator === accelerator);
    if (!command) throw new Error('Missing menu command ' + accelerator);
    command.click();
  }, accelerator);
  const root = await realpath(directory);
  const edited = await editInactiveWorkspace(page, root);
  const batch = [root, path.join(root,'secondary-project')];
  await choose(batch);
  const [returned] = await Promise.all([responseFor(workspace + '/switch'), menu('CmdOrCtrl+O')]);
  assert.equal(returned.status(), 200);
  assert.deepEqual(returned.request().postDataJSON().folders, batch);
  await edited.locator('.ws-group-header.current').waitFor();
  await environment.getByTestId('environment-folders').click();
  await panel.getByText(tree.path, {exact:true}).waitFor();
  await page.keyboard.press('Escape');
  await menu('CmdOrCtrl+N');
  await chat(page).locator('.welcome-stage').waitFor();
  assert.equal(await composer.inputValue(), '');
  assert.equal((await list()).length,1);
  await row.locator('.ws-session-main').click();
  await chat(page).getByTestId('agent-timeline').waitFor();
  assert.deepEqual(writes, expectedWrites);
  assert.deepEqual(errors, []);
  page.off('request', observe);
  page.off('pageerror', onError);
}
