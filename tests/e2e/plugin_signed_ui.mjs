import { layoutFrame, chat, sessionList, guest } from './lib/plugin_frames.mjs';
// Resolve the real production UI against a fresh profile and one signed release
// per installed package. Missing code must remain missing, even after a reload.
import assert from 'node:assert/strict';
import { existsSync, mkdirSync, readdirSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import test from 'node:test';
import { REPO_ROOT, waitUntil } from './lib/env.mjs';
import { checkGuest, checkSignedSurfaces, checkSettingsSurfaces, launchSignedDesktop } from './lib/signed_ui_surfaces.mjs';
import { startHost } from './lib/host_process.mjs';
import { installLocalPluginAndWait, registerCleanup } from './lib/scenario_helpers.mjs';
import { signedPackages } from './lib/signed_packages.mjs';

const { chromium } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');
const web = process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT, 'apps/web/dist');
const plugins = join(REPO_ROOT, 'plugins');
const agent = 'agistack.agent-runtime';
const session = 'signed-ui-test';
const cua = 'agistack.cua';
const bridge = 'agistack.browser';
const team = 'agistack.subagent-team';
const edge = 'agistack.cloud-edge';
const sandbox = 'agistack.cloud-sandbox';

test('production UI loads all signed packages from their authorized graphs and fails closed on a denied entry',
  { timeout: 900000 }, async t => {
    const kit = signedPackages();
    const cleanup = registerCleanup(t);
    cleanup.add(kit.cleanup);
    const ids = readdirSync(plugins).filter(id => id.startsWith('agistack.') &&
      existsSync(join(plugins, id, 'ui', 'src')));
    assert.ok(ids.includes(agent) && ids.includes('agistack.llm-router'));
    const unleased = [edge, sandbox, bridge];
    for (const id of [cua, ...unleased]) assert.ok(ids.includes(id), id);
    const leased = ids.filter(id => !unleased.includes(id));
    // The Browser plugin now depends on the MCP service at activation.
    const ordered = new Set(['agistack.llm-router', agent, 'agistack.mcp', ...ids]);
    const host = await startHost({ ...kit.options, extraArgs: ['--web-dist', web] });
    cleanup.add(() => host.stop());
    await kit.install(host, [...ordered].map(id => id.slice('agistack.'.length)));
    await host.createSession({ session_id: session, title: session });
    const browser = await chromium.launch({ headless: true,
      ...(process.env.CHROME_BIN ? { executablePath: process.env.CHROME_BIN } : { channel: 'chrome' }) });
    cleanup.add(() => browser.close());
    const origin = new URL(host.url).origin;
    const open = async (denied, native) => {
      const page = native ?? await browser.newPage({ viewport: { width: 1540, height: 1000 }, locale: 'en-US' });
      page.setDefaultTimeout(20000);
      const modules = new Set(), leases = new Map(), calls = new Set(), failures = [];
      const graphs = new Map();
      let blocked = 0, agentRequests = 0, pendingReads = 0;
      page.on('request', request => {
        const url = new URL(request.url());
        if (url.origin === origin && url.pathname.startsWith('/api/v1/p/' + agent + '/')) {
          // The host can recover pending business actions even with no
          // usable UI. Only that exact unleased read is expected here.
          const headers = request.headers();
          if (request.method() === 'GET' && url.pathname === '/api/v1/p/' + agent + '/operations/pending-notices' &&
              !headers['x-agistack-ui-lease'] && headers['x-agistack-plugin-generation']) pendingReads++;
          else agentRequests++;
        }
      });
      page.on('pageerror', error => failures.push(error.name));
      page.on('response', async res => {
        const path = new URL(res.url()).pathname;
        if (path === '/api/v1/ui/boot-graph' && res.ok()) {
          const graph = await res.json().catch(() => null);
          for (const row of graph?.plugins ?? []) graphs.set(row.plugin_id, row);
        }
        if (path === '/api/v1/ui/leases' && res.ok()) {
          const lease = await res.json().catch(() => null);
          if (lease) leases.set(lease.lease_id, lease);
        }
        if (res.ok() && path.endsWith('/ui/client.mjs')) modules.add(path);
        if (res.ok() && path.startsWith('/api/v1/p/')) {
          const headers = res.request().headers();
          calls.add([path.split('/')[4], headers['x-agistack-ui-lease'],
            headers['x-agistack-plugin-generation']].join(':'));
        }
      });
      if (!native) await page.route('**/*', route => {
        const req = route.request(), url = new URL(req.url());
        if (url.origin !== origin) return route.abort();
        if (denied && url.pathname.startsWith('/api/v1/plugins/' + agent + '/') &&
            url.pathname.endsWith('/ui/client.mjs')) {
          blocked++;
          return route.fulfill({ status: 403 });
        }
        return route.continue({ headers: { ...req.headers(), ...host.authHeaders() } });
      });
      if (native) await page.reload();
      else await page.goto(host.url);
      return { page, leases, modules, graphs, calls, failures, blocked: () => blocked, agentRequests: () => agentRequests, pendingReads: () => pendingReads };
    };

    const verify = async native => {
      const { page, leases, modules, graphs, calls, failures } = await open(false, native);
      await page.getByTestId('nav-view-' + agent + ':chat').click();
      await sessionList(page).getByTestId('session-item-' + session).locator('.ws-session-main').click();
      await chat(page).locator('[data-session-id="' + session + '"]').first().waitFor();
      await checkGuest(page.locator('[data-chat-surface]'),agent,frame=>frame.locator('.chat-workbench'),{styled:true});
      await checkGuest(page.locator('[data-testid="host-sidebar"]'),'agistack.dev-workspace',
        frame=>frame.getByTestId('session-item-' + session),{styled:true});
      const bar = layoutFrame(page).getByTestId('right-sidebar-host');
      if (!await bar.isVisible()) await chat(page).getByTestId('toggle-rightbar-btn').click();
      await bar.getByTestId('rightbar-add-btn').waitFor();
      await checkGuest(page,'agistack.rightbar',frame=>frame.getByTestId('right-sidebar-host'),{slot:'workspace.rightbar',styled:true});
      const bindings = id => [...leases.values()].filter(lease => lease.plugin_id === id && modules.has(lease.entry));
      const binding = id => bindings(id).at(-1);
      // The CUA page acquires an independent lease. Only read its status.
      // No system permissions are requested and no desktop inputs are sent.
      const navigate = async fullViewId => {
        const nav = page.getByTestId('nav-view-' + fullViewId);
        const more = page.locator('.more-views-toggle[aria-expanded=false]');
        if (!await nav.count() && await more.count()) await more.click();
        await nav.click();
      };
      await checkGuest(page, edge, guest => guest.getByTestId('edge-target'), {slot:'composer.toolbar'});
      // Team updates its notices while Chat is active, even before its first visit.
      await waitUntil(() => bindings(team).some(lease =>
        calls.has([team, lease.lease_id, lease.generation].join(':'))),
        { label: 'Team background read with the page lease', timeoutMs: 10000 });
      const changes = 'agistack.deliverables';
      await waitUntil(() => bindings(changes).some(lease =>
        calls.has([changes, lease.lease_id, lease.generation].join(':'))),
        { label: 'Changes hydration before opening either view', timeoutMs: 10000 });
      const status = (id, path) => page.waitForResponse(response =>
        new URL(response.url()).pathname === '/api/v1/p/' + id + path && response.ok());
      await Promise.all([status(bridge, '/status'), checkSignedSurfaces(page, bar, navigate)]);
      await navigate(cua + ':computer-use');
      const leaseId = await checkGuest(page, cua, guest => guest.getByTestId('cua-settings-panel'), {styled:true});
      const computerUse = leases.get(leaseId);
      assert.equal(computerUse?.plugin_id, cua);
      await waitUntil(() => calls.has([cua, computerUse.lease_id, computerUse.generation].join(':')),
        { label: 'CUA requests with the page lease', timeoutMs: 10000 });

      // These cloud plugins still resolve through the authorized boot graph.
      // Exercise the real lazily loaded view and settings entry.
      await Promise.all([status(edge, '/tasks'), navigate(edge + ':cloud-edge-devices')]);
      await checkGuest(page, edge, guest => guest.getByRole('heading', { name: 'Logged-In Devices & Remote Tasks' }));
      await page.getByTestId('nav-host:settings').click();
      await checkSettingsSurfaces(page);
      await Promise.all([status(sandbox, '/status'), page.getByTestId('settings-cat-section:' + sandbox).click()]);
      await checkGuest(page, sandbox, guest => guest.getByRole('heading', { name: /^Active Session Sandboxes/ }));
      try {
        await waitUntil(() => leased.every(binding), { label: 'all signed UI modules', timeoutMs: 20000 });
      } catch {
        assert.fail('Missing signed UI modules: ' + leased.filter(id => !binding(id)).join(', '));
      }
      for (const id of leased) {
        const lease = binding(id);
        const row = lease.graph.plugins.find(item => item.plugin_id === id);
        assert.equal(row.sandbox, true, id);
        assert.ok(row.version, id);
        assert.ok(row.entries.includes(lease.entry), id);
        assert.equal(lease.entry, '/api/v1/plugins/' + id + '/leases/' + lease.lease_id +
          '/modules/' + row.rev + '/ui/client.mjs', id);
        assert.equal(await page.locator('link[data-plugin="' + id + '"]').count(), 0, id);
        assert.equal(await page.locator('style[data-plugin="' + id + '"]').count(), 0, id);
      }
      assert.ok(bindings(agent).some(active => calls.has([agent, active.lease_id, active.generation].join(':'))));

      for (const id of unleased) {
        const row = graphs.get(id);
        assert.equal(row?.sandbox, true, id);
        assert.ok(row.version, id);
        const entry = '/api/v1/plugins/' + id + '/modules/' + row.rev + '/ui/client.mjs';
        assert.ok(row.entries.includes(entry), id);
        assert.ok(modules.has(entry), id);
        assert.equal(binding(id), undefined, id);
      }
      assert.deepEqual(failures, []);
      t.diagnostic((native ? 'Electron' : 'Chrome') + ' loaded ' + ids.length + ' signed UI entries');
      if (!native) await page.close();
    };
    await verify();

    const rejected = await open(true);
    await rejected.page.getByTestId('nav-view-' + agent + ':chat').click();
    const unavailable = rejected.page.locator('.host-view-unavailable');
    await unavailable.getByRole('alert').filter({ hasText: 'This view is unavailable.' }).waitFor();
    await unavailable.getByRole('button', { name: 'Retry' }).waitFor();
    assert.doesNotMatch(await unavailable.innerText(), /agistack\.|client\.mjs/);
    assert.ok(rejected.blocked() > 0);
    assert.equal(await sessionList(rejected.page).getByTestId('session-item-' + session).count(), 0);
    assert.equal(await rejected.page.locator('link[data-plugin="' + agent + '"]').count(), 0);
    await waitUntil(() => rejected.pendingReads() > 0, { label: 'host recovery while the Agent UI is denied' });
    assert.equal(rejected.agentRequests(), 0, 'the rejected entry must not initiate any Agent calls');
    assert.deepEqual(rejected.failures, []);
    await rejected.page.close();

    await host.stop({ keepDirs:true });
    const app = await launchSignedDesktop(kit, web);
    try {
      const native = await app.firstWindow();
      await native.getByTestId('nav-view-' + agent + ':chat').waitFor();
      // Electron inherits the system locale. Match Chrome via the app's
      // actual preference before reloading the instrumented document.
      await native.getByTestId('nav-host:settings').click();
      await native.getByTestId('settings-locale-select').selectOption('en');
      await native.getByTestId('settings-close-btn').click();
      await verify(native);
    } finally {
      await app.close();
    }
  });

