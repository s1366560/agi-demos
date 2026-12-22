import { chat, sessionList, guest } from './lib/plugin_frames.mjs';
// Optional online regression. Keep the current public defaults check separate.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { keys, sha256, verifiedIndex, verifiedPackage } from './lib/public_market.mjs';
import { copyFileSync, mkdirSync, readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import test from 'node:test';
import { REPO_ROOT, createEphemeralDirs } from './lib/env.mjs';
import { startHost } from './lib/host_process.mjs';
import { installLocalPluginAndWait } from './lib/scenario_helpers.mjs';
import { connectRawWs } from './lib/ws_client.mjs';

const { chromium } = createRequire(join(REPO_ROOT,'apps/web/package.json'))('playwright-core');
const webDist = process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT,'apps/web/dist');

async function historical(dir, packages, id, version) {
  const pkg = await verifiedPackage(dir, packages, id, version);
  const { path } = pkg;
  const sums = execFileSync('tar',['-xzOf',path,'CHECKSUMS.sha256'],{encoding:'utf8'});
  const module = sums.match(/^([a-f0-9]{64})  ui\/client\.mjs$/m);
  assert.ok(module,'expected a signed historical client entry');
  const manifest = JSON.parse(execFileSync('tar',['-xzOf',path,'agistack-plugin.json'],{encoding:'utf8'}));
  assert.equal(manifest.id,id);
  assert.equal(manifest.version,version);
  return {...pkg,client:module[1],sandbox:manifest.ui?.isolation==='sandbox'};
}

async function exercise(host, installed) {
  const sid = 'historical-client-' + installed[1].version.replaceAll('.', '-');
  await host.createSession({session_id:sid,title:'Historical client'});
  const sessions = async () => (await host.json('GET','/api/v1/p/agistack.agent-runtime/sessions'))
    .map(row=>row.session_id).toSorted();
  const before = await sessions();
  assert.ok(before.includes(sid));
  const assembly = await host.json('GET','/api/v1/ui/assembly');
  const {plugins} = await host.json('GET','/api/v1/plugins');
  for (const item of installed) {
    assert.equal(assembly.sandbox_plugins.includes(item.id),item.sandbox);
    assert.ok(!plugins.find(row=>row.id===item.id).permissions_granted.includes('ui:notify'));
  }
  const browser = await chromium.launch({headless:true,...(process.env.CHROME_BIN ?
    {executablePath:process.env.CHROME_BIN} : {channel:'chrome'})});
  const connections = new Set();
  try {
    const page = await browser.newPage({
      locale:'en-US',viewport:{width:1536,height:1000},serviceWorkers:'block',
    });
    page.setDefaultTimeout(15000);
    const origin = new URL(host.url).origin;
    await page.route('**/*',route=>{
      const request = route.request();
      if (new URL(request.url()).origin !== origin) return route.abort();
      return route.continue({headers:{...request.headers(),...host.authHeaders()}});
    });
    const errors = [];
    const scripts = new Map();
    const suspended = installed.filter(item=>!item.sandbox);
    const unexpected = [];
    page.on('request',request=>{
      const {pathname} = new URL(request.url());
      if (request.method()==='POST' && pathname==='/api/v1/p/agistack.agent-runtime/sessions') {
        unexpected.push('unexpected session creation');
      }
      for (const item of suspended) {
        if (pathname.startsWith('/api/v1/plugins/'+item.id+'/') && pathname.endsWith('/ui/client.mjs')) {
          unexpected.push('unexpected client load for '+item.id);
        }
      }
    });
    // Playwright's HTTP route does not cover WebSocket upgrades. Relay the real
    // frames to this disposable Desktop host, keeping its IPC secret out of JS.
    await page.routeWebSocket('**/*',async client=>{
      const target = new URL(client.url());
      if (target.origin !== new URL(host.wsUrl).origin || target.pathname !== '/api/v1/ws') {
        return client.close();
      }
      const upstream = await connectRawWs(target.href,{headers:{Origin:origin,...host.authHeaders()}}).catch(error=>{
        errors.push('Desktop socket status '+(error.status ?? 'failed'));
      });
      if (!upstream) return client.close();
      connections.add(upstream);
      client.onMessage(data=>upstream.sendText(data));
      client.onClose(()=>upstream.close());
      void (async()=>{
        for (let i=0; !upstream.isClosed(); i++) {
          const frame = await upstream.waitForText(()=>true,30000,i);
          client.send(frame);
        }
      })().catch(()=>{ if (!upstream.isClosed()) errors.push('WebSocket relay'); });
    });
    page.on('pageerror',error=>errors.push(error.name));
    page.on('response',response=>{
      if (response.ok() && ['script','fetch'].includes(response.request().resourceType())) {
        scripts.set(new URL(response.url()).pathname,response);
      }
    });
    await page.goto(host.url);
    await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
    if (!installed[1].sandbox) {
      const paused = page.getByTestId('plugin-ui-paused').first();
      await paused.waitFor();
      assert.equal(await page.locator('iframe[data-channel="agent"]').count(),0);
      assert.equal(await page.getByTestId('composer-plus-btn').count(),0);
      await paused.getByRole('button',{name:'Open installed plugins'}).click();
      await page.getByTestId('plugins-panel').waitFor();
      assert.deepEqual(await sessions(),before);
      assert.deepEqual(unexpected,[]);
      assert.deepEqual(errors,[]);
      return;
    }
    await sessionList(page).getByTestId('session-item-'+sid).locator('.session-item-hit').click();
    const plus = chat(page).getByTestId('composer-plus-btn');
    await plus.waitFor();
    assert.equal(await plus.getAttribute('aria-label'),'Add an attachment or file reference');
    await guest(page,'agistack.llm-router','composer.model-selector').getByTestId('composer-model-selector').click();
    await guest(page,'agistack.llm-router','composer.model-selector').getByTestId('composer-model-manage-btn').click();
    const models = guest(page.getByTestId('settings-modal'),'agistack.llm-router').getByTestId('llm-models-settings-panel');
    await models.getByTestId('llm-advanced').waitFor();
    assert.equal(await models.getByTestId('llm-advanced').textContent(),'Advanced settings');
    assert.deepEqual(errors,[]);
    for (const item of installed) {
      const entries = [...scripts].filter(([path])=>
        path.startsWith('/api/v1/plugins/'+item.id+(assembly.parallel_plugins?.includes(item.id)?'/leases/':'/modules/')) && path.endsWith('/ui/client.mjs'));
      assert.equal(entries.length,1,item.id+' client entry');
      assert.equal(sha256(await entries[0][1].body()),item.client);
      const name = item.id.slice('agistack.'.length);
      assert.ok([...scripts.keys()].some(path=>path.startsWith('/assets/'+name+'-') && path.endsWith('.js')),
        'expected historical dictionary for '+name);
    }
    await page.keyboard.press('Escape');
    await page.getByTestId('settings-modal').waitFor({state:'detached'});
    const message = 'history-echo-round-trip';
    await chat(page).locator('.composer-textarea').fill(message);
    await chat(page).locator('.composer-send-btn').click();
    const reply = chat(page).getByTestId('agent-timeline').locator('[data-testid^=assistant-reply-]');
    await reply.filter({hasText:message}).waitFor();
    assert.ok([...connections].some(ws=>ws.textFrames.some(frame=>frame.includes(message))),
      'expected the Desktop stream to carry the turn');
    assert.deepEqual(errors,[]);
  } finally {
    await browser.close();
    await Promise.all([...connections].map(socket=>socket.close()));
  }
}

