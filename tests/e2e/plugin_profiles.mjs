// Run after building the host. Every profile has a separate install root.
import assert from 'node:assert/strict';
import {randomBytes} from 'node:crypto';
import {spawnSync} from 'node:child_process';
import {readFileSync, writeFileSync, readdirSync} from 'node:fs';
import {join} from 'node:path';
import {test} from 'node:test';
import {signedPackages} from './lib/signed_packages.mjs';
import {release} from './lib/stream_upgrade.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {assertBinaryExists,DEFAULT_TIMEOUT_MS,waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startCloudWithSuperadmin, provisionTenantActors, installLocalPluginAndWait} from './lib/scenario_helpers.mjs';

const agent = '/api/v1/p/agistack.agent-runtime';
const llm = '/api/v1/p/agistack.llm-router';
const message = 'package-turn-42';
const local = {provider_id: 'local', model: 'echo', activate: true};

test('signed observability changes the token summary independently of the Agent',async t=>{
  const kit=signedPackages();
  const mock=await startMockLlm();
  let host;
  t.after(async()=>{await host?.stop();await mock.close();kit.cleanup();});
  const [first,next]=release(kit,'observability',[
    ['backend/src/lib.rs',/host\.events_request\(TOPIC_AGENT_TELEMETRY_SUMMARY, json!\(\{\}\)\)\s*\.await\?/,
      `let mut summary = $&;
       let total = summary["prompt_tokens"].as_u64().unwrap_or_default()
           + summary["completion_tokens"].as_u64().unwrap_or_default();
       summary["total_tokens"] = json!(total);
       summary`],
  ],false);
  host=await startHost(kit.options);
  const pid=host.child.pid;
  await kit.install(host,['llm-router','agent-runtime']);
  await host.configureMockLlm(mock);
  const {session_id}=await host.createSession({title:'Token accounting'});
  const control='/api/v1/plugins/agistack.observability';
  const endpoint='/api/v1/p/agistack.observability/summary';
  const summary=()=>host.json('GET',endpoint);
  const publish=async pkg=>{
    const job=await installLocalPluginAndWait(host,pkg,{acceptRisk:false});
    assert.equal(job.status,'done',job.error);
    assert.equal(job.needs_restart,false);
    assert.equal(host.child.pid,pid);
  };
  const turn=async (prompt_tokens,completion_tokens)=>{
    mock.enqueueTurn({text:'Recorded',usage:{prompt_tokens,completion_tokens}});
    await host.json('POST',agent+'/sessions/'+session_id+'/messages',{json:{message:'Usage '+prompt_tokens}});
  };
  await publish(first);
  await turn(97,13);
  const original=await summary();
  assert.equal(original.total_turns,1);
  assert.equal(original.total_tokens,undefined);
  await publish(next);
  assert.deepEqual(await summary(),{...original,total_tokens:110});
  await turn(47,3);
  const {total_tokens,...raw}=await summary();
  assert.equal(total_tokens,160);
  assert.equal(raw.total_turns,2);
  const {revision}=await host.json('GET',control+'/release');
  const job=await host.json('POST',control+'/rollback/'+revision,{json:{}});
  const rolled=await host.pollPluginTask(job.id);
  assert.equal(rolled.status,'done',rolled.error);
  assert.equal(rolled.needs_restart,false);
  assert.deepEqual(await summary(),raw);
  assert.equal(host.child.pid,pid);
});

