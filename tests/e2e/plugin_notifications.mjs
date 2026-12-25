import { assertGuestBoundary, chat, sessionList } from './lib/plugin_frames.mjs';
// Real signed plugins, navigation, journals and HTTP. Only the five UI lease
// failures and the interrupted event sequence in an isolated profile are injected.
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import { REPO_ROOT, assertBinaryExists, randomSecret } from './lib/env.mjs';
import { startHost } from './lib/host_process.mjs';
import { startMockLlm } from './lib/mock_llm.mjs';
import { findToolResults } from './lib/scenario_helpers.mjs';
import { signedPackages } from './lib/signed_packages.mjs';
import { exerciseModules } from './lib/module_feedback.mjs';
import { exercisePlugins } from './lib/notification_failures.mjs';
import { sampleNotices } from './lib/notice_timings.mjs';
import { allowLoopbackNetworkPolicy } from './lib/phase_mocks.mjs';

const { chromium, _electron } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');
const desktop = join(REPO_ROOT, 'apps/desktop');
const web = process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT, 'apps/web/dist');
const api = '/api/v1/p/agistack.agent-runtime';
const A = 'session-a',
  B = 'session-b',
  C = 'session-c';
const partial = 'Checks finished. The report is still being written.';
const bell = (page) => page.locator('[data-chat-slot="header"] .host-bell:visible');
const input = (page) => chat(page).locator('.composer-textarea');

function injectInterruptedTurn(dataDir) {
  // The mock returned text and a terminal receipt. Replace the final event in
  // this stopped fixture with loss of three tool results and 210 later events.
  const db = new DatabaseSync(join(dataDir, 'agistack.db'));
  try {
    const last = db
      .prepare(
        `SELECT e.* FROM session_segment_paths p JOIN segment_events e
      ON p.segment_id=e.segment_id WHERE p.session_id=? ORDER BY seq DESC LIMIT 1`,
      )
      .get(A);
    const original = JSON.parse(last.envelope_json);
    assert.equal(original.payload.type, 'turn_end');
    const { turn } = original.payload.data;
    const insert = db.prepare(`INSERT OR REPLACE INTO segment_events
      (segment_id,offset_in_segment,seq,timestamp_ms,envelope_json) VALUES (?,?,?,?,?)`);
    let i = 0;
    function push(type, data) {
      const seq = last.seq + i,
        timestamp_ms = last.timestamp_ms + i;
      const row = { seq, timestamp_ms, payload: { type, data }, generation_digest: 'fixture' };
      if (type === 'tool_result') row.surface_op = { op: 'append' };
      if (type === 'plugin_custom') row.ignorable = true;
      insert.run(last.segment_id, last.offset_in_segment + i++, seq, timestamp_ms, JSON.stringify(row));
    }
    db.exec('BEGIN');
    for (let step = 1; step <= 3; step++) {
      const id = { turn, step, call_id: 'review-call-' + step };
      push('tool_call', { ...id, name: 'write', raw_arguments: '{}' });
      push('tool_result', {
        ...id,
        is_error: true,
        content: [],
        error: { name: 'write', effect: 'unknown', code: 'TOOL_CALL_INTERRUPTED' },
      });
    }
    push('turn_end', { turn, reason: 'error' });
    for (let n = 0; n < 210; n++)
      push('plugin_custom', {
        plugin_id: 'agistack.agent-runtime',
        event_type: 'fixture.audit.v1',
        payload: { n },
      });
    db.exec('COMMIT');
  } finally {
    db.close();
  }
}

async function select(page, id) {
  await sessionList(page)
    .getByTestId('session-item-' + id)
    .locator('.session-item-hit, .ws-session-main')
    .click();
  await chat(page).locator('.session-title-chip[data-session-id="' + id + '"]').waitFor();
  await input(page).waitFor();
}