// Preserve this exact import graph in the signed archives. A bundler might
// otherwise inline the dependency's relative chunk into its entry.
test('Chrome resolves signed plugin imports and their chunks only in the consuming frame', { timeout: 120000 }, async t => {
  const kit = signedPackages();
  const cleanup = registerCleanup(t);
  cleanup.add(kit.cleanup);
  const host = await startHost({ ...kit.options, extraArgs: ['--web-dist', web] });
  cleanup.add(() => host.stop());
  kit.trust(host.dataDir, host.profile);
  const library = 'example.library';
  const consumer = 'example.reader';
  async function install(id, imports, entry, chunk) {
    const dir = join(kit.stage, id);
    mkdirSync(join(dir, 'ui/assets'), { recursive: true });
    writeFileSync(join(dir, 'agistack-plugin.json'), JSON.stringify({
      schema_version: '2.1', id, name: id, version: '1.0.0', runtime: { kind: 'declarative' },
      assets: { ui_dir: 'ui' },
      permissions: { required: ['ui:view', 'ui:client_module'] },
      ui: {
        isolation: 'sandbox', external_imports: imports,
        views: [{ id: 'demo', title: id, renderer: 'client_module', entry: 'ui/client.mjs' }],
      },
    }));
    writeFileSync(join(dir, 'ui/client.mjs'), entry);
    if (chunk) writeFileSync(join(dir, 'ui/assets/details.mjs'), chunk);
    const archive = kit.pack(id, dir, { prebuilt: true });
    const task = await installLocalPluginAndWait(host, archive, { acceptRisk: false });
    assert.equal(task.status, 'done', task.error);
  }
  await install(library, [], `
    globalThis.signedLibrary = true;
    export const message = (await import('./assets/details.mjs')).message;
    export default function Library() { return null; }
  `, `
    globalThis.signedChunk = true;
    export const message = 'Loaded the authorized chunk';
  `);
  await install(consumer, [library], `
    import { createElement } from 'react';
    import { message } from '${library}';
    globalThis.signedReader = true;
    export default function Reader() { return createElement('p', null, message); }
  `);

  const browser = await chromium.launch({ headless: true,
    ...(process.env.CHROME_BIN ? { executablePath: process.env.CHROME_BIN } : { channel: 'chrome' }) });
  cleanup.add(() => browser.close());
  const page = await browser.newPage();
  const origin = new URL(host.url).origin;
  await page.route('**/*', route => {
    const request = route.request();
    return new URL(request.url()).origin === origin
      ? route.continue({ headers: { ...request.headers(), ...host.authHeaders() } }) : route.abort();
  });
  const loaded = new Set();
  page.on('response', response => {
    if (response.ok()) loaded.add(new URL(response.url()).pathname);
  });
  await page.goto(host.url);
  await page.getByTestId('nav-view-' + consumer + ':demo').click();
  const value = frame => frame.getByText('Loaded the authorized chunk', { exact: true });
  await checkGuest(page, consumer, value);
  const { plugins } = await host.json('GET', '/api/v1/ui/boot-graph');
  const entry = id => plugins.find(row => row.plugin_id === id).entries[0];
  assert.ok(loaded.has(entry(consumer)));
  assert.ok(loaded.has(entry(library)));
  assert.ok(loaded.has(new URL('./assets/details.mjs', origin + entry(library)).pathname));
  const flags = () => [globalThis.signedReader, globalThis.signedLibrary, globalThis.signedChunk].map(Boolean);
  assert.deepEqual(await value(guest(page,consumer)).evaluate(flags), [true, true, true]);
  assert.deepEqual(await page.evaluate(flags), [false, false, false]);
});