test('signed package bootstrap, lifecycle and four runtime profiles', async t => {
  const kit = signedPackages();
  t.after(() => kit.cleanup());
  const {dataDir,workspaceDir,env} = kit.options;
  const args = ids => ids.flatMap(id => ['--plugin-package',kit.pack(id)]);
  const minimal = args(['llm-router','agent-runtime']);
  const run = (profile,extraArgs,input = '') => spawnSync(assertBinaryExists('host'),[
    '--profile',profile,'--workspace',workspaceDir,'--data-dir',dataDir,...extraArgs,
  ],{input,encoding:'utf8',timeout:DEFAULT_TIMEOUT_MS,cwd:workspaceDir,env:{...env,AGISTACK_MODELS_DEV_OFFLINE:'1'}});

  await t.test('1. untrusted, damaged and missing prerequisites leave no partial installs', () => {
    assert.notEqual(run('headless',minimal).status,0);
    kit.trust(dataDir,'headless');
    const missing = run('headless',args(['llm-router','observability']));
    assert.match(missing.stderr,/capability:agent-runtime/);
    const bad = join(kit.stage,'bad.agipkg');
    const data = readFileSync(kit.pack('agent-runtime'));
    writeFileSync(bad,data.subarray(0,Math.floor(data.length/2)));
    assert.notEqual(run('headless',[...minimal,'--plugin-package',bad]).status,0);
    assert.deepEqual(readdirSync(join(dataDir,'profiles/headless/installed')),[]);
  });

  await t.test('1. repeated bootstrap respects user toggles and safe mode',async () => {
    kit.trust(dataDir,'desktop');
    const boot = {...kit.options,extraArgs:[...args(['observability']),...minimal]};
    const endpoint = '/api/v1/p/agistack.observability/summary';
    const toggle = '/api/v1/plugins/agistack.observability/toggle';
    const first = await startHost(boot);
    try {
      const summary = await first.json('GET',endpoint);
      assert.equal(summary.handled,undefined);
      assert.ok(Object.keys(summary).length);
      const url='/api/v1/plugins/agistack.observability/permissions';
      const row=(await first.json('GET','/api/v1/plugins')).plugins.find(p=>p.id==='agistack.observability');
      const grants=row.permissions_granted;
      const setGrants=granted_permissions=>first.json('PUT',url,{json:{granted_permissions}});
      await setGrants(grants.filter(cap=>cap!=='event:request:agent.telemetry.summary'));
      assert.ok(!(await first.request('GET',endpoint)).ok);
      await setGrants(grants);
      assert.equal((await first.request('GET',endpoint)).status,200);
      await first.json('POST',toggle,{json:{enabled:false}});
    } finally {await first.stop();}
    const safe = await startHost({...boot,disableExternalPlugins:true});
    try { assert.equal((await safe.request('GET',agent+'/sessions')).status,503); }
    finally {await safe.stop();}
    const restarted = await startHost(boot);
    try {
      assert.equal((await restarted.request('GET',endpoint)).status,503);
      await restarted.json('POST',toggle,{json:{enabled:true}});
      assert.equal((await restarted.request('GET',endpoint)).status,200);
    } finally {await restarted.stop();}
  });

  await t.test('2. CLI prompt and ACP JSON-RPC use the installed Agent', () => {
    const headless = run('headless',[...minimal,'--prompt',message]);
    assert.equal(headless.status,0,headless.stderr.slice(-450));
    assert.match(JSON.parse(headless.stdout.trim().split('\n').at(-1)).final_text,/package-turn-42/);
    kit.trust(dataDir,'acp');
    const input = ['initialize','session/new','session/prompt'].map((method,id) =>
      JSON.stringify({jsonrpc:'2.0',method,id,params:{sessionId:'roundtrip',prompt:[{type:'text',text:message}]}})).join('\n')+'\n';
    const acp = run('acp',minimal,input);
    assert.equal(acp.status,0,acp.stderr.slice(-450));
    const frames = acp.stdout.trim().split('\n').map(s=>JSON.parse(s));
    assert.ok(frames.some(f=>f.method==='session/update'));
    assert.match(frames.find(f=>f.id===2)?.result?.text,/package-turn-42/);
  });

  for (const profile of ['desktop','cloud']) {
    await t.test('2. '+profile+' configures an actual model and persists a real turn', async child => {
      kit.trust(dataDir,profile);
      const opts = {...kit.options,profile,extraArgs:minimal};
      const {host,adminAuth:auth} = profile === 'desktop'
        ? {host:await startHost(opts)}
        : await startCloudWithSuperadmin(child,{adminPassword:randomBytes(20).toString('hex')+'!Aa',hostOpts:opts});
      if (profile==='desktop') child.after(()=>host.stop());
      assert.equal((await host.json('POST',llm+'/configure',{auth,json:local})).ok,true);
      assert.equal((await host.request('PUT',agent+'/permissions',{auth,json:{}})).status,400);
      const session_id = 'e2e-'+profile;
      await host.createSession({session_id,title:message},auth);
      const path=agent+'/sessions/'+session_id;
      const result = await host.json('POST',path+'/messages',{auth,json:{message}});
      assert.match(result.final_text,/package-turn-42/);
      assert.ok(JSON.stringify(await host.json('GET',path+'/events',{auth})).includes(message));
      assert.equal((await host.request('GET',agent+'/sessions/search?q=package',{auth})).status,200);
      if(profile==='desktop') {
        const mock=await startMockLlm();
        child.after(()=>mock.close());
        await host.configureMockLlm(mock);
        const {promise,resolve}=Promise.withResolvers();
        let blocked=false;
        mock.enqueueTurn({text:'not committed',beforeChunk:async()=>{blocked=true;await promise;}});
        const pending=host.json('POST',path+'/messages',{json:{message:'cancel-me'}});
        try {
          await waitUntil(()=>blocked,{label:'model request started',timeoutMs:6000});
          const samples=await Promise.all(Array.from({length:24},async()=>{
            const start=performance.now();
            await host.json('GET',agent+'/sessions',{timeoutMs:4000});
            return performance.now()-start;
          }));
          child.diagnostic('24 reads during blocked model, P95 '+samples.sort((a,b)=>a-b)[22].toFixed(1)+' ms');
          assert.equal((await host.json('POST',path+'/cancel',{json:{},timeoutMs:4000})).cancelled,true);
        } finally {resolve();}
        assert.equal((await pending).reason,'aborted');
        await host.json('POST',llm+'/configure',{json:local});
        assert.match((await host.json('POST',path+'/messages',{json:{message:'resumed'}})).final_text,/resumed/);
      }
      if(profile==='cloud') {
        const actors = await provisionTenantActors(host,auth,{tenantId:'second',tenantName:'Second'});
        const member = actors.member.auth;
        const secondId='tenant-local';
        await host.createSession({session_id:secondId}, member);
        const sessions=await Promise.all(Array.from({length:16},(_,i)=>host.json('GET',agent+'/sessions',{auth:i%2?member:auth})));
        for(let i=1;i<sessions.length;i+=2){
          assert.ok(sessions[i].some(s=>s.session_id===secondId));
          assert.ok(sessions[i].every(s=>s.session_id!==session_id));
        }
        assert.ok([403,404].includes((await host.request('GET',path,{auth:member})).status));
        assert.equal((await host.request('PUT',agent+'/permissions',{auth:member,json:{preset:'full_access'}})).status,403);
        assert.equal((await host.request('POST',llm+'/configure',{auth:member,json:local})).status,403);
      }
    });
  }
});
