import { chat, sessionList } from './plugin_frames.mjs';
import assert from 'node:assert/strict';
import { readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { createRequire } from 'node:module';
import { REPO_ROOT, waitUntil } from './env.mjs';
import { startHost } from './host_process.mjs';
import { startMockLlm } from './mock_llm.mjs';
import { findEventsByType, findToolResults, getEventData } from './scenario_helpers.mjs';

const runtime = '/api/v1/p/agistack.agent-runtime';
const desktop = join(REPO_ROOT, 'apps/desktop');
const { _electron } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');
const call = (id) => ({ toolCalls: [{ id, name: 'mcp__build__' + id, arguments: {} }] });
const sid = 'restart-build';
const session = runtime + '/sessions/' + sid;
const parent = runtime + '/operations/build-request';
const lookup = parent + '?session_id=' + sid;

export async function compete(kit, next, mode) {
  const { workspaceDir } = kit.options;
  const file = (name) => join(workspaceDir, name);
  const read = (name) => readFileSync(file(name), 'utf8');
  const mock = await startMockLlm();
  const host = await startHost(kit.options);
  const pending = Promise.withResolvers();
  let restored;
  const apps = [];
  try {
    await kit.install(host, ['llm-router', 'agent-runtime', 'tools-workspace', 'mcp']);
    const provider = await host.json('POST', '/api/v1/p/agistack.mcp/servers', {
      json: {
        name: 'build',
        command: process.execPath,
        args: [join(REPO_ROOT, 'tests/e2e/lib/build_probe.mjs'), workspaceDir],
      },
    });
    assert.equal(provider.tool_count, 2);
    assert.ok((await host.configureMockLlm(mock)).ok);
    await host.createSession({ session_id: sid, title: 'Restart verification' });
    await host.json('PUT', runtime + '/permissions', { json: { preset: 'full_access' } });
    let failures = 0;
    const source = '#include <stdio.h>\nint main(void) { puts("verified"); }\n';
    mock.enqueueTurns([
      { toolCalls: [{ id: 'source', name: 'write', arguments: { path: 'source.c', content: source } }] },
      call('compile'),
    ]);
    mock.setDefaultTurn((_, res) => {
      failures++;
      res.destroy();
    });
    await host.json('POST', session + '/messages', {
      json: { operation_id: 'build-request', message: 'Build the fixture and produce one report.' },
      timeoutMs: 60000,
    });
    const initial = await host.json('GET', lookup);
    const events = await host.json('GET', session + '/events');
    for (const id of ['source', 'compile']) {
      const results = findToolResults(events, id);
      assert.equal(results.length, 1);
      assert.equal(results[0].is_error, false, JSON.stringify(results[0]).slice(0, 450));
    }
    const custom = findEventsByType(events, 'plugin_custom').map(getEventData);
    const prepared = custom.filter((e) => e.event_type === 'tool.prepared.v1');
    assert.equal(prepared.length, 1);
    const intent = custom[custom.indexOf(prepared[0]) - 1];
    assert.equal(intent.event_type, 'tool.dispatch.v1');
    assert.equal(intent.payload.call_id, 'source');
    assert.equal(failures, 6);
    assert.ok(initial.failure?.actions.includes('resume'), JSON.stringify(initial).slice(0, 320));
    const original = statSync(file('source.c'), { bigint: true });
    const check = () => {
      const current = statSync(file('source.c'), { bigint: true });
      assert.equal(current.ino, original.ino);
      assert.equal(current.mtimeNs, original.mtimeNs);
      assert.equal(read('source.c'), source);
      assert.equal(read('builds.txt'), 'compiled\n');
    };
    check();
    const binary = statSync(file('verify'), { bigint: true });
    const exited = new Promise((resolve) => host.child.once('exit', resolve));
    host.child.kill('SIGKILL');
    await exited;
    let started = 0;
    mock.enqueueTurns([
      {
        ...call('report'),
        beforeChunk: async (index) => {
          if (index === 0) started++;
          await pending.promise;
        },
      },
      { text: 'Build report complete.' },
    ]);
    mock.setDefaultTurn({ text: 'Unexpected generation' });
    const { PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot, FONTCONFIG_FILE } = process.env;
    restored = await startHost({
      ...kit.options,
      extraArgs: ['--web-dist', process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT, 'apps/web/dist')],
    });
    for (const profile of ['client-a', 'client-b']) {
      apps.push(
        await _electron.launch({
          executablePath: createRequire(join(desktop, 'package.json'))('electron'),
          args: [
            join(REPO_ROOT, 'tests/e2e/lib/resume_window.cjs'),
            '--user-data-dir=' + join(kit.stage, profile),
          ],
          cwd: workspaceDir,
          env: {
            PATH,
            TMPDIR,
            LANG,
            DISPLAY,
            XAUTHORITY,
            SystemRoot,
            FONTCONFIG_FILE,
            HOME: join(kit.stage, profile),
            ZDOTDIR: kit.stage,
            TEST_HOST_URL: restored.url,
            AGISTACK_IPC_SECRET: restored.ipcSecret,
          },
        }),
      );
    }
    assert.notEqual(apps[0].process().pid, apps[1].process().pid);
    const pages = await Promise.all(apps.map((app) => app.firstWindow()));
    const [first] = pages;
    const api = (path, json) =>
      first.evaluate(
        async ({ path, json }) => {
          const r = await fetch(
            path,
            json
              ? {
                  method: 'POST',
                  headers: { 'Content-Type': 'application/json' },
                  body: JSON.stringify(json),
                }
              : {},
          );
          if (!r.ok) throw Error(path + ' ' + r.status);
          return r.json();
        },
        { path, json },
      );
    const buttons = await Promise.all(
      pages.map(async (page) => {
        await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
        await sessionList(page)
          .getByTestId('session-item-' + sid)
          .locator('button.session-item')
          .click();
        const button = chat(page).getByRole('button', { name: /^(Continue|继续)$/ });
        await button.waitFor();
        return button;
      }),
    );
    // Both clients must submit the same checkpoint. Otherwise the first POST
    // can advance the other timeline over WS before its button is clicked.
    // Hold only the transport. Both clicks and both server responses are real.
    const resume = (url) => url.pathname === parent + '/review' && url.searchParams.get('action') === 'resume';
    const release = Promise.withResolvers();
    await Promise.all(pages.map((page) => page.route(resume, async (route) => {
      await release.promise;
      await route.continue();
    }, { times: 1 })));
    const requests = pages.map((page) =>
      page.waitForRequest((r) => r.method() === 'POST' && resume(new URL(r.url()))),
    );
    const [posts] = await Promise.all([
      Promise.all(requests), Promise.all(buttons.map((button) => button.click())),
    ]).finally(release.resolve);
    const bodies = posts.map((r) => r.postDataJSON());
    await waitUntil(() => started > 0, { timeoutMs: 15000, label: 'resumed model' });
    // The owner is blocked in the model. The contender must have reached
    // the server and obtained its reservation before we replace the UI.
    let timer;
    const joined = await Promise.race([
      ...posts.map((post) => post.response()),
      new Promise((_, reject) => {
        timer = setTimeout(() => reject(Error('contender never joined reservation')), 15000);
      }),
    ]).finally(() => clearTimeout(timer));
    assert.equal(joined?.status(), 200);
    const reserved = (await joined.json()).operation_id;
    assert.ok(reserved);
    const task = await api('/api/v1/plugins/install', {
      spec: next,
      allow_incompatible: false,
      accept_risk: false,
    });
    const status = () => api('/api/v1/plugins/tasks/' + task.id);
    if (mode === 'parallel') {
      await waitUntil(async () => (await status()).status === 'done', { timeoutMs: 60000, label: 'publish while old lease is pinned' });
    } else {
      await waitUntil(async () => (await status()).stage === 'waiting_for_checkpoint', { timeoutMs: 20000 });
    }
    pending.resolve();

    assert.notEqual(bodies[0].request_id, bodies[1].request_id);
    assert.ok(bodies.every((b) => b.expected_revision === initial.revision && b.session_id === sid));
    await waitUntil(async () => (await status()).status === 'done', {
      timeoutMs: 60000,
      label: 'signed replacement',
    });
    const child = (await api(lookup)).successor_id;
    assert.equal(child, reserved);
    await waitUntil(
      async () => (await api(runtime + '/operations/' + child + '?session_id=' + sid)).status === 'completed',
      { timeoutMs: 30000, label: 'completed child' },
    );
    assert.equal(started, 1);
    const history = await api(session + '/events');
    assert.equal(findEventsByType(history, 'user_message').length, 1);
    assert.equal(findEventsByType(history, 'turn_start').length, 2);
    const audit = findEventsByType(history, 'plugin_custom').map(getEventData);
    assert.equal(audit.filter((e) => e.event_type === 'tool.prepared.v1').length, 1);
    assert.deepEqual(
      audit.filter((e) => e.event_type === 'upgrade.checkpoint.v1').map((e) => e.payload.state),
      mode === 'parallel' ? [] : ['paused', 'resumed'],
    );
    const reports = findToolResults(history, 'report');
    assert.equal(reports.length, 1);
    assert.equal(reports[0].is_error, false);
    check();
    assert.equal(statSync(file('verify'), { bigint: true }).mtimeNs, binary.mtimeNs);
    assert.equal(read('report.txt'), 'verified\n');
    for (const page of pages)
      await chat(page).getByText('Build report complete.', { exact: true }).first().waitFor();
  } finally {
    pending.resolve();
    await Promise.allSettled(apps.map((app) => app.close()));
    await restored?.stop({ keepDirs: true });
    await host.stop({ keepDirs: true });
    await mock.close();
  }
}
