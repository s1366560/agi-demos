// Run with node --test tests/e2e/plugin_tasks.mjs after building agistack-host.
import assert from 'node:assert/strict';
import test from 'node:test';
import {DatabaseSync} from 'node:sqlite';
import {randomBytes} from 'node:crypto';
import {copyFileSync, cpSync, existsSync, mkdirSync, readFileSync, symlinkSync, writeFileSync} from 'node:fs';
import {join,resolve} from 'node:path';
import {signedPackages} from './lib/signed_packages.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {assertBinaryExists,waitUntil} from './lib/env.mjs';
import {extractToolResultText, findToolResults, findEventsByType, installLocalPluginAndWait, startCloudWithSuperadmin, provisionTenantActors} from './lib/scenario_helpers.mjs';

const api = '/api/v1/p/agistack.';
const bot = api + 'bot';
const workflows = api + 'workflows/workflows';
const schedules = api + 'orchestration/schedules';

const legacySchedules = api + 'orchestration/legacy';
const legacyBots = bot + '/legacy';
const oldSchedule = {id:'legacy-1',scope_id:'default',owner_tenant_id:'default',name:'Restored',
  prompt:'Review this schedule',spec:{kind:'after',after_seconds:3600},enabled:true,created_at_ms:100};
const oldBots = {revision:12,bots:[{id:'bot-1',name:'Prior Bot',system_prompt:'Old instructions'}],
  messages:[{room_id:'default',text:'History remains in the source export'}]};

// Write the v1 guest's exact KV representation while the disposable Host is offline.
function seedV1(dataDir,sid) {
  const db = new DatabaseSync(join(dataDir,'agistack.db'));
  try {
    const insert = db.prepare('INSERT INTO runtime_settings(namespace,value_json,updated_at_ms) VALUES(?,?,?)');
    insert.run('kv:default:agistack.plan-todo:plan:'+sid, JSON.stringify({session_id:sid,mode:'plan',plan:null,updated_at_ms:100}), 100);
    insert.run('kv:default:agistack.plan-todo:todos:'+sid, JSON.stringify([{id:'one',content:'Legacy todo',status:'pending'}]), 100);
    insert.run('kv:default:agistack.orchestration:goal:'+sid, JSON.stringify({title:'Legacy goal',acceptance_criteria:[],updated_at_ms:100}), 100);
    insert.run('kv:default:agistack.workflows:registered_workflows:v1', JSON.stringify({old:{id:'old',name:'Legacy workflow',steps:[{kind:'agent',id:'one',prompt:'Do not execute'}]}}), 100);
    insert.run('kv:default:agistack.orchestration:schedule_unconfirmed:prior', JSON.stringify({schedule_id:'prior',session_id:sid,due_ms:100}), 100);
    insert.run('kv:other:agistack.orchestration:schedule_unconfirmed:other', JSON.stringify({schedule_id:'private',session_id:'other',due_ms:100}), 100);
    insert.run('kv:default:agistack.bot:bot_state:v1', JSON.stringify(oldBots), 100);
    insert.run('kv:default:agistack.orchestration:schedules:v1', JSON.stringify([oldSchedule]), 100);
  } finally {
    db.close();
  }
}

