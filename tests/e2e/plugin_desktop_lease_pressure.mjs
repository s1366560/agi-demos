// Exercise startup reclamation through the real Electron host and renderer.
// Synthetic pages deliberately leave their leases behind when the app quits.
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {join} from 'node:path';
import { botSurfaces } from './lib/plugin_frames.mjs';
import test from 'node:test';
import {assertBinaryExists, REPO_ROOT} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {signedPackages} from './lib/signed_packages.mjs';

const desktop = join(REPO_ROOT, 'apps/desktop');
const requireDesktop = createRequire(join(desktop, 'package.json'));
const {_electron} = requireDesktop('playwright-core');
const limit = 64;

async function launch(kit) {
  const {workspaceDir, dataDir, env} = kit.options;
  const {PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot} = process.env;
  return _electron.launch({
    executablePath: requireDesktop('electron'),
    args: [join(desktop, 'dist/main.js'), '--user-data-dir='+join(kit.stage, 'profile')],
    cwd: workspaceDir,
    env: {...env, PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot, ZDOTDIR: kit.stage,
      AGISTACK_WORKSPACE: workspaceDir, AGISTACK_ALLOWED_WORKSPACE_ROOTS: workspaceDir,
      AGISTACK_DATA_DIR: dataDir, AGISTACK_HOST_BIN: assertBinaryExists('host'),
      AGISTACK_WEB_DIST: process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT, 'apps/web/dist'),
      AGISTACK_MODELS_DEV_OFFLINE: '1'},
  });
}

async function openPanel(app) {
  const page = await app.firstWindow();
  page.setDefaultTimeout(30000);
  const open = botSurfaces(page).header;
  const panel = botSurfaces(page).app;
  await open.waitFor();
  if (!await panel.isVisible()) await open.click();
  await panel.getByText('Lease test', {exact: true}).first().waitFor();
  assert.equal(await page.getByText('Session UI unavailable', {exact:true}).count(), 0);
  return page;
}

async function fill(page) {
  return page.evaluate(async limit => {
    const url = '/api/v1/ui/leases';
    const list = async () => (await (await fetch(url)).json()).map(row => row.lease_id);
    const before = await list();
    const assembly = await (await fetch('/api/v1/ui/assembly')).json();
    const plugin_id = 'agistack.bot';
    const entry = assembly.slots.find(s => s.plugin_id === plugin_id && s.module_url)?.module_url;
    if (!entry) throw Error('missing signed Bot module');
    const results = await Promise.all(Array.from({length: limit + 8}, async () => {
      const reply = await fetch(url, {
        method: 'POST', headers: {'Content-Type': 'application/json'},
        body: JSON.stringify({plugin_id, entry, scope:'page-'+crypto.randomUUID()}),
        signal: AbortSignal.timeout(30000),
      });
      if (reply.status === 429) return null;
      if (!reply.ok) throw Error('acquire lease HTTP '+reply.status);
      return (await reply.json()).lease_id;
    }));
    return {before, acquired: results.filter(Boolean), after: await list()};
  }, limit);
}

test('Electron recovers a full renderer lease quota without evicting live panels',
  {timeout: 300000}, async t => {
    const kit = signedPackages();
    let app;
    t.after(async () => {
      try { await app?.close(); } finally { kit.cleanup(); }
    });
    const seed = await startHost({...kit.options, skipDefaultPlugins:true});
    try {
      await kit.install(seed, ['llm-router', 'bot']);
      await seed.json('POST','/api/v1/p/agistack.bot/bots',{json:{name:'Lease test', introduce:false}});
    } finally {
      await seed.stop({keepDirs:true});
    }

    let previous = [];
    for (let round = 1; round <= 2; round++) {
      app = await launch(kit);
      const page = await openPanel(app);
      const {before, acquired, after} = await fill(page);
      assert.ok(before.length > 0 && acquired.length > 0);
      assert.equal(before.length + acquired.length, limit);
      assert.equal(after.length, limit);
      assert.deepEqual(new Set(after), new Set([...before, ...acquired]));
      assert.ok(previous.every(id => !after.includes(id)));
      assert.equal(await botSurfaces(page).app.isVisible(), true);
      t.diagnostic('Round '+round+' live='+before.length+' acquired='+acquired.length+' total='+after.length);
      previous = after;
      await app.close();
      app = undefined;
    }
  });
