import { layoutFrame, chat as chatDocument } from './plugin_frames.mjs';
// Real signed modules and clients. Only the named GETs and the attention
// snapshots below are substituted. A retry must never create a new operation.
import assert from 'node:assert/strict';
import { join } from 'node:path';
import { botSurfaces, guest } from './plugin_frames.mjs';

export async function exerciseModules(page, reload, dir, native) {
  const failures = new Set();
  const writes = [];
  const errors = [];
  const reads = new Set();
  const network = '/security/network-policy';
  const market = '/plugins/market/search';
  const changes = '/p/agistack.deliverables/changes';
  const terminal = '/p/agistack.dev-workspace/terminals';
  const bot = '/p/agistack.bot/status';
  const decisions = new Map([
    [
      '/p/agistack.orchestration/jobs',
      ['attention', [{ job_id: 'job-1', session_id: 'session-b', status: 'failed', created_at_ms: Date.now() }]],
    ],
    ['/p/agistack.workflows/workflows', ['attention', [{ run_id: 'run-1', status: 'interrupted' }]]],
    ['/p/agistack.subagent-team/status', ['failures', 1]],
  ]);
  page.on('pageerror', (err) => errors.push(err.name));
  await page.route('**/api/v1/**', async (route) => {
    const req = route.request();
    const { pathname, searchParams } = new URL(req.url());
    const path = pathname.slice('/api/v1'.length);
    if (req.method() !== 'GET') {
      if ([market, network, terminal, bot, changes].includes(path) || decisions.has(path)) writes.push(path);
      if (path === terminal && req.method() === 'POST') return route.abort('failed');
      return route.fallback();
    }
    if (failures.has(path)) return route.fulfill({ status: 503, json: { error: 'private fixture diagnostic' } });
    const snapshot = decisions.get(path);
    if (snapshot && searchParams.get('session_id') === 'session-b' && searchParams.get('view') === snapshot[0]) {
      reads.add(path);
    }
    return route.fallback();
  });
  const nav = (id) => page.getByTestId('nav-host:' + id).click();
  const chat = () => page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
  const inbox = page.locator('dialog.host-notifications');
  const bell = page.locator('.host-bell:visible').first();
  const dot = bell.locator('.host-bell-dot');
  const current = (text) => inbox.locator('section').first().locator('article').filter({ hasText: text });
  const save = async (name) => {
    if (dir) await page.screenshot({ path: join(dir, name + '.png'), scale: 'css' });
  };
  const open = async (pattern) => {
    await dot.waitFor();
    await bell.click();
    await current(pattern).waitFor();
    assert.doesNotMatch(await inbox.innerText(), /private fixture diagnostic/);
    return current(pattern).locator('button');
  };
  await reload();
  failures.add(network);
  await nav('settings');
  await page.getByTestId('settings-cat-network').click();
  await page.getByTestId('network-policy-error').waitFor();
  assert.equal(await page.getByTestId('network-save-btn').count(), 0);
  await save('settings');
  await page.getByTestId('settings-close-btn').click();
  const networkAction = await open(/network policy|网络策略/);
  failures.delete(network);
  await networkAction.click();
  await page.getByTestId('network-test-url').waitFor();
  await page.getByTestId('settings-close-btn').click();
  await dot.waitFor({ state: 'detached' });

  failures.add(market);
  await nav('plugins');
  const tab = (name) => page.getByRole('tab', { name });
  await tab(/^(Market|市场)$/).click();
  const problem = page.getByRole('alert').filter({ hasText: /load the plugin market|加载插件市场/ });
  await problem.waitFor();
  assert.equal(await dot.count(), 0);
  await tab(/^(Market|市场)$/).evaluate((node) =>
    Promise.all(node.getAnimations().map((a) => a.finished.catch(() => {}))),
  );
  await save('plugins');
  await tab(/Installed|已安装/).click();
  await problem.waitFor({ state: 'detached' });
  const marketAction = await open(/load the plugin market|加载插件市场/);
  failures.delete(market);
  await marketAction.click();
  await problem.waitFor({ state: 'detached' });
  await page.getByRole('search').waitFor();
  await chat();

  if (native) {
    failures.add(terminal);
    const toggle = chatDocument(page).getByTestId('toggle-bottom-btn');
    await toggle.click();
    await layoutFrame(page).getByTestId('rightbar-guide-terminal').click();
    const terminalView = guest(page.locator('[data-host-tab="agistack.dev-workspace:terminal"][data-host-surface="body"]'),
      'agistack.dev-workspace','rightbar.tab.body');
    const warning = terminalView.locator('.pty-feedback[role=alert]:visible');
    await warning.waitFor();
    await save('workspace');
    await toggle.click();
    await warning.waitFor({ state: 'hidden' });
    const terminalAction = await open(/load terminals|终端列表/);
    failures.delete(terminal);
    await terminalAction.click();
    const create = terminalView.getByTestId('terminal-create');
    await create.waitFor();
    await warning.waitFor({ state: 'hidden' });
    await create.click();
    await warning.filter({ hasText: 'Terminal creation is unconfirmed' }).waitFor();
    assert.ok(await create.isDisabled());
    await save('terminal-unconfirmed');
    await toggle.click();
    const verify = await open(/Terminal creation is unconfirmed/);
    const refreshed = page.waitForResponse(
      (r) => r.request().method() === 'GET' && new URL(r.url()).pathname === '/api/v1' + terminal && r.ok(),
    );
    await verify.click();
    await refreshed;
    await create.waitFor();
    await warning.waitFor({ state: 'hidden' });
    assert.ok(await create.isEnabled());
    assert.deepEqual(writes, [terminal]);
    await toggle.click();

    // The pinned tab owns a different lease than the standalone page.
    // Hidden tab feedback must focus that exact tab and never retry a write.
    failures.add(changes);
    const sidebar = layoutFrame(page).getByTestId('right-sidebar-host');
    const side = chatDocument(page).getByTestId('toggle-rightbar-btn');
    if (!await sidebar.isVisible()) await side.click();
    if (!await sidebar.getByTestId('rightbar-guide').isVisible()) await sidebar.getByTestId('rightbar-add-btn').click();
    await sidebar.getByTestId('rightbar-guide-changes').click();
    const panel = guest(page,'agistack.deliverables','rightbar.tab.body');
    const failure = panel.getByRole('alert').filter({hasText:'Could not read changes'});
    await failure.waitFor();
    await sidebar.getByTestId('rightbar-tab-changes').getByText('Changes',{exact:true}).waitFor();
    assert.equal(await dot.count(),0);
    await sidebar.getByTestId('rightbar-add-btn').click();
    await failure.waitFor({state:'hidden'});
    const restore = await open(/Could not load file changes/);
    failures.delete(changes);
    await restore.click();
    await failure.waitFor();
    await panel.getByRole('button',{name:'Retry'}).click();
    await panel.getByText(/working tree is clean/i).waitFor();
    await dot.waitFor({state:'detached'});
    await side.click();
  }

  failures.add(bot);
  const botAction = await open(/Bot sync unavailable|Bot 暂时无法同步/);
  await save('bot');
  failures.delete(bot);
  await botAction.click();
  await page.locator('dialog.standalone-view[open] .host-bell').waitFor();
  await botSurfaces(page).app.getByRole('button', { name: /Back to workbench|返回工作台/ }).click();
  await dot.waitFor({ state: 'detached' });

  // The desktop client adds the local host credential in its own network
  // layer. Let the real authenticated request finish, then substitute only
  // successful read results for this session in the isolated renderer.
  await page.addInitScript(
    (entries) => {
      const snapshots = new Map(entries);
      const request = window.fetch;
      window.fetch = async (...args) => {
        const response = await request(...args);
        if (!response.ok || !response.url || sessionStorage.getItem('end-fixture')) return response;
        const { pathname, searchParams } = new URL(response.url);
        const snapshot = snapshots.get(pathname.slice('/api/v1'.length));
        if (
          !snapshot ||
          searchParams.get('session_id') !== 'session-b' ||
          searchParams.get('view') !== snapshot[0]
        )
          return response;
        return Response.json(snapshot[1]);
      };
    },
    [...decisions],
  );
  reads.clear();
  await reload();
  const job = /background job failed|项后台任务失败/;
  const action = await open(job);
  await current(/Workflow needs attention|工作流需要检查/).waitFor();
  await current(/Subagent failure|子代理执行失败/).waitFor();
  assert.deepEqual(reads, new Set(decisions.keys()));
  assert.equal(await page.getByRole('alert').filter({ hasText: job }).count(), 0);
  await save('background');
  await action.click();
  const issue = guest(page,'agistack.orchestration').getByRole('status').filter({ hasText: job });
  await issue.waitFor();
  await save('jobs');
  // The embedded workflow has a separate document and lease. Opening its
  // notification should fetch the named run once without dispatching it.
  await chat();
  const workflow = await open(/Workflow needs attention|工作流需要检查/);
  let lookups = 0;
  const onLookup = request => {
    const url = new URL(request.url());
    if (url.pathname !== '/api/v1/p/agistack.workflows/workflows' ||
        url.searchParams.get('run_id') !== 'run-1') return;
    assert.equal(url.searchParams.get('session_id'),'session-b');
    assert.equal(request.method(),'GET');
    lookups++;
  };
  page.on('request',onLookup);
  await workflow.click();
  // run-1 only exists in the attention fixture. A failed lookup keeps it pending.
  await guest(page,'agistack.workflows').getByRole('status').filter({
    hasText:/Could not load this run in the selected session|无法在当前会话加载该运行记录/,
  }).waitFor();
  await guest(page,'agistack.workflows').getByRole('status').filter({
    hasText:/Recent failed or interrupted runs|近期失败或中断的运行/,
  }).waitFor();
  await guest(page,'agistack.workflows').getByText('run-1',{exact:false}).first().waitFor();
  await page.evaluate(() => sessionStorage.setItem('end-fixture', '1'));
  await issue.locator('..').getByRole('button').click();
  await issue.waitFor({ state: 'detached' });
  page.off('request',onLookup);
  assert.equal(lookups,1);
  await chat();
  await reload();
  await dot.waitFor({ state: 'detached' });
  assert.deepEqual(errors, []);
  assert.deepEqual(writes, native ? [terminal] : []);
}