test('signed task packages persist approvals, schedules and Bot receipts', async t => {
  const kit = signedPackages();

  const mock = await startMockLlm();
  let host;
  t.after(async () => {
    await host?.stop({keepDirs:true});
    await mock.close();
    kit.cleanup();
  });
  const {dataDir,workspaceDir} = kit.options;
  const acpDataDir = join(kit.stage, 'acp-data');
  mkdirSync(acpDataDir, {recursive:true});
  kit.trust(acpDataDir, 'acp');
  kit.options.env.AGISTACK_BOT_ACP_ENDPOINTS = JSON.stringify([{
    name:'external', transport:'local_stdio', tenant_id:'default', user_id:'local-owner',
    command:assertBinaryExists('host'), cwd:workspaceDir, args:[
      '--profile','acp','--data-dir',acpDataDir,'--workspace',workspaceDir,
      '--plugin-package',kit.pack('llm-router'),'--plugin-package',kit.pack('agent-runtime'),
    ],
  }]);
  host = await startHost(kit.options);
  await kit.install(host, ['llm-router','agent-runtime','plan-todo','tools-workspace','workflows','orchestration','bot','bot-agent-bridge','bot-acp']);
  const get = path => host.json('GET', path);
  const post = (path, json) => host.json('POST', path, {json});
  const {session_id: sid} = await host.createSession({title:'signed tasks'});
  const session = api + 'agent-runtime/sessions/' + sid;
  const plan = api + 'plan-todo/sessions/' + sid;
  const configured = await host.configureMockLlm(mock);
  assert.equal(configured.ok, true);
  await host.json('PUT', plan + '/mode', {json:{mode:'plan'}});
  mock.enqueueTurns([
    {toolCalls:[
      {id:'blocked-write', name:'write', arguments:{path:'blocked.txt',content:'Must not be created'}},
      {id:'submit', name:'submit_plan', arguments:{title:'Signed plan', content_markdown:'Review steps'}},
    ]},
    {text:'Plan ready'},
  ]);
  await post(session + '/messages', {message:'Plan one change'});
  const events = await get(session + '/events');
  const [blocked] = findToolResults(events, 'blocked-write');
  assert.equal(blocked?.is_error, true);
  assert.equal(existsSync(join(host.workspaceDir,'blocked.txt')),false);
  assert.match(extractToolResultText(blocked), /PLAN_MODE_ACTIVE/);
  assert.equal(findToolResults(events, 'submit')[0]?.is_error, false);
  const current = await get(plan + '/plan');
  assert.equal(current.status, 'pending_approval');
  const decision = {approve:true, version:current.version};
  for (const [json, status] of [[{},400],[{approve:'yes', version:1},400],[{...decision, version:0},409]]) {
    assert.equal((await host.request('POST',plan+'/plan/approve',{json})).status, status);
  }
  assert.equal((await get(plan + '/mode')).mode,'plan');
  mock.enqueueTurns([{text:'Proceeding'}]);
  const approved = await post(plan + '/plan/approve',decision);
  assert.equal(approved.plan.status,'approved');
  assert.equal(approved.turn.reason,'completed');
  assert.ok(approved.receipt.operation_id);
  assert.deepEqual((await post(plan+'/plan/approve',decision)).receipt,approved.receipt);
  assert.equal((await host.request('POST',plan+'/plan/approve',{json:{...decision,approve:false}})).status,409);

  await post(workflows, {id:'nested',name:'Nested approvals',steps:[
    {kind:'parallel',id:'outer',branches:[
      {kind:'parallel',id:'inner',branches:[{kind:'approval_gate',id:'confirm',prompt:'Continue?'}]},
    ]},
    {kind:'agent_prompt',id:'after',prompt:'Only after approval'},
  ]});
  const waiting = await post(workflows+'/nested/run',{session_id:sid});
  assert.equal(waiting.status,'awaiting_approval');
  assert.deepEqual(waiting.steps.map(step => step.step_id), ['confirm','inner','outer']);
  assert.ok(waiting.steps.every(step => step.status === 'awaiting_approval'));

  const targets = ['agent:default','acp:external'];
  const caps = await get(bot+'/capabilities');
  for (const target of targets) assert.ok(caps.targets.includes(target),target);
  const saved = await post(bot+'/bots',{name:'Signed Bot', targets,workspace:'.',tools:['list']});
  assert.ok(saved.id);
  assert.equal((await get(bot+'/operations/missing')).status,'not_found');
  const message = {message_id:'task-message',conversation_id:'bot:'+saved.id,text:'One task'};
  const decide = args => ({toolCalls:[{id:'decide', name:'bot_decide', arguments:args}]});
  mock.enqueueTurn(decide({action:'delegate', text:'Check both reports', assignments:[
    {target:targets[0],objective:'private-report'},
    {target:targets[1],objective:'external-report'},
  ]}));
  mock.setDefaultTurn(({body}) => {
    const tool = body.tools?.find(t => t.function?.name === 'bot_decide');
    if (!tool) {
      if (JSON.stringify(body).includes('external-report')) return {text:'External ACP completed external-report'};
      return {text:'Agent completed its private report'};
    }
    if (tool.function.parameters.properties.action.enum.includes('wait')) return decide({action:'wait', text:''});
    return decide({action:'answer', text:'Both reports received', verified:true, verification:'Both child results'});
  });
  const receipt = await post(bot+'/messages',message);
  assert.ok(receipt.task_id);
  assert.deepEqual(await post(bot+'/messages',message),receipt);
  assert.ok((await get(bot+'/snapshot')).tasks.some(task => task.task_id === receipt.task_id));
  const task = async () => (await get(bot+'/snapshot')).tasks.filter(t => t.root_task_id === receipt.task_id);
  await waitUntil(async () => {
    const root = (await task()).find(t => t.task_id === receipt.task_id);
    return ['completed','failed','waiting_approval','waiting_input'].includes(root?.state);
  },{label:'Bot delegates and reviews both replies'});
  const tasks = await task();
  assert.equal(tasks.length,3,JSON.stringify(tasks.map(({state,result,target}) => ({state,result,target}))));
  assert.ok(tasks.every(t => t.state === 'completed'),JSON.stringify(tasks.map(({state,result,target}) => ({state,result,target}))));
  assert.match(tasks.find(t => t.target === targets[0]).result,/private report/);
  assert.match(tasks.find(t => t.target === targets[1]).result,/external-report/);

  // A Bot owns a task, not an Agent session. Keep an actual Agent in Plan
  // mode while the signed workspace provider lists a fresh file for this Bot.
  await host.json('PUT', plan + '/mode', {json:{mode:'plan'}});
  const marker = 'listed-' + randomBytes(6).toString('hex');
  writeFileSync(join(host.workspaceDir,marker),'workspace evidence');
  const scan = {...message,message_id:'bot-list',text:'Inspect this workspace'};
  let sawListing = false;
  mock.enqueueTurn(decide({action:'tool',tool:'list',arguments:{path:'.'},text:'Listing files'}));
  mock.enqueueScript(({body}) => {
    sawListing = JSON.stringify(body.messages).includes(marker);
    return decide({action:'answer',text:'Workspace listed',verified:true,verification:'Tool result'});
  });
  const listed = await post(bot+'/messages',scan);
  const completed = await waitUntil(async () => {
    const row = (await get(bot+'/snapshot')).tasks.find(t => t.task_id === listed.task_id);
    return row && ['completed','failed','waiting_approval','waiting_input','unknown'].includes(row.state) && row;
  },{timeoutMs:20000,label:'independent Bot list with Plan-Todo mounted'});
  assert.equal(completed.state,'completed',JSON.stringify(completed.failure));
  assert.ok(sawListing,'the model received the real workspace listing');
  assert.deepEqual(await post(bot+'/messages',scan),listed);
  assert.equal((await get(plan + '/mode')).mode,'plan');
  await host.json('PUT', plan + '/mode', {json:{mode:'execute'}});
  mock.setDefaultTurn({text:'Scheduled'});

  // A cumulative history larger than one guest frame must still accept appends.
  const material = {conversation_id:message.conversation_id,kind:'page',title:'History',content:'x'.repeat(96*1024)};
  const pages = [];
  for (let i=0; i<4; i++) pages.push(await post(bot+'/materials/save',{...material,title:'History '+i}));
  const oversized = await host.request('POST',bot+'/materials/save',{json:{...material,content:'x'.repeat(263000)}});
  assert.equal(oversized.status,413);
  const query = '?conversation_id='+encodeURIComponent(message.conversation_id);
  const earlier = await get(bot+'/materials'+query+'&before='+pages[2].seq);
  assert.equal(earlier.length,2);

  const scheduled = await post(schedules, {scope_id:sid,title:'Due once',kind:'after',after_seconds:3,prompt:'One scheduled turn'});
  assert.equal(scheduled.active,true);
  await host.stop({keepDirs:true});
  seedV1(dataDir,sid);
  host = await startHost(kit.options);
  assert.equal((await get(plan + '/plan')).status,'approved');
  assert.equal((await get(plan+'/plan?legacy=1')).mode,'plan');
  assert.equal((await get(plan+'/todos?legacy=1'))[0].content,'Legacy todo');
  assert.equal((await get(api+'orchestration/goals/'+sid+'?legacy=1')).title,'Legacy goal');
  assert.equal((await get(workflows+'?legacy=1'))[0].name,'Legacy workflow');
  assert.equal((await get(workflows)).some(w => w.id==='old'),false);
  assert.equal((await get(bot+'/material'+query+'&id='+pages[0].id)).content.length,material.content.length);
  assert.equal((await get(bot+'/snapshot')).bots.length,1);
  const [legacy] = await get(legacyBots);
  const claim = {id:legacy.id, digest:legacy.digest, assignee:'local-owner'};
  assert.equal((await host.request('POST',legacyBots,{json:{...claim,digest:'old'}})).status,409);
  const restored = await post(legacyBots,claim);
  assert.equal(restored.disabled,true);
  assert.equal(restored.instructions,'Old instructions');
  assert.equal((await host.request('POST',legacyBots,{json:{...claim,assignee:'someone-else'}})).status,409);
  assert.deepEqual(await get(legacySchedules),[oldSchedule]);
  const enable = {id:oldSchedule.id,created_at_ms:oldSchedule.created_at_ms,session_id:sid,activate:true};
  assert.equal((await host.request('POST',legacySchedules,{json:{...enable,activate:false}})).status,400);
  const imported = await post(legacySchedules,enable);
  assert.equal(imported.active,true);
  assert.deepEqual(await post(bot+'/messages',message),receipt);
  const readScheduled = async () => findEventsByType(await get(session+'/events'),'user_message')
    .filter(event => JSON.stringify(event).includes('One scheduled turn'));
  await waitUntil(async () => (await readScheduled()).length, {timeoutMs:15000, label:'persisted scheduled message'});
  assert.ok(JSON.stringify(await readScheduled()).includes(scheduled.id+'@'+scheduled.next_fire_at_ms));
  await waitUntil(async () => (await get(schedules+'?unconfirmed=1')).length===1, {timeoutMs:15000,label:'confirmed schedule receipt'});
  assert.deepEqual(await get(schedules+'?unconfirmed=1'),[{schedule_id:'prior',session_id:sid,due_ms:100}]);
  assert.deepEqual(await get(schedules+'?review=1'),[], 'legacy notices cannot be acted on');
  await host.stop({keepDirs:true});
  host = await startHost(kit.options);
  assert.equal((await readScheduled()).length,1);
  assert.equal((await post(legacyBots,claim)).id,restored.id);
  assert.deepEqual(await get(legacyBots+'?export=1'),oldBots);
  assert.equal((await post(legacySchedules,enable)).id,imported.id);
  assert.equal((await get(schedules+'?scope='+sid)).filter(item => item.title==='Restored').length,1);
  assert.equal((await host.configureMockLlm(mock)).ok, true);
  mock.enqueueTurns([{text:'Unblocked'}]);
  const request = {session_id:sid,decision:{
    run_id:waiting.run_id, approval_call_id:JSON.parse(waiting.steps[0].output).approval_call_id, approve:true,
  }};
  const resumed = await post(workflows+'/nested/run',request);
  assert.equal(resumed.status, 'completed');
  assert.equal(resumed.steps.at(-1).output,'Unblocked');
  assert.deepEqual(await post(workflows+'/nested/run',request),resumed);
  const opposite = {session_id:sid,decision:{...request.decision,approve:false}};
  assert.equal((await host.request('POST',workflows+'/nested/run',{json:opposite})).status,409);
  assert.equal((await get(schedules+'?scope='+sid)).find(item => item.id === scheduled.id)?.active,false);

  await t.test('Bot journals belong to one user, including within the same Cloud tenant',async child => {
    const {host:cloud,adminAuth} = await startCloudWithSuperadmin(child,{
      adminPassword:randomBytes(16).toString('hex')+'!Aa', hostOpts:{env:{...kit.options.env,AGISTACK_BOT_ACP_ENDPOINTS:'[]'}},
    });
    await kit.install(cloud,['llm-router','bot'],adminAuth);
    await kit.install(cloud,['agent-runtime','workflows','orchestration','plan-todo'],adminAuth);
    const actors = await provisionTenantActors(cloud,adminAuth,{tenantId:'task-team',tenantName:'Task Team'});
    const created = await cloud.json('POST',bot+'/bots',{auth:actors.owner.auth,json:{name:'Owner only'}});
    assert.ok(created.id);
    const mine = await cloud.json('GET',bot+'/snapshot',{auth:actors.owner.auth});
    assert.equal(mine.bots[0].id,created.id);
    const other = await cloud.json('GET',bot+'/snapshot',{auth:actors.member.auth});
    assert.equal(other.bots.length,0);
    const impersonation = await cloud.request('POST',legacyBots,{auth:actors.member.auth,json:claim});
    assert.equal(impersonation.status,403);
    const {session_id:otherSid} = await cloud.createSession({title:'Other session'},actors.owner.auth);
    const otherPlan = api+'plan-todo/sessions/'+otherSid;
    for (const path of [workflows+'?legacy=1',schedules+'?unconfirmed=1',
      schedules+'?unconfirmed=1&review=1',
      otherPlan+'/plan?legacy=1',otherPlan+'/todos?legacy=1',api+'orchestration/goals/'+otherSid+'?legacy=1']) {
      assert.equal((await cloud.request('GET',path,{auth:actors.owner.auth})).status,403,path);
    }
    assert.deepEqual(await cloud.json('GET',schedules+'?review=1',{auth:actors.owner.auth}),[]);
  });
});