async function launchElectron(kit) {
  const { PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot } = process.env;
  const { workspaceDir, dataDir, env } = kit.options;
  const app = await _electron.launch({
    executablePath: createRequire(join(desktop, 'package.json'))('electron'),
    args: [join(desktop, 'dist/main.js'), '--user-data-dir=' + join(kit.stage, 'profile')],
    cwd: workspaceDir,
    env: {
      ...env,
      PATH,
      TMPDIR,
      LANG,
      DISPLAY,
      XAUTHORITY,
      SystemRoot,
      ZDOTDIR: kit.stage,
      AGISTACK_WORKSPACE: workspaceDir,
      AGISTACK_ALLOWED_WORKSPACE_ROOTS: workspaceDir,
      AGISTACK_DATA_DIR: dataDir,
      AGISTACK_HOST_BIN: assertBinaryExists('host'),
      AGISTACK_WEB_DIST: web,
      AGISTACK_MODELS_DEV_OFFLINE: '1',
    },
  });
  return { page: await app.firstWindow(), close: () => app.close() };
}

async function fixture(t, native, modules = false) {
  const kit = signedPackages();
  t.after(kit.cleanup);
  const mock = await startMockLlm();
  t.after(() => mock.close());
  const email = 'notices@agistack.test',
    password = 'Aa!' + randomSecret();
  const start = () =>
    startHost(
      native
        ? kit.options
        : {
            ...kit.options,
            profile: 'cloud',
            extraArgs: ['--web-dist', web],
            bootstrapAdminEmail: email,
            bootstrapAdminPassword: password,
          },
    );
  const host = await start();
  try {
    const auth = native ? undefined : { bearer: (await host.login({ email, password })).json.token };
    await kit.install(
      host,
      modules
        ? [
            'llm-router',
            'agent-runtime',
            ...(native ? ['dev-workspace', 'rightbar', 'deliverables'] : []),
            'bot',
            'orchestration',
            'workflows',
            'subagent-team',
          ]
        : ['llm-router', 'agent-runtime', 'plan-todo', 'mcp', 'skills-rules', 'subagent-team', 'bot'],
      auth,
      {notifications: modules ? ['bot','dev-workspace','deliverables','orchestration','workflows','subagent-team'] : []},
    );
    if (!native) await allowLoopbackNetworkPolicy(host, auth);
    await host.configureMockLlm(mock, { auth });
    await host.createSession({ session_id: A, title: 'Verify the report' }, auth);
    mock.enqueueTurn({ text: partial });
    await host.json('POST', api + '/sessions/' + A + '/messages', {
      auth,
      json: {
        operation_id: 'notification-test',
        message: 'Check my changes',
        attachment_ids: [],
      },
    });
    for (const id of [C, B]) await host.createSession({ session_id: id, title: id }, auth);
  } finally {
    await host.stop({ keepDirs: true });
  }
  const baseline = mock.requests.length;
  assert.ok(baseline > 0);
  const run = async (fn, observe) => {
    const started = Date.now();
    const server = native ? null : await start();
    const browser = native
      ? null
      : await chromium.launch({
          headless: true,
          ...(process.env.CHROME_BIN ? { executablePath: process.env.CHROME_BIN } : { channel: 'chrome' }),
        });
    const shell = native ? await launchElectron(kit) : null;
    const page = shell?.page ?? (await browser.newPage({ viewport: { width: 1280, height: 920 } }));
    const screenshots = process.env.AGISTACK_NOTICE_SCREENSHOTS;
    const dir = screenshots && join(screenshots, native ? 'electron' : 'chrome');
    page.setDefaultTimeout(25000);
    try {
      if (dir) await mkdir(dir, { recursive: true });
      if (!native) await page.goto(server.url);
      const startup = observe?.(page, started);
      if (native) await input(page).waitFor();
      const open = async () => {
        if (!native) {
          await page.getByTestId('host-login-email').fill(email);
          await page.getByTestId('host-login-password').fill(password);
          await page.getByTestId('host-login-submit').click();
        }
        await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
        await select(page, B);
        assert.equal(await chat(page).locator('.chat-topbar').evaluate(node=>getComputedStyle(node).display),'flex');
      };
      await open();
      if (fn === exercisePlugins || modules)
        await page.evaluate((isNative) => {
          localStorage.setItem('agistack.locale', isNative ? 'en' : 'zh-CN');
          localStorage.setItem('agistack.theme.preference', isNative ? 'light' : 'dark');
        }, native);
      await fn(
        page,
        async () => {
          await page.reload();
          await open();
        },
        dir,
        native,
        await startup,
      );
    } catch (err) {
      if (dir && !page.isClosed() && !(await page.getByTestId('host-login-password').isVisible()))
        await page.screenshot({ path: join(dir, 'failed.png'), scale: 'css' });
      throw err;
    } finally {
      await shell?.close();
      await browser?.close();
      await server?.stop({ keepDirs: true });
    }
    assert.equal(mock.requests.length, baseline, 'checking records must never ask the model');
  };
  return { run, interrupt: () => injectInterruptedTurn(kit.options.dataDir) };
}