test('signed historical clients preserve their grants and only isolated interfaces may render',
  {timeout:360000},async t=>{
    const dirs = await createEphemeralDirs('agistack-history-');
    const {rootDir,dataDir,workspaceDir} = dirs;
    let host;
    try {
      const packages = await verifiedIndex(rootDir);
      const model = await historical(rootDir,packages,'agistack.llm-router','0.2.4');
      const agent = await historical(rootDir,packages,'agistack.agent-runtime','0.2.5');
      const newer = await historical(rootDir,packages,'agistack.agent-runtime','0.2.6');
      t.diagnostic('Verified public index and three exact GitHub release signatures and digests');
      const profile = join(dataDir,'profiles','desktop');
      mkdirSync(profile,{recursive:true});
      copyFileSync(keys,join(profile,'trusted_publishers.json'));
      const env = {HOME:rootDir,PATH:'/usr/bin:/bin',LLM_PROVIDER:'local',LLM_MODEL:'echo'};
      for (const key of Object.keys(process.env)) if (key.endsWith('_API_KEY')) env[key]=null;
      host = await startHost({
        profile:'desktop',dataDir,workspaceDir,extraArgs:['--web-dist',webDist],env,
      });
      const install = pkg=>installLocalPluginAndWait(host,pkg.path,{acceptRisk:false,allowIncompatible:false});
      const first = await install(model);
      assert.equal(first.status,'done',first.error);
      const readVersions = ()=>JSON.parse(readFileSync(join(profile,'installed-versions.json'),'utf8')).packages;
      const second = await install(agent);
      assert.equal(second.status,'done',second.error);
      assert.equal(readVersions()[agent.id].version,agent.version);
      await exercise(host,[model,agent]);
      // The 0.2.6 client first declares execution routing. A local package
      // replacement must not silently grant those new permissions.
      const routing = ['event:request:agent.execution.control','event:request:agent.execution.dispatch'];
      const {update_review:review} = await host.json('POST','/api/v1/plugins/inspect',{json:{spec:newer.path}});
      assert.equal(review.plugin_id,agent.id);
      assert.equal(review.current_version,agent.version);
      assert.equal(review.target_version,newer.version);
      assert.equal(review.signer_key_id,newer.signer);
      assert.deepEqual(review.missing_permissions.toSorted(),routing);
      const updated = await install(newer);
      assert.equal(updated.status,'done',updated.error);
      const versions = readVersions();
      const {plugins} = await host.json('GET','/api/v1/plugins');
      for (const item of [model,newer]) {
        const row = versions[item.id];
        assert.equal(row.version,item.version);
        assert.ok(row.package_trust.trusted && !row.package_trust.risk_accepted);
        assert.equal(row.package_trust.signer_key_id,item.signer);
        assert.equal(plugins.find(p=>p.id===item.id && p.version===item.version)?.state,'active');
      }
      const grants = plugins.find(p=>p.id===newer.id).permissions_granted;
      assert.ok(routing.every(cap=>!grants.includes(cap)));
      await host.json('PUT','/api/v1/plugins/'+newer.id+'/permissions',{
        json:{granted_permissions:[...grants,...routing]},
      });
      await exercise(host,[model,newer]);
      t.diagnostic('Chrome checked signed client compatibility, session preservation and update access');
    } finally {
      await host?.stop();
      await dirs.cleanup();
    }
  });
