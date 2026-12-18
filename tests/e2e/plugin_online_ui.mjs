// Explicit live acceptance. Both clients use the public market on first launch.
import assert from 'node:assert/strict';
import { readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import test from 'node:test';
import { verifyPublication } from '../../scripts/check-market-publication.mjs';
import { REPO_ROOT, assertBinaryExists, createEphemeralDirs, randomSecret, waitUntil } from './lib/env.mjs';
import { startCloudWithSuperadmin } from './lib/scenario_helpers.mjs';

const { chromium, _electron } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');
const desktop = join(REPO_ROOT, 'apps/desktop');
const web = process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT, 'apps/web/dist');
const agent = 'agistack.agent-runtime';
const model = 'agistack.llm-router';
const market = 'https://s1366560.github.io/agi-demos/index.json';

async function publicReleases() {
  const dirs = await createEphemeralDirs('online-ui-index-');
  try {
    const index = join(dirs.rootDir, 'index.json');
    for (const suffix of ['', '.sig']) {
      const response = await fetch(market + suffix, { redirect: 'error', signal: AbortSignal.timeout(30000) });
      assert.equal(response.status, 200);
      writeFileSync(index + suffix, Buffer.from(await response.arrayBuffer()));
    }
    verifyPublication({
      host: assertBinaryExists('host'), index, keys: 'market/trusted-publishers.json', plugins: 'plugins',
    });
    const { packages } = JSON.parse(readFileSync(index, 'utf8'));
    return new Map(packages.map(pkg => [pkg.id, pkg.versions.find(v => v.version === pkg.version)]));
  } finally {
    await dirs.cleanup();
  }
}

async function checkBootstrap(t, profile, dataDir, get, releases) {
  const state = await waitUntil(async () => {
    const row = await get('/api/v1/plugins/bootstrap');
    return ['completed', 'failed'].includes(row.status) && row;
  }, { timeoutMs: 250000, intervalMs: 500, label: profile + ' online first boot' });
  assert.deepEqual(Object.keys(state.failed_plugins), []);
  assert.ok(state.completed);
  const expected = [model, agent, 'agistack.tools-workspace', 'agistack.cloud-edge', 'agistack.rightbar',
    profile === 'desktop' ? 'agistack.dev-workspace' : 'agistack.cloud-sandbox'].sort();
  assert.deepEqual([...state.requested_plugins].sort(), expected);
  assert.deepEqual([...state.installed_plugins].sort(), expected);
  const { plugins } = await get('/api/v1/plugins');
  const path = join(dataDir, 'profiles', profile, 'installed-versions.json');
  const { packages } = JSON.parse(readFileSync(path, 'utf8'));
  assert.deepEqual(Object.keys(packages).sort(), expected);
  for (const id of expected) {
    const installed = packages[id], release = releases.get(id);
    assert.equal(installed.version, release.version, id);
    assert.equal(installed.source, 'market:agistack-github', id);
    assert.ok(installed.package_trust.trusted && !installed.package_trust.risk_accepted, id);
    assert.equal(installed.package_trust.signer_key_id, release.signer_key_id, id);
    const plugin = plugins.find(row => row.id === id);
    assert.equal(plugin?.state, 'active', id);
    assert.equal(plugin.version, release.version, id);
  }
  t.diagnostic(expected.map(id => id + '@' + packages[id].version).join(', '));
}

async function echo(t, page, get, errors) {
  const message = 'public-market-ui-round-trip';
  await page.getByTestId('nav-view-' + agent + ':chat').click();
  await page.locator('.composer-textarea').fill(message);
  await page.locator('.composer-send-btn').click();
  const replies = page.getByTestId('agent-timeline').locator('[data-testid^="assistant-reply-"]');
  await replies.filter({ hasText: 'Received: ' + message }).waitFor();
  assert.equal(await replies.count(), 1);
  assert.match(await replies.innerText(), /agistack local-dev model/);
  const assembly = await get('/api/v1/ui/assembly');
  const paths = await page.evaluate(() => performance.getEntriesByType('resource')
    .map(item => new URL(item.name).pathname).filter(path => path.endsWith('/ui/client.mjs')));
  for (const id of [agent, model]) {
    const prefix = '/api/v1/plugins/' + id + (assembly.parallel_plugins?.includes(id) ? '/leases/' : '/modules/');
    assert.ok(paths.some(path => path.startsWith(prefix)), id + ' signed client entry');
  }
  assert.deepEqual(errors, []);
  t.diagnostic('The signed Agent rendered one local echo reply');
}

test('live public market launches real clients and completes a chat', { timeout: 750000 }, async t => {
  const releases = await publicReleases();
  for (const profile of ['desktop', 'cloud']) {
    await t.test(profile === 'desktop' ? 'Electron Desktop' : 'Chrome Cloud', async child => {
      const dirs = await createEphemeralDirs('online-ui-' + profile + '-');
      const { dataDir, workspaceDir, rootDir } = dirs;
      assert.deepEqual(readdirSync(dataDir), []);
      const env = { HOME: rootDir, LLM_PROVIDER: 'local', LLM_MODEL: 'echo', AGISTACK_MODELS_DEV_OFFLINE: '1' };
      const errors = [];
      let client, page, host, get;
      try {
        if (profile === 'desktop') {
          const { PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot } = process.env;
          client = await _electron.launch({
            executablePath: createRequire(join(desktop, 'package.json'))('electron'),
            args: [join(desktop, 'dist/main.js'), '--user-data-dir=' + join(rootDir, 'electron')],
            cwd: workspaceDir,
            env: {
              ...env, PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot, ZDOTDIR: rootDir,
              AGISTACK_WORKSPACE: workspaceDir, AGISTACK_ALLOWED_WORKSPACE_ROOTS: workspaceDir,
              AGISTACK_DATA_DIR: dataDir, AGISTACK_HOST_BIN: assertBinaryExists('host'), AGISTACK_WEB_DIST: web,
            },
          });
          page = await client.firstWindow();
          page.on('pageerror', err => errors.push(err.name));
          await page.waitForURL(/^http:\/\/127\.0\.0\.1:/);
          // Electron alone supplies the one-time IPC header.
          get = path => page.evaluate(async path => {
            const response = await fetch(path);
            if (!response.ok) throw new Error(path + ' HTTP ' + response.status);
            return response.json();
          }, path);
        } else {
          const cloud = await startCloudWithSuperadmin(child, {
            adminPassword: randomSecret() + '!Aa',
            hostOpts: { dataDir, workspaceDir, skipDefaultPlugins: false, env, extraArgs: ['--web-dist', web] },
          });
          host = cloud.host;
          get = path => host.json('GET', path, { auth: cloud.adminAuth });
          client = await chromium.launch({
            headless: true, ...(process.env.CHROME_BIN ? { executablePath: process.env.CHROME_BIN } : { channel: 'chrome' }),
          });
          page = await client.newPage({ locale: 'en-US' });
          page.on('pageerror', err => errors.push(err.name));
          await page.goto(host.url);
          await page.getByTestId('host-login-email').fill(cloud.adminEmail);
          await page.getByTestId('host-login-password').fill(cloud.adminPassword);
          await page.getByTestId('host-login-submit').click();
        }
        page.setDefaultTimeout(30000);
        await checkBootstrap(child, profile, dataDir, get, releases);
        await echo(child, page, get, errors);
      } finally {
        await client?.close();
        await host?.stop();
        await dirs.cleanup();
      }
    });
  }
});