async function review(page, _reload, dir) {
  const panel = page.locator('.host-notifications');
  const actions = panel.locator('article .notice-row button');
  await bell(page).locator('.host-bell-dot').waitFor();
  await input(page).fill('Unsent in B');
  await bell(page).click();
  await actions.nth(2).waitFor();
  assert.equal(await actions.count(), 3);
  const tree = await panel.ariaSnapshot();
  assert.equal(new Set(tree.match(/button "(?:View record|查看记录) · [^"]+"/g)).size, 3);
  assert.doesNotMatch(tree, /review-call-|notification-test|Check my changes/);
  assert.doesNotMatch(await panel.innerText(), /review-call-|notification-test|Check my changes/);
  if (dir)
    await page.screenshot({
      path: join(dir, 'pending-tools.png'),
      scale: 'css',
    });
  // Race a real delayed history read with a later user selection.
  const history = (url) => url.pathname === api + '/sessions/' + A + '/events' && url.searchParams.has('limit');
  const gate = Promise.withResolvers();
  const hold = async (route) => {
    await gate.promise;
    await route.continue();
  };
  await page.route(history, hold);
  try {
    await Promise.all([page.waitForRequest((r) => history(new URL(r.url()))), actions.first().click()]);
    await select(page, C);
    await input(page).fill('Keep C');
    const returned = page.waitForResponse((r) => history(new URL(r.url())));
    gate.resolve();
    await returned;
    assert.equal(await input(page).inputValue(), 'Keep C');
  } finally {
    gate.resolve();
    await page.unroute(history, hold);
  }
  await select(page, B);
  assert.equal(await input(page).inputValue(), 'Unsent in B');
  await bell(page).click();
  const older = page.waitForRequest((r) => history(new URL(r.url())) && r.url().includes('before_seq'));
  await actions
    .filter({ hasText: /View record|查看记录/ })
    .first()
    .click();
  await older;
  const rows = chat(page).locator('.tool-review fieldset');
  await rows.nth(2).waitFor();
  assert.equal(await rows.locator('legend').count(), 3);
  assert.equal(await chat(page).locator('.turn-result').count(), 1);
  assert.equal(await chat(page).getByText(partial, { exact: false }).count(), 1);
  assert.equal(await chat(page).getByText(/Model settings|模型设置/).count(), 0);
  assert.equal(await chat(page).locator('.tool-review fieldset[data-selected=true]').count(), 1);
  // The original execution record must be focused for keyboard inspection.
  const documentFrame = await (await page.locator('iframe[data-channel="agent"]').elementHandle()).contentFrame();
  await documentFrame.waitForFunction(() => {
    const target = document.querySelector('[data-review-target] .disclosure-header');
    const rect = target?.getBoundingClientRect();
    return target === document.activeElement && rect.top >= 0 && rect.bottom <= innerHeight;
  });
  await bell(page).locator('.host-bell-dot').waitFor({ state: 'detached' });
  for (const width of [768, 767, 1280]) {
    await page.setViewportSize({ width, height: 920 });
    await documentFrame.waitForFunction(() => {
      const row = document.querySelector('.turn-result');
      return row && row.scrollWidth <= row.clientWidth && document.body.scrollWidth <= innerWidth;
    });
  }
  assert.equal(await chat(page).locator('.tool-review select').count(), 0);
  assert.equal(await chat(page).locator('.tool-review textarea').count(), 0);
  for (const i of [0, 1]) {
    const row = rows.nth(i);
    await row.getByRole('button', { name: /Stop tracking|停止跟进/ }).click();
    await row.getByRole('button', { name: /Stop tracking|停止跟进/ }).waitFor({ state: 'detached' });
  }
  if (dir)
    await page.screenshot({
      path: join(dir, 'tool-review.png'),
      scale: 'css',
    });
  // The conversation stays selected while its fullscreen view is away.
  await page.getByTestId('nav-host:plugins').click();
  const global = page.getByTestId('host-workspace-header').locator('.host-bell:visible');
  await global.locator('.host-bell-dot').waitFor();
  await global.click();
  await actions.first().waitFor();
  // The source is re-read after each business receipt, never dismissed optimistically.
  await actions.nth(1).waitFor({state:'detached'});
  assert.equal(await actions.count(), 1);
  await actions.click();
  await chat(page).locator('.tool-review fieldset[data-selected=true]').waitFor();
  await bell(page).locator('.host-bell-dot').waitFor({ state: 'detached' });
  await select(page, B);
  await bell(page).click();
  assert.equal(await actions.count(), 1);
}

async function resume(page) {
  await bell(page).locator('.host-bell-dot').waitFor();
  await bell(page).click();
  const action = page.locator('.host-notifications article .notice-row button');
  await action.waitFor();
  assert.equal(await action.count(), 1);
  assert.equal(await page.locator('.host-notifications section').last().locator('article').count(), 0);
  await action.click();
  const selected = chat(page).locator('.tool-review fieldset[data-selected=true]');
  await selected.waitFor();
  assert.match(await selected.locator('legend').innerText(), /3/);
  await selected.getByRole('button', { name: /Stop tracking|停止跟进/ }).click();
  await selected.getByRole('button', { name: /Stop tracking|停止跟进/ }).waitFor({ state: 'detached' });
  await select(page, B);
  await bell(page).locator('.host-bell-dot').waitFor({ state: 'detached' });
}

for (const native of [false, true])
  test(
    (native ? 'Electron' : 'Chrome') + ' recovers plugin UI and follows only unsettled tools',
    { timeout: 600000 },
    async (t) => {
      const { run, interrupt } = await fixture(t, native);
      await run(exercisePlugins);
      interrupt();
      await run(review);
      if (process.env.AGISTACK_NOTICE_SAMPLES)
        await sampleNotices(t, run, page => select(page, B), Number(process.env.AGISTACK_NOTICE_SAMPLES));
      await run(resume);
      await run(async (page, reload) => {
        // Observe the response consumed by the new document. Electron can
        // evict network response bodies while the previous frame is unloading.
        await page.addInitScript(() => {
          const request = window.fetch;
          window.fetch = async (...args) => {
            const response = await request(...args);
            if (response.ok && response.url.includes('/operations/pending-notices')) {
              window.reviewScan ??= response.clone().json().then(data => data.items);
            }
            return response;
          };
        });
        await reload();
        await page.waitForFunction(() => Boolean(window.reviewScan));
        assert.deepEqual(await page.evaluate(() => window.reviewScan), []);
        await bell(page).waitFor();
        assert.equal(await bell(page).locator('.host-bell-dot').count(), 0);
      });
    },
  );

for (const native of [false, true])
  test(
    (native ? 'Electron' : 'Chrome') + ' routes module issues without repeating writes',
    { timeout: 600000 },
    async (t) => {
      const { run } = await fixture(t, native, true);
      await run(exerciseModules);
    },
  );

// The Desktop profile supports dynamic plugins. Use a real loopback model,
// signed plugin tools and the host event stream in a disposable profile.
test('Chrome handles session proposals and plugin recommendations in the host composer', { timeout: 300000 }, async t => {
  const kit = signedPackages();
  t.after(kit.cleanup);
  const mock = await startMockLlm();
  t.after(() => mock.close());
  const host = await startHost({ ...kit.options, extraArgs: ['--web-dist', web] });
  t.after(() => host.stop());
  await kit.install(host, ['llm-router', 'agent-runtime', 'plugin-tools']);
  await host.configureMockLlm(mock);
  for (const id of [B, C]) await host.createSession({ session_id: id, title: id });
  const source = kit.pack('observability');
  const plugin = 'agistack.observability';
  const browser = await chromium.launch({
    headless: true,
    ...(process.env.CHROME_BIN ? { executablePath: process.env.CHROME_BIN } : { channel: 'chrome' }),
  });
  t.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 1280, height: 920 } });
  const origin = new URL(host.url).origin;
  const install = '/api/v1/plugins/install';
  const guide = 'https://docs.example.invalid/guide?topic=sessions';
  // A popup's first navigation is only intercepted at the context level.
  await page.context().route('**/*', route => {
    const request = route.request();
    const url = new URL(request.url());
    if (url.href === guide && request.isNavigationRequest())
      return route.fulfill({ contentType: 'text/html', body: '<h1>Local guide fixture</h1>' });
    if (url.origin !== origin) return route.abort();
    if ([install, '/api/v1/plugins/inspect'].includes(url.pathname) && request.postDataJSON()?.spec !== source)
      return route.abort();
    return route.continue({ headers: { ...request.headers(), ...host.authHeaders() } });
  });
  await page.goto(host.url);
  await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
  await select(page, B);

  const session = api + '/sessions/' + B;
  async function invoke(id, name, args) {
    const text = 'Proposed ' + id + (id === 'approve' ? ' [Read guide](' + guide + ')' : '');
    mock.enqueueTurns([{ toolCalls: [{ id, name, arguments: args }] }, { text }]);
    await host.json('POST', session + '/messages', { json: { message: 'Propose ' + id } });
    const events = await host.json('GET', session + '/events');
    assert.equal(findToolResults(events, id)[0]?.is_error, false, id);
  }
  const slot = page.locator('[data-chat-slot="conversation"]');
  async function click(button, path) {
    const [response] = await Promise.all([
      page.waitForResponse(r => new URL(r.url()).pathname === path && r.request().method() === 'POST'),
      slot.getByTestId(button).click(),
    ]);
    assert.equal(response.status(), 200, path);
    return response;
  }
  for (const decision of ['deny', 'approve']) {
    const rev = decision === 'deny' ? 'v1' : 'v2';
    await invoke(decision, 'session_plugin', {
      action: 'propose', plugin_id: 'session.example', rev, title: 'Session panel ' + rev,
      ui_slot: { slot: 'conversation.composer', entry_id: 'panel', html: '<p>Approved panel ' + rev + '</p>' },
    });
    const approval = slot.getByTestId('session-plugin-approval-card');
    await approval.getByText('Session panel ' + rev, { exact: true }).waitFor();
    assert.equal(await slot.getByTestId('session-plugin-iframe').count(), 0);
    const response = await click('session-plugin-' + decision + '-btn', '/api/v1/ui/session-plugins/' + B + '/' + decision);
    const result = await response.json();
    assert.equal(result.rev, rev);
    assert.equal(result.status, decision === 'deny' ? 'denied' : 'mounted');
    await approval.waitFor({ state: 'detached' });
  }
  const panel = slot.getByTestId('session-plugin-iframe');
  const content = panel.contentFrame().getByText('Approved panel v2', { exact: true });
  await content.waitFor();
  assert.equal(await panel.getAttribute('sandbox'), 'allow-scripts');
  await assertGuestBoundary(content);
  await select(page, C);
  await panel.waitFor({ state: 'detached' });
  await page.reload();
  await select(page, B);
  await content.waitFor();
  assert.equal(await slot.getByTestId('session-plugin-approval-card').count(), 0);

  const original = page.url();
  const link = chat(page).getByRole('link', { name: 'Read guide', exact: true });
  assert.equal(await link.getAttribute('href'), guide);
  await input(page).fill('Unsent while reading');
  const [opened] = await Promise.all([
    page.context().waitForEvent('page', { timeout: 10000 }),
    link.click(),
  ]);
  await opened.getByRole('heading', { name: 'Local guide fixture' }).waitFor();
  assert.equal(opened.url(), guide);
  assert.equal(await opened.evaluate(() => window.opener === null && document.referrer === ''), true);
  await opened.close();
  assert.equal(page.url(), original);
  assert.equal(await input(page).inputValue(), 'Unsent while reading');
  await content.waitFor();
  await input(page).fill('');

  const installed = async () => (await host.json('GET', '/api/v1/plugins')).plugins.find(row => row.id === plugin);
  const card = slot.getByTestId('plugin-recommendation-card');
  await invoke('install', 'plugin_recommend', { action: 'install', plugin_id: plugin, source, reason: 'Inspect local build' });
  await card.getByText('Inspect local build').waitFor();
  assert.equal(await installed(), undefined, 'a recommendation alone must not install the plugin');
  const inspection = await click('recommend-review-notifications', '/api/v1/plugins/inspect');
  await card.getByTestId('notification-grant').check();
  const submitted = await click('plugin-recommend-confirm-btn', install);
  assert.equal(submitted.request().postDataJSON().expected_sha256, (await inspection.json()).package_sha256);
  assert.equal(submitted.request().postDataJSON().allow_notifications, true);
  const task = await host.pollPluginTask((await submitted.json()).id);
  assert.equal(task.status, 'done', task.error);
  await card.waitFor({ state: 'detached' });
  const toggle = '/api/v1/plugins/' + plugin + '/toggle';
  await host.json('POST', toggle, { json: { enabled: false, cascade: false } });
  await invoke('enable', 'plugin_recommend', { action: 'enable', plugin_id: plugin, reason: 'Enable local build' });
  await card.getByText('Enable local build').waitFor();
  assert.equal((await installed()).enabled, false, 'a recommendation alone must not enable the plugin');
  const enabled = await click('plugin-recommend-confirm-btn', toggle);
  assert.equal(enabled.request().postDataJSON().enabled, true);
  await card.waitFor({ state: 'detached' });
  assert.equal((await installed()).enabled, true);
  await content.waitFor();

  // A new revision changes the slot of the existing session plugin. The
  // current revision stays mounted until the host accepts this proposal.
  const tails = page.locator('[data-chat-slot="turnTail"]');
  await invoke('move-panel', 'session_plugin', {
    action: 'propose', plugin_id: 'session.example', rev: 'v3', title: 'Move panel to conversation',
    ui_slot: {
      slot: 'conversation.chat.turnTail', entry_id: 'tail',
      html: '<details><summary>Show chart</summary><p>Panel v3</p></details>',
    },
  });
  await slot.getByText('Move panel to conversation', { exact: true }).waitFor();
  await content.waitFor();
  assert.equal(await tails.getByTestId('session-plugin-iframe').count(), 0);
  const move = await click('session-plugin-approve-btn', '/api/v1/ui/session-plugins/' + B + '/approve');
  assert.equal((await move.json()).rev, 'v3');
  await panel.waitFor({ state: 'detached' });
  const previous = chat(page).locator('[data-turn-anchor]').filter({ hasText: 'Proposed approve' });
  const turn = await previous.getAttribute('data-turn-anchor');
  const anchor = chat(page).getByTestId('timeline-turn-' + turn).locator('[data-host-slot="turnTail"]');
  await anchor.scrollIntoViewIfNeeded();
  const tail = page.locator('[data-chat-slot="turnTail"][data-turn="' + turn + '"]').getByTestId('session-plugin-iframe');
  const chart = tail.contentFrame().getByText('Show chart', { exact: true });
  await chart.waitFor();
  assert.equal(await tail.getAttribute('title'), 'session.example@v3');
  assert.equal(await tail.getAttribute('sandbox'), 'allow-scripts');
  await assertGuestBoundary(chart);
  const [reserved, rendered] = await Promise.all([anchor.boundingBox(), tail.boundingBox()]);
  assert.ok(reserved && rendered);
  for (const field of ['x', 'y', 'width', 'height']) {
    assert.ok(Math.abs(reserved[field] - rendered[field]) <= 1, 'the plugin frame matches the turn anchor ' + field);
  }
  await chart.click();
  await tail.contentFrame().getByText('Panel v3', { exact: true }).waitFor();
  await select(page, C);
  await tails.first().waitFor({ state: 'detached' });
  await select(page, B);
  await anchor.scrollIntoViewIfNeeded();
  await chart.waitFor();
  await host.json('POST', '/api/v1/ui/session-plugins/' + B + '/dispose');
  await tails.first().waitFor({ state: 'detached' });
});