// Recompile the current guest against its next patch manifest in isolation.
// The signed package and the manifest embedded by the SDK must agree.
function nextWorkflowPackage(kit) {
  const source = resolve('plugins','agistack.workflows');
  const copy = join(kit.stage,'next-workflows');
  for (const part of ['backend','locale']) {
    cpSync(join(source,part),join(copy,part),{recursive:true,filter:path=>!path.endsWith('/target')});
  }
  mkdirSync(join(copy,'ui'),{recursive:true});
  cpSync(join(source,'ui','src'),join(copy,'ui','src'),{recursive:true});
  symlinkSync(join(source,'ui','node_modules'),join(copy,'ui','node_modules'),'dir');
  const file = 'agistack-plugin.toml';
  const manifest = readFileSync(join(source,file),'utf8');
  const [,minor,patch] = manifest.match(/^version = "(\d+\.\d+)\.(\d+)"$/m);
  const version = minor+'.'+(Number(patch)+1);
  writeFileSync(join(copy,file),manifest.replace(/^version = ".*"$/m,'version = "'+version+'"'));
  const cargo = join(copy,'backend','Cargo.toml');
  writeFileSync(cargo,readFileSync(cargo,'utf8').replace(/path = "([^"]+)"/g,
    (_,path)=>'path = '+JSON.stringify(resolve(source,'backend',path))));
  copyFileSync('Cargo.lock',join(copy,'backend','Cargo.lock'));
  return {version,archive:kit.pack('workflows',copy)};
}

