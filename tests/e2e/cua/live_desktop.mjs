import { chat, guest } from '../lib/plugin_frames.mjs';
import assert from 'node:assert/strict';
import { join, resolve } from 'node:path';
import { launchDesktop } from './electron.mjs';
import { startHost } from '../lib/host_process.mjs';
import { signedPackages } from '../lib/signed_packages.mjs';
const cua = '/api/v1/p/agistack.cua';
const router = '/api/v1/p/agistack.llm-router';
export async function api(page, path, json) {
  return page.evaluate(
    async ({ path, json }) => {
      const res = await fetch(
        path,
        json
          ? { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(json) }
          : {},
      );
      if (!res.ok) throw new Error('Live desktop request failed ' + path + ' ' + res.status);
      return await res.json();
    },
    { path, json },
  );
}

export async function liveDesktop(t, { helper, model, output, prepare }) {
  const kit = signedPackages();
  let app;
  let transport;
  t.after(async () => {
    try {
      await app?.close();
    } finally {
      transport?.close();
      kit.cleanup();
    }
  });
  kit.options.env.AGISTACK_CUA_HELPER_BIN = resolve(helper);
  const host = await startHost(kit.options);
  try {
    await kit.install(host, ['llm-router', 'agent-runtime', 'cua']);
  } finally {
    await host.stop({ keepDirs: true });
  }
  const run = await prepare();
  transport = run.transport;
  const { ids } = run;
  app = await launchDesktop(kit);
  const page = await app.firstWindow();
  page.setDefaultTimeout(15000);
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.name));
  // Only the active conversation is under test. Reload/teardown cancel the
  // previous page's EventSource and slow font requests.
  const onFailed = (req) => {
    const url = new URL(req.url());
    if (url.hostname === '127.0.0.1') errors.push(req.failure()?.errorText);
  };
  const onConsole = (message) => {
    if (['error', 'warning'].includes(message.type())) errors.push(message.type());
  };
  try {
    await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
    assert.equal(new URL(page.url()).hostname, '127.0.0.1');
    assert.match(await page.title(), /AGI Stack/i);
    console.log('Electron', await page.title(), await page.evaluate(() => [innerWidth, innerHeight]));
    const sys = await api(page, cua + '/access/system');
    assert.equal(sys.accessibility, 'granted');
    assert.equal(sys.screen_recording, 'granted');
    const granted = [];
    for (const id of ids) {
      const decision = await api(page, cua + '/access/decision', { id, decision: 'always_allow' });
      granted.push(id);
      assert.deepEqual(decision.grants.map((g) => g.id).sort(), [...granted].sort());
    }
    const config = await api(page, router + '/configure', transport.config);
    assert.equal(config.ok, true);
    assert.equal(config.model_id, model);
    await page.reload();
    await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
    await chat(page).locator('.composer-textarea').waitFor();
    const selector = await guest(page,'agistack.llm-router','composer.model-selector').getByTestId('composer-model-selector').getAttribute('title');
    console.log('Configured model', model, selector);
    assert.ok(selector?.includes(model));
    page.on('requestfailed', onFailed);
    page.on('console', onConsole);
    await run.execute(page);
    assert.equal(await page.locator('vite-error-overlay').count(), 0);
    assert.deepEqual(errors, []);
  } catch (err) {
    console.log('App errors', errors);
    if (output) await page.screenshot({ path: join(output, 'error.png'), scale: 'css' }).catch(() => {});
    throw err;
  } finally {
    page.off('requestfailed', onFailed);
    page.off('console', onConsole);
    for (const id of ids) await api(page, cua + '/access/revoke', { id }).catch(() => {});
  }
}
