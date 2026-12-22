// Resolve the real production UI against a fresh profile and one signed release
// per installed package. Missing code must remain missing, even after a reload.
import assert from 'node:assert/strict';
import { existsSync, readdirSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import test from 'node:test';
import { REPO_ROOT, waitUntil } from './lib/env.mjs';
import { startHost } from './lib/host_process.mjs';
import { registerCleanup } from './lib/scenario_helpers.mjs';
import { signedPackages } from './lib/signed_packages.mjs';

const { chromium } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');
const web = process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT, 'apps/web/dist');
const plugins = join(REPO_ROOT, 'plugins');
const agent = 'agistack.agent-runtime';
const session = 'signed-ui-test';
const cua = 'agistack.cua';
const bridge = 'agistack.browser';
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
    // MCP tabs resolve through the authorized boot graph. Only declarative
    // and Wasm packages can acquire a parallel UI lease.
    const bootEntries = [bridge, edge, sandbox];
    for (const id of [cua, ...bootEntries]) assert.ok(ids.includes(id), id);
    const leased = ids.filter(id => !bootEntries.includes(id));
    const ordered = new Set(['agistack.llm-router', agent, 'agistack.mcp', ...ids]);
    const host = await startHost({ ...kit.options, extraArgs: ['--web-dist', web] });
    cleanup.add(() => host.stop());
    await kit.install(host, [...ordered].map(id => id.slice('agistack.'.length)));
    await host.createSession({ session_id: session, title: session });
    const browser = await chromium.launch({ headless: true,
      ...(process.env.CHROME_BIN ? { executablePath: process.env.CHROME_BIN } : { channel: 'chrome' }) });
    cleanup.add(() => browser.close());
    const origin = new URL(host.url).origin;
    const open = async denied => {
      const page = await browser.newPage({ viewport: { width: 1540, height: 1000 }, locale: 'en-US' });
      page.setDefaultTimeout(20000);
      const modules = new Set(), leases = new Map(), calls = new Set(), failures = [];
      const graphs = new Map();
      let blocked = 0, agentRequests = 0;
      page.on('request', request => {
        const url = new URL(request.url());
        if (url.origin === origin && url.pathname.startsWith('/api/v1/p/' + agent + '/')) {
          agentRequests++;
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
      await page.route('**/*', route => {
        const req = route.request(), url = new URL(req.url());
        if (url.origin !== origin) return route.abort();
        if (denied && url.pathname.startsWith('/api/v1/plugins/' + agent + '/') &&
            url.pathname.endsWith('/ui/client.mjs')) {
          blocked++;
          return route.fulfill({ status: 403 });
        }
        return route.continue({ headers: { ...req.headers(), ...host.authHeaders() } });
      });
      await page.goto(host.url);
      return { page, leases, modules, graphs, calls, failures, blocked: () => blocked, agentRequests: () => agentRequests };
    };

    const { page, leases, modules, graphs, calls, failures } = await open(false);
    await page.getByTestId('nav-view-' + agent + ':chat').click();
    await page.getByTestId('session-item-' + session).locator('.ws-session-main').click();
    await page.locator('[data-session-id="' + session + '"]').first().waitFor();
    const bar = page.getByTestId('right-sidebar-host');
    if (!await bar.isVisible()) await page.getByTestId('toggle-rightbar-btn').click();
    await bar.getByTestId('rightbar-add-btn').waitFor();
    const binding = id => [...leases.values()].find(lease => lease.plugin_id === id && modules.has(lease.entry));
    const status = (id, path) => page.waitForResponse(response =>
      new URL(response.url()).pathname === '/api/v1/p/' + id + path && response.ok());
    // Visit the Browser tab and the lazy views before checking all entries.
    if (!await bar.getByTestId('rightbar-guide').isVisible()) await bar.getByTestId('rightbar-add-btn').click();
    await Promise.all([status(bridge, '/status'), bar.getByTestId('rightbar-guide-browser-live').click()]);
    await bar.getByTestId('browser-live-tab').waitFor();
    const navigate = fullViewId => page.getByTestId('nav-view-' + fullViewId).click();
    for (const [id, view] of [['agistack.memory-graph', 'memory'], ['agistack.observability', 'observability']]) {
      await navigate(id + ':' + view);
      await waitUntil(() => binding(id), { label: id + ' page lease' });
    }
    // Read CUA status only. No system permissions or input actions are requested.
    await navigate(cua + ':computer-use');
    await page.getByTestId('cua-settings-panel').waitFor();
    try {
      await waitUntil(() => leased.every(binding), { label: 'all signed UI modules', timeoutMs: 20000 });
    } catch {
      assert.fail('Missing signed UI modules: ' + leased.filter(id => !binding(id)).join(', '));
    }
    for (const id of leased) {
      const lease = binding(id);
      const row = lease.graph.plugins.find(item => item.plugin_id === id);
      assert.ok(row.version, id);
      assert.ok(row.entries.includes(lease.entry), id);
      assert.equal(lease.entry, '/api/v1/plugins/' + id + '/leases/' + lease.lease_id +
        '/modules/' + row.rev + '/ui/client.mjs', id);
      if (existsSync(join(plugins, id, 'ui/src/styles.css'))) {
        const prefix = lease.entry.replace(/client\.mjs$/, 'assets/');
        await page.waitForFunction(({ id, prefix }) => [...document.querySelectorAll('link[data-plugin]')]
          .some(el => el.dataset.plugin === id && new URL(el.href).pathname.startsWith(prefix) && !!el.sheet),
        { id, prefix });
      }
    }
    const active = binding(agent);
    assert.ok(calls.has([agent, active.lease_id, active.generation].join(':')));
    const computerUse = binding(cua);
    await waitUntil(() => calls.has([cua, computerUse.lease_id, computerUse.generation].join(':')),
      { label: 'CUA requests with the page lease', timeoutMs: 10000 });

    // These cloud plugins still resolve through the authorized boot graph.
    // Exercise the real lazily loaded view and settings entry.
    await Promise.all([status(edge, '/tasks'), navigate(edge + ':cloud-edge-devices')]);
    await page.getByRole('heading', { name: 'Logged-In Devices & Remote Tasks' }).waitFor();
    await page.getByTestId('nav-host:settings').click();
    await Promise.all([status(sandbox, '/status'), page.getByTestId('settings-cat-section:' + sandbox).click()]);
    await page.getByRole('heading', { name: /^Active Session Sandboxes/ }).waitFor();
    for (const id of bootEntries) {
      const row = graphs.get(id);
      assert.ok(row?.version, id);
      const entry = '/api/v1/plugins/' + id + '/modules/' + row.rev + '/ui/client.mjs';
      assert.ok(row.entries.includes(entry), id);
      assert.ok(modules.has(entry), id);
      assert.equal(binding(id), undefined, id);
    }
    assert.deepEqual(failures, []);
    t.diagnostic(ids.length + ' signed UI entries loaded in one production document');
    await page.close();

    const rejected = await open(true);
    await rejected.page.getByTestId('nav-view-' + agent + ':chat').click();
    const unavailable = rejected.page.locator('.host-view-unavailable');
    await unavailable.getByRole('alert').filter({ hasText: 'This view is unavailable.' }).waitFor();
    await unavailable.getByRole('button', { name: 'Retry' }).waitFor();
    assert.doesNotMatch(await unavailable.innerText(), /agistack\.|client\.mjs/);
    assert.ok(rejected.blocked() > 0);
    assert.equal(await rejected.page.getByTestId('session-item-' + session).count(), 0);
    assert.equal(await rejected.page.locator('link[data-plugin="' + agent + '"]').count(), 0);
    assert.equal(rejected.agentRequests(), 0, 'the rejected entry must not initiate any Agent calls');
    assert.deepEqual(rejected.failures, []);
  });
