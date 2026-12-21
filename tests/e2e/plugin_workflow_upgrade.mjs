// Run against a compiled Host. Only the disposable publisher, sessions and mock model are used.
import assert from 'node:assert/strict';
import {mkdirSync, readFileSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
import {once} from 'node:events';
import {waitUntil} from './lib/env.mjs';
import test from 'node:test';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {findEventsByType, installLocalPluginAndWait} from './lib/scenario_helpers.mjs';
import {signedPackages} from './lib/signed_packages.mjs';
import {release} from './lib/stream_upgrade.mjs';

const workflows = '/api/v1/p/agistack.workflows/workflows';
const route = workflows + '/same/run';
const control = '/api/v1/plugins/agistack.workflows';

function packages(kit) {
  const [first, second] = release(kit, 'workflows', [
    ['backend/src/policy.rs', 'const AGENT_PREFIX: &str = "";', 'const AGENT_PREFIX: &str = "v2: ";'],
  ], false);
  const source = join(kit.stage,'release-workflows');
  const manifest = join(source,'agistack-plugin.toml');
  const next = readFileSync(manifest,'utf8').replace(/^(version = "\d+\.\d+\.)(\d+)"/m,
    (_,base,n) => base + (Number(n)+1) + '"');
  writeFileSync(manifest,next);
  const third = kit.pack('workflows',source,{cacheKey:'workflows-third'});
  // 0.3.0 added only UI grants. A UI migration cannot authorize the
  // journal capability introduced in the next release.
  writeFileSync(manifest,next.replace(/^version = ".+"$/m,'version = "0.3.0"')
    .replace('    "storage:journal:self",\n',''));
  const uiOnly = kit.pack('workflows',source,{cacheKey:'workflows-ui-only'});
  // Reproduce the pre-slot delegate through the same signing path.
  const delegate = next.replace('parallel = true\n','')
    .replace(/^version = ".+"$/m,'version = "0.2.2"')
    .replace('    "storage:journal:self",\n','')
    .replace(/^    "ui:.+",$\n/gm,'')
    .replace(/\[\[ui.slots\]\][\s\S]*$/,'[assets]\n');
  writeFileSync(manifest,delegate);
  writeFileSync(join(source,'backend/src/guest.rs'),
    'agistack_plugin_sdk::delegate_service!(WorkflowsGuest, WorkflowsGuestFactory, "workflows");\n');
  const legacy = kit.pack('workflows',source,{cacheKey:'workflows-legacy'});
  return {first, second, third, legacy, uiOnly};
}

const definition = name => ({id:'same', name, steps:[
  {kind:'parallel',id:'group',branches:[
    {kind:'agent_prompt',id:'prefix',prompt:name+' start {{input.code}}'},
    {kind:'approval_gate',id:'gate',prompt:name+' confirm {{input.code}}?'},
  ]},
  {kind:'agent_prompt',id:'suffix',prompt:name+' finish {{input.code}}'},
]});

function approval(run) {
  const gate = run.steps.find(s=>s.kind==='approval_gate' && s.status==='awaiting_approval');
  return {session_id:run.session_id, decision:{
    run_id:run.run_id,approval_call_id:JSON.parse(gate.output).approval_call_id,approve:true,
  }};
}

test('signed workflows preserve definition, inputs, completed branches and policy across reboot and rollback',
  {timeout:600000}, async t => {
    const kit = signedPackages();
    const mock = await startMockLlm();
    let host;
    t.after(async()=>{
      await host?.stop({keepDirs:true});
      await mock.close();
      kit.cleanup();
    });
    const {first, second, third, legacy, uiOnly} = packages(kit);
    const options = {...kit.options, skipDefaultPlugins:true};
    host = await startHost(options);
    await kit.install(host,['llm-router','agent-runtime']);
    mock.setDefaultTurn({text:'Finished'});
    assert.equal((await host.configureMockLlm(mock)).ok,true);

    const post = (url,json) => host.json('POST',url,{json});
    const get = url => host.json('GET',url);
    const inspect = (run,sid=run.session_id) =>
      workflows + '?' + new URLSearchParams({session_id:sid,run_id:run.run_id});
    const publish = async (pkg,busy=false) => {
      const job = await installLocalPluginAndWait(host,pkg,{acceptRisk:false});
      if (busy) {
        assert.equal(job.status,'failed');
        assert.match(job.error,/parallel_slots_busy/);
        return;
      }
      assert.equal(job.status,'done',job.error);
      assert.equal(job.needs_restart,false);
      return get(control+'/release');
    };
    const start = async (name,code,register=true) => {
      const {session_id} = await host.createSession({title:name});
      if (register) await post(workflows,definition(name));
      const run = await post(route,{session_id,input:{code,hidden:'private-input'}});
      assert.equal(run.status,'awaiting_approval');
      assert.equal(JSON.parse(run.steps[1].output).prompt,name+' confirm '+code+'?');
      assert.equal(run.steps[0].status,'completed');
      assert.equal(Object.hasOwn(run,'checkpoint'),false);
      assert.equal(JSON.stringify(run).includes('private-input'),false);
      return run;
    };
    const resume = async (run,name,code,prefix) => {
      const original = approval(run);
      const result = await post(route,original);
      assert.equal(result.status,'completed');
      assert.deepEqual(result.steps[0],run.steps[0]);
      assert.ok(result.steps.every(step=>step.status==='completed'));
      assert.deepEqual(await post(route,original),result);
      const opposite = {...original,decision:{...original.decision,approve:false}};
      assert.equal((await host.request('POST',route,{json:opposite})).status,409);
      const rows = await get('/api/v1/p/agistack.agent-runtime/sessions/'+run.session_id+'/events');
      const prompts = findEventsByType(rows,'user_message').map(e=>JSON.stringify(e));
      assert.equal(prompts.length,2);
      for (const [i,verb] of ['start','finish'].entries()) {
        assert.ok(prompts[i].includes(prefix+name+' '+verb+' '+code));
        assert.equal(prompts[i].includes('v2: '),!!prefix);
      }
      return result;
    };

    const initial = await installLocalPluginAndWait(host,legacy,{acceptRisk:false});
    assert.equal(initial.status,'done',initial.error);
    const denied = await installLocalPluginAndWait(host,first,{acceptRisk:false});
    assert.equal(denied.status,'failed');
    assert.match(denied.error,/additional permissions/);
    const full = await post('/api/v1/plugins/inspect',{spec:first});
    assert.ok(!full.ui_module_migration);
    const preview = await post('/api/v1/plugins/inspect',{spec:uiOnly});
    assert.match(preview.ui_module_migration,/^[0-9a-f]{64}$/);
    const migrate = async key => {
      const job = await post('/api/v1/plugins/install',{spec:uiOnly,
        expected_sha256:preview.package_sha256,ui_module_migration:key});
      return host.pollPluginTask(job.id);
    };
    assert.equal((await migrate('0'.repeat(64))).status,'failed');
    const accepted = await migrate(preview.ui_module_migration);
    assert.equal(accepted.status,'done',accepted.error);
    assert.equal(accepted.needs_restart,false);
    assert.equal((await installLocalPluginAndWait(host,first,{acceptRisk:false})).status,'failed');
    await host.stop({keepDirs:true});
    // Test current signed packages on a fresh profile with their own grants.
    options.dataDir = join(kit.stage,'current-data');
    mkdirSync(options.dataDir);
    host = await startHost(options);
    await kit.install(host,['llm-router','agent-runtime']);
    assert.equal((await host.configureMockLlm(mock)).ok,true);
    const v1 = await publish(first);
    const old = await start('One','A');
    const pid = host.child.pid;
    const v2 = await publish(second);
    assert.equal(host.child.pid,pid);
    assert.equal(v2.previous_artifact,v1.artifact);
    const fresh = await start('Two','B');
    assert.deepEqual(await get(inspect(old)),old);
    await host.stop({keepDirs:true});
    host = await startHost(options);
    await publish(third,true);
    assert.deepEqual(await get(inspect(old)),old);
    assert.deepEqual(await get(inspect(fresh)),fresh);
    assert.equal((await host.request('GET',inspect(old,fresh.session_id))).status,404);
    const wrong = {...approval(old),session_id:fresh.session_id};
    assert.equal((await host.request('POST',route,{json:wrong})).status,409);
    const changed = {...approval(old),input:{code:'B'}};
    assert.equal((await host.request('POST',route,{json:changed})).status,409);
    const done = await resume(old,'One','A','');

    const current = await get(control+'/release');
    const livePid = host.child.pid;
    const task = await post(control+'/rollback/'+current.revision);
    const rolled = await host.pollPluginTask(task.id);
    assert.equal(rolled.status,'done',rolled.error);
    assert.equal(rolled.needs_restart,false);
    assert.equal(host.child.pid,livePid);
    assert.equal((await get(control+'/release')).artifact,v1.artifact);
    assert.equal((await get(workflows)).find(d=>d.id==='same').name,'Two');
    await publish(third,true);
    // Same stored workflow. A fresh run after rollback must use V1 while
    // the still waiting V2 run keeps its original prompts and checkpoint.
    const restored = await start('Two','C',false);
    await resume(restored,'Two','C','');
    const newer = await resume(fresh,'Two','B','v2: ');
    await publish(third);
    assert.deepEqual(await post(route,approval(old)),done);
    assert.deepEqual(await post(route,approval(fresh)),newer);

    // The original runs did not require either optional provider. Missing
    // PTC must stop execution before the next step. A newly installed PTC
    // still receives the registered source verbatim.
    const ptcRoute = workflows+'/optional/run';
    await post(workflows,{id:'optional',name:'Optional',steps:[
      {kind:'ptc',id:'probe',source:'return "{{input.code}}";'},
      {kind:'approval_gate',id:'confirm',prompt:'Approve?'},
    ]});
    const probe = {session_id:fresh.session_id,input:{code:'do not evaluate'}};
    const missing = await post(ptcRoute,probe);
    assert.equal(missing.status,'failed');
    assert.equal(missing.steps.length,1);
    await kit.install(host,['ptc-wasm']);
    const supported = await post(ptcRoute,probe);
    assert.equal(supported.status,'awaiting_approval');
    assert.equal(supported.steps[0].output,'{{input.code}}');
    const choice = approval(supported);
    choice.decision.approve=false;
    assert.equal((await post(ptcRoute,choice)).status,'rejected');

    // Kill only this test's disposable child while a claimed continuation
    // is inside the model. The checkpoint already has a durable operation
    // binding, so recovery must query that operation without resending it.
    const interruptedRoute = workflows+'/interrupt/run';
    await post(workflows,{id:'interrupt',name:'Crash recovery',steps:[
      {kind:'ptc',id:'finished',source:'return "prefix";'},
      {kind:'approval_gate',id:'ready',prompt:'Continue once?'},
      {kind:'agent',id:'inflight',prompt:'single workflow turn under process loss'},
    ]});
    const {session_id} = await host.createSession({title:'Workflow interrupted by shutdown'});
    const pending = await post(interruptedRoute,{session_id});
    const decision = approval(pending);
    const paused = Promise.withResolvers();
    let started = false;
    mock.enqueueTurn({text:['part','end'],beforeChunk:i=>{
      if (i===1) {
        started=true;
        return paused.promise;
      }
    }});
    const inflight = host.request('POST',interruptedRoute,{json:decision,timeoutMs:60000})
      .catch(()=>null);
    let claimed;
    try {
      await waitUntil(()=>started,{label:'approved step reached model'});
      claimed = await get(inspect(pending));
      assert.equal(claimed.status,'running');
      assert.equal(claimed.steps.length,3);
      assert.equal(claimed.steps[2].step_id,'inflight');
      assert.equal(claimed.steps[2].status,'resumable');
      assert.match(JSON.parse(claimed.steps[2].output).operation_id,/^wfstep-[0-9a-f-]{36}$/);
      const exited = once(host.child,'exit');
      assert.ok(host.child.kill('SIGKILL'));
      await exited;
    } finally {
      paused.resolve();
    }
    await inflight;
    await host.stop({keepDirs:true});
    const count = mock.requests.length;
    host = await startHost(options);
    const stopped = await get(inspect(pending));
    assert.deepEqual(stopped,{...claimed,status:'resumable'});
    assert.deepEqual(stopped.steps[0],pending.steps[0]);
    assert.equal(stopped.steps[1].status,'completed');
    assert.deepEqual(await post(interruptedRoute,decision),stopped);
    const checked = await post(interruptedRoute,{session_id,resume_run_id:stopped.run_id});
    assert.equal(checked.run_id,stopped.run_id);
    assert.deepEqual(checked.steps.slice(0,2),stopped.steps.slice(0,2));
    const events = await get('/api/v1/p/agistack.agent-runtime/sessions/'+session_id+'/events');
    assert.equal(findEventsByType(events,'user_message').length,1);
    assert.equal(mock.requests.length,count);

    // The same session is now authorized through the optional workspace
    // provider. A file edit must affect only the next run, even if two
    // different approvals share a human-readable step label.
    await kit.install(host,['dev-workspace']);
    const dir = join(options.workspaceDir,'.agents','workflows');
    mkdirSync(dir,{recursive:true});
    const save = label => writeFileSync(join(dir,'workspace.yaml'),[
      'id: workspace', 'name: Workspace file', 'steps:',
      '  - kind: approval_gate','    id: confirm','    prompt: '+label+' begin',
      '  - kind: approval_gate','    id: confirm','    prompt: '+label+' end',
    ].join('\n'));
    const session = await host.createSession({title:'Workflow in current workspace'});
    const localRoute = workflows+'/workspace/run';
    const startLocal = () => post(localRoute,{session_id:session.session_id});
    save('Original');
    const firstGate = await startLocal();
    assert.equal(JSON.parse(firstGate.steps[0].output).prompt,'Original begin');
    save('Edited');
    const edited = await startLocal();
    assert.equal(JSON.parse(edited.steps[0].output).prompt,'Edited begin');
    const secondGate = await post(localRoute,approval(firstGate));
    assert.equal(JSON.parse(secondGate.steps[1].output).prompt,'Original end');
    assert.notEqual(approval(firstGate).decision.approval_call_id,approval(secondGate).decision.approval_call_id);
    assert.deepEqual(await post(localRoute,approval(firstGate)),secondGate);
    assert.equal((await post(localRoute,approval(secondGate))).status,'completed');
    const rejectEdit = approval(edited);
    rejectEdit.decision.approve=false;
    assert.equal((await post(localRoute,rejectEdit)).status,'rejected');
  });