test('workflow approvals at ranks 50/51/100/101 survive reactivation and signed upgrades', async t => {
  const kit = signedPackages();
  const options = {...kit.options,skipDefaultPlugins:true};
  const control = '/api/v1/plugins/agistack.workflows';
  const feed = join(kit.stage,'current.agipkg');
  const route = workflows+'/history/run';
  let host;
  t.after(async () => { await host?.stop({keepDirs:true}); kit.cleanup(); });
  host = await startHost(options);
  await kit.install(host,['agent-runtime']);
  copyFileSync(kit.pack('workflows'),feed);
  const installed = await installLocalPluginAndWait(host,feed,{acceptRisk:false});
  assert.equal(installed.status,'done',installed.error);
  const post = (path,json) => host.json('POST',path,{json});
  const {session_id:sid} = await host.createSession({title:'Waiting for approval'});
  const {session_id:other} = await host.createSession({title:'Other session'});
  const phases = ['live','reboot','toggle','reinstall','upgrade'];
  await post(workflows,{id:'history',name:'History',steps:phases.map(id=>({
    kind:'approval_gate',id,prompt:'Confirm '+id+'?',
  }))});
  await post(workflows,{id:'noise',name:'Completed elsewhere',steps:[]});
  const checkpoints = new Map();
  for (let rank=101;rank>0;rank--) {
    if ([50,51,100,101].includes(rank)) {
      checkpoints.set(rank,await post(route,{session_id:sid}));
    } else {
      const run = await post(workflows+'/noise/run',{session_id:other});
      assert.equal(run.status,'completed');
    }
  }
  const db = new DatabaseSync(join(options.dataDir,'agistack.db'),{readOnly:true});
  try {
    const rows = db.prepare('SELECT run_id FROM workflow_runs ORDER BY created_at_ms DESC, rowid DESC').all();
    assert.equal(rows.length,101);
    for (const [rank,run] of checkpoints) assert.equal(rows[rank-1].run_id,run.run_id);
  } finally {
    db.close();
  }

  const replay = [];
  for (const phase of phases) {
    if (phase==='reboot') {
      await host.stop({keepDirs:true});
      host = await startHost(options);
    } else if (phase==='toggle') {
      for (const enabled of [false,true]) {
        assert.equal((await post(control+'/toggle',{enabled,cascade:false})).enabled,enabled);
      }
    } else if (phase==='reinstall' || phase==='upgrade') {
      const next = phase==='upgrade' ? nextWorkflowPackage(kit) : null;
      if (next) copyFileSync(next.archive,feed);
      const job = await post(control+'/update',{force:!next});
      const result = await host.pollPluginTask(job.id);
      assert.equal(result.status,'done',result.error);
      if (next) {
        const {plugins} = await host.json('GET','/api/v1/plugins');
        assert.equal(plugins.find(p=>p.id==='agistack.workflows').version,next.version);
      }
    }
    for (const [rank,run] of checkpoints) {
      const gate = run.steps.at(-1);
      assert.equal(gate.step_id,phase);
      const decision = {run_id:run.run_id,approval_call_id:JSON.parse(gate.output).approval_call_id,approve:true};
      const request = {session_id:sid,decision};
      const wrong = {session_id:other,decision};
      assert.equal((await host.request('POST',route,{json:wrong})).status,409);
      const resumed = await post(route,request);
      assert.equal(resumed.status,phase==='upgrade'?'completed':'awaiting_approval');
      assert.deepEqual(await post(route,request),resumed);
      assert.equal((await host.request('POST',route,{json:wrong})).status,409);
      replay.push([request,resumed]);
      checkpoints.set(rank,resumed);
    }
  }
  await host.stop({keepDirs:true});
  host = await startHost(options);
  for (const [request,result] of replay) assert.deepEqual(await post(route,request),result);
});
