// Explicit live smoke test. Never add seeds, trust overrides or a test index.
import assert from 'node:assert/strict';
import {readFileSync, readdirSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
import test from 'node:test';
import {verifyPublication} from '../../scripts/check-market-publication.mjs';
import {assertBinaryExists, createEphemeralDirs, randomSecret, waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startCloudWithSuperadmin} from './lib/scenario_helpers.mjs';

const url = 'https://s1366560.github.io/agi-demos/index.json';

async function verifyMarket() {
  const dirs = await createEphemeralDirs('public-index-');
  try {
    const index = join(dirs.dataDir,'index.json');
    for (const suffix of ['', '.sig']) {
      const response = await fetch(url + suffix, {redirect:'error',signal:AbortSignal.timeout(30000)});
      assert.equal(response.status,200);
      writeFileSync(index+suffix, Buffer.from(await response.arrayBuffer()));
    }
    verifyPublication({
      host:assertBinaryExists('host'), index, keys:'market/trusted-publishers.json', plugins:'plugins',
    });
    const {packages} = JSON.parse(readFileSync(index,'utf8'));
    return new Map(packages.map(pkg=>[pkg.id, pkg.versions.find(v=>v.version===pkg.version)]));
  } finally {
    await dirs.cleanup();
  }
}

test('live signed market installs defaults from GitHub Releases', {timeout:600000}, async t=>{
  const releases = await verifyMarket();
  t.diagnostic('Verified public index signature and all first-party versions against source');
  for (const profile of ['desktop','cloud']) {
    await t.test(profile + ' fresh profile', async child=>{
      const dirs = await createEphemeralDirs('online-'+profile+'-');
      const {dataDir,workspaceDir,rootDir} = dirs;
      let host;
      try {
        assert.deepEqual(readdirSync(dataDir),[]);
        const opts = {
          profile, dataDir, workspaceDir, skipDefaultPlugins:false,
          env:{HOME:rootDir,LLM_PROVIDER:'local',LLM_MODEL:'echo'},
        };
        let auth;
        if (profile==='cloud') {
          ({host,adminAuth:auth}=await startCloudWithSuperadmin(child,{
            hostOpts:opts, adminPassword:randomSecret()+'!Aa',
          }));
        } else {
          host=await startHost(opts);
        }
        const state=await waitUntil(async()=>{
          const s=await host.json('GET','/api/v1/plugins/bootstrap',{auth});
          return ['completed','failed'].includes(s.status) && s;
        },{timeoutMs:250000,intervalMs:500,label:'market first boot'});
        assert.deepEqual(state.failed_plugins,{});
        assert.ok(state.completed);
        const expected = profile === 'desktop'
          ? ['agistack.llm-router','agistack.agent-runtime','agistack.tools-workspace','agistack.cloud-edge','agistack.rightbar','agistack.dev-workspace']
          : ['agistack.llm-router','agistack.agent-runtime','agistack.tools-workspace','agistack.cloud-sandbox','agistack.cloud-edge','agistack.rightbar'];
        assert.deepEqual(state.requested_plugins,expected);
        assert.deepEqual(state.installed_plugins,expected);
        const {plugins}=await host.json('GET','/api/v1/plugins',{auth});
        const {packages}=JSON.parse(readFileSync(join(dataDir,'profiles',profile,'installed-versions.json'),'utf8'));
        assert.deepEqual(Object.keys(packages).sort(),[...expected].sort());
        for(const id of expected) {
          const entry=packages[id];
          const release=releases.get(id);
          assert.equal(entry.version,release.version);
          assert.equal(entry.source,'market:agistack-github');
          assert.ok(entry.package_trust.trusted && !entry.package_trust.risk_accepted);
          assert.equal(entry.package_trust.signer_key_id,release.signer_key_id);
          const row=plugins.find(p=>p.id===id);
          assert.equal(row?.state,'active');
          assert.equal(row.version,entry.version);
          child.diagnostic(id+'@'+entry.version+' active, trusted, '+entry.source);
        }
        const session_id='online-defaults';
        const message='public-market-round-trip';
        await host.createSession({session_id,title:message},auth);
        const result=await host.json('POST','/api/v1/p/agistack.agent-runtime/sessions/'+session_id+'/messages',{auth,json:{message}});
        assert.match(result.final_text,/public-market-round-trip/);
        child.diagnostic('Local echo turn completed through the installed Agent');
        // Force a real download even when the public release is unchanged.
        const panel = 'agistack.rightbar';
        const control = '/api/v1/plugins/'+panel;
        await host.json('POST',control+'/toggle',{auth,json:{enabled:false,cascade:false}});
        const job = await host.json('POST',control+'/update',{auth,json:{force:true}});
        const updated = await host.pollPluginTask(job.id,{auth,timeoutMs:90000});
        assert.equal(updated.status,'done',updated.error);
        const refreshed = await host.json('GET','/api/v1/plugins',{auth});
        const row = refreshed.plugins.find(p=>p.id===panel);
        assert.equal(row.version,releases.get(panel).version);
        assert.equal(row.enabled,false);
        assert.notEqual(row.state,'active');
        child.diagnostic('Public market replacement preserved the disabled panel');
      } finally {
        await host?.stop();
        await dirs.cleanup();
      }
    });
  }
});
