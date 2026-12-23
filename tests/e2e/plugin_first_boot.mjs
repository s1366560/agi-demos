// Exercise the real profiles, signed archives and shared FIFO. Every test uses
// a fresh profile. No bootstrap case needs a network request or a user key.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {copyFileSync, cpSync, existsSync, mkdirSync, readFileSync, readdirSync} from 'node:fs';
import {basename, join} from 'node:path';
import test from 'node:test';
import {assertBinaryExists, DEFAULT_TIMEOUT_MS, randomSecret, waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {provisionTenantActors, startCloudWithSuperadmin} from './lib/scenario_helpers.mjs';
import {signedPackages} from './lib/signed_packages.mjs';

const root = '/api/v1/plugins';
const bootstrap = root + '/bootstrap';
const tasks = root + '/tasks';
const core = ['agistack.llm-router','agistack.agent-runtime','agistack.tools-workspace'];
const headless = [...core,'agistack.skills-rules'];
const cloud = [...core,'agistack.cloud-sandbox','agistack.cloud-edge','agistack.rightbar','agistack.skills-rules'];
const desktop = [...core,'agistack.cloud-edge','agistack.rightbar','agistack.dev-workspace','agistack.skills-rules'];
const agent = '/api/v1/p/agistack.agent-runtime';

async function settled(host, auth) {
  return waitUntil(async () => {
    const state = await host.json('GET', bootstrap, {auth});
    return ['completed','failed'].includes(state.status) && state;
  }, {label:'default plugin provisioning'});
}

test('first boot and starter packs with signed release archives', {timeout:Math.max(480000, 6 * DEFAULT_TIMEOUT_MS)}, async t => {
  const kit = signedPackages();
  t.after(() => kit.cleanup());
  const seeds = join(kit.stage,'seeds');
  mkdirSync(seeds);
  const source = id => kit.pack(id.slice('agistack.'.length));
  const seed = id => join(seeds, basename(source(id)));
  for (const id of new Set([...cloud, ...desktop])) copyFileSync(source(id), seed(id));
  const opts = {...kit.options,extraArgs:['--seed-plugins-dir',seeds]};
  const {dataDir,workspaceDir,env} = opts;
  const marker = profile => join(dataDir,'profiles',profile,'.bootstrap-state.json');
  const diskState = profile => JSON.parse(readFileSync(marker(profile),'utf8'));
  kit.trust(dataDir,'desktop');

  await t.test('safe mode and explicit skip cannot be bypassed by a retry', async () => {
    for (const flags of [{disableExternalPlugins:true},{skipDefaultPlugins:true}]) {
      const host = await startHost({...opts,...flags});
      try {
        assert.equal((await host.json('POST',bootstrap+'/retry')).status,'completed');
        assert.deepEqual(await host.json('GET',tasks),[]);
        assert.ok(!existsSync(marker('desktop')));
      } finally { await host.stop(); }
    }
  });

  await t.test('a valid signed package under the wrong name fails, restart and concurrent retry resume once', async () => {
    // A timeout or failed assertion must not contaminate another profile's seeds.
    const recovery = join(kit.stage,'recovery');
    cpSync(seeds,recovery,{recursive:true});
    const recoveryOpts = {...opts,extraArgs:['--seed-plugins-dir',recovery]};
    const target = core[2];
    const damaged = join(recovery,basename(source(target)));
    copyFileSync(source(core[0]),damaged);
    for (let restart=0; restart<2; restart++) {
      const host = await startHost(recoveryOpts);
      try {
        const state = await settled(host);
        assert.equal(state.status,'failed',JSON.stringify(state));
        assert.deepEqual(Object.keys(state.failed_plugins),[target]);
        assert.match(state.failed_plugins[target],/agistack.llm-router/);
        assert.deepEqual(state.installed_plugins,desktop.filter(id=>id!==target));
        assert.equal(diskState('desktop').completed,false);
        if (!restart) continue;
        copyFileSync(source(target),damaged);
        const before = (await host.json('GET',tasks)).length;
        const replies = await Promise.all(Array.from({length:6},()=>host.json('POST',bootstrap+'/retry')));
        assert.ok(replies.every(s=>s.status==='running'||s.status==='completed'));
        const recovered = await settled(host);
        assert.ok(recovered.completed,JSON.stringify(recovered));
        assert.equal((await host.json('GET',tasks)).length,before+1);
        assert.deepEqual({current_plugin:null,...recovered},diskState('desktop'));
        assert.equal((await host.request('GET',agent+'/sessions')).status,200);
        const {slots} = await host.json('GET','/api/v1/ui/assembly');
        const files = slots.find(s=>s.plugin_id==='agistack.dev-workspace' && s.slot==='rightbar.tab.body' && s.id==='files');
        assert.ok(files?.module_url && files.tab.locations.includes('right'));
        assert.ok(slots.some(s=>s.plugin_id==='agistack.rightbar' && s.slot==='workspace.bottom' && s.module_url));
        const panels = async () => (await host.json('GET',root)).plugins.find(p=>p.id==='agistack.rightbar').execution;
        const cold = await panels();
        assert.equal(cold.state,'dormant');
        assert.equal(cold.start_count,0,'assembling slots must not launch the layout guest');
        const layout = '/api/v1/p/agistack.rightbar/layout';
        assert.equal(await host.json('GET',layout+'?width=512'),2);
        assert.equal(await host.json('GET',layout+'?width=768'),3);
        const warm = await panels();
        assert.equal(warm.state,'running');
        assert.equal(warm.start_count,1,'layout requests should share a worker');
        const del = await host.json('DELETE',root+'/agistack.dev-workspace');
        assert.equal((await host.pollPluginTask(del.id)).status,'done');
      } finally { await host.stop(); }
    }
    const host = await startHost(recoveryOpts);
    try {
      assert.ok((await host.json('POST',bootstrap+'/retry')).completed);
      assert.deepEqual(await host.json('GET',tasks),[]);
      assert.ok(!existsSync(join(dataDir,'profiles/desktop/installed/agistack.dev-workspace')));
    } finally { await host.stop(); }
  });

  await t.test('a pack requires the confirmed digest and revalidates all steps before enqueue', async () => {
    const data = join(kit.stage,'starter');
    kit.trust(data,'desktop');
    const host = await startHost({...opts, dataDir:data,skipDefaultPlugins:true});
    try {
      const specs = ['pack:core-agent'];
      const preview = () => host.json('POST',root+'/market/plan',{json:{specs}});
      const plan = await preview();
      assert.deepEqual(plan.unresolved,[]);
      assert.equal(plan.to_install_count,3);
      assert.deepEqual(plan.steps.map(s=>s.plugin_id).sort(),[...core].sort());
      assert.ok(plan.steps.some(step=>step.permissions.includes('event:request:host.service.agent-runtime')));
      assert.match(plan.plan_sha256,/^[a-f0-9]{64}$/);
      const submit = digest => host.request('POST',root+'/install/batch',{json:{specs,plan_sha256:digest}});
      assert.equal((await submit('0'.repeat(64))).status,400);
      copyFileSync(source(core[1]),seed(core[2]));
      try {
        assert.ok((await preview()).unresolved.length);
        assert.equal((await submit(plan.plan_sha256)).status,400);
        assert.deepEqual(await host.json('GET',tasks),[]);
      } finally { copyFileSync(source(core[2]),seed(core[2])); }
      const result = await host.json('POST',root+'/install/batch',{json:{specs,plan_sha256:plan.plan_sha256}});
      assert.equal(result.enqueued_tasks.length,3);
      for(const task of result.enqueued_tasks) {
        const done = await host.pollPluginTask(task.id);
        assert.equal(done.status,'done',done.error);
      }
      assert.equal((await preview()).to_install_count,0);
      assert.equal((await host.request('GET',agent+'/sessions')).status,200);
    } finally { await host.stop(); }
    const restarted = await startHost({...opts,dataDir:data});
    try {
      assert.equal((await settled(restarted)).status,'completed');
      assert.deepEqual(await restarted.json('GET',tasks),[]);
      const profile=join(data,'profiles/desktop');
      assert.deepEqual(readdirSync(join(profile,'installed')).filter(s=>s.startsWith('agistack.')),[]);
      const parallel=[];
      for(const digest of readdirSync(join(profile,'artifacts'))) {
        assert.match(digest,/^[a-f0-9]{64}$/);
        const manifest=JSON.parse(readFileSync(join(profile,'artifacts',digest,'agistack-plugin.json'),'utf8'));
        assert.equal(manifest.runtime.parallel,true);
        const release=await restarted.json('GET',root+'/'+manifest.id+'/release');
        assert.equal(release.artifact,digest);
        assert.equal(release.previous_artifact,null);
        parallel.push(manifest.id);
      }
      assert.deepEqual(parallel.sort(),[...core].sort());
      assert.equal((await restarted.request('GET',agent+'/sessions')).status,200);
    } finally { await restarted.stop(); }
  });

  await t.test('Cloud installs the UI without desktop tools and denies members access to provisioning',async child=>{
    kit.trust(dataDir,'cloud');
    const {host,adminAuth} = await startCloudWithSuperadmin(child,{
      adminPassword: randomSecret()+'!Aa',hostOpts:{...opts,profile:'cloud'},
    });
    const state = await settled(host,adminAuth);
    assert.deepEqual(state.installed_plugins,cloud);
    assert.ok(state.completed);
    const {member} = await provisionTenantActors(host,adminAuth,{tenantId:'second',tenantName:'Second'});
    const {slots} = await host.json('GET','/api/v1/ui/assembly',{auth:member.auth});
    assert.ok(slots.some(s=>s.plugin_id==='agistack.rightbar' && s.slot==='workspace.rightbar' && s.module_url));
    assert.ok(!slots.some(s=>s.plugin_id==='agistack.dev-workspace'));
    for (const [method,path,json] of [['GET',bootstrap],['POST',bootstrap+'/retry'],['GET',root+'/market/packs'],
      ['POST',root+'/market/plan',{specs:core}],['POST',root+'/install/batch',{specs:core,plan_sha256:'0'.repeat(64)}]]) {
      assert.equal((await host.request(method,path,{auth:member.auth,json})).status,403,path);
    }
  });

  for (const profile of ['headless','acp']) {
    await t.test(profile+' waits for first boot before the first model turn',()=>{
      kit.trust(dataDir,profile);
      const message = 'first-boot-turn';
      const input = profile==='acp' ? ['initialize','session/new','session/prompt'].map((method,id)=>
        JSON.stringify({jsonrpc:'2.0',method,id,params:{sessionId:'fresh',prompt:[{type:'text',text:message}]}})).join('\n')+'\n' : '';
      const result = spawnSync(assertBinaryExists('host'),[
        '--profile',profile,'--workspace',workspaceDir,'--data-dir',dataDir,
        ...(profile==='headless'?['--prompt',message]:[]),
      ],{input,encoding:'utf8',timeout:DEFAULT_TIMEOUT_MS,cwd:workspaceDir,env:{...env,AGISTACK_SEED_PLUGINS_DIR:seeds,AGISTACK_MODELS_DEV_OFFLINE:'1'}});
      assert.equal(result.status,0,result.stderr.slice(-450));
      assert.deepEqual(diskState(profile).installed_plugins,headless);
      assert.ok(diskState(profile).completed);
      const frames=result.stdout.trim().split('\n').map(line=>JSON.parse(line));
      const output=profile==='acp'?frames.find(f=>f.id===2)?.result?.text:frames.at(-1).final_text;
      assert.match(output,/first-boot-turn/);
    });
  }
});
