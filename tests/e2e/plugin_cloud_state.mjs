// Run the same signed plugin requests against both Host storage selections.
// Only explicit test fixtures may enable the external PostgreSQL/MinIO case.
import assert from 'node:assert/strict';
import test from 'node:test';
import {randomSecret,waitUntil} from './lib/env.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {floatingLayout} from './lib/parallel_layout.mjs';
import {findEventsByType, installLocalPluginAndWait, provisionTenantActors, startCloudWithSuperadmin} from './lib/scenario_helpers.mjs';
import {allowLoopbackNetworkPolicy} from './lib/phase_mocks.mjs';
import {signedPackages} from './lib/signed_packages.mjs';

import {pgFixture} from './lib/plan_pg.mjs';

const api = '/api/v1/p/agistack.';
async function cloudState(t, storage) {
  const kit = signedPackages();
  const mock = await startMockLlm();
  const {dataDir,workspaceDir,env} = kit.options;
  const hostOpts = {dataDir,workspaceDir,env:{...env,...storage},skipDefaultPlugins:true};
  const adminPassword = 'Aa!'+randomSecret();
  let host, auth;
  t.after(async () => {
    await host?.stop();
    await mock.close();
    kit.cleanup();
  });
  async function start() {
    const cloud = await startCloudWithSuperadmin(t,{adminPassword,hostOpts});
    host = cloud.host;
    auth = cloud.adminAuth;
    await allowLoopbackNetworkPolicy(host, auth);
  }
  await start();
  await kit.install(host,['llm-router','agent-runtime','plan-todo','orchestration','workflows'],auth);
  const sessions = [];
  const get = path => host.json('GET',path,{auth});
  for (let i=0;i<2;i++) {
    const {session_id:sid} = await host.createSession({title:'cloud plan '+i},auth);
    const plan = api+'plan-todo/sessions/'+sid;
    sessions.push({sid,plan});
    assert.equal((await get(plan+'/mode')).mode,'execute');
    for (let j=0;j<2;j++) {
      const result = await host.json('PUT',plan+'/mode',{auth,json:{mode:'plan'}});
      assert.equal(result.mode,'plan');
    }
  }
  const {sid,plan} = sessions[0];
  const actors = await provisionTenantActors(host,auth,{tenantId:'other',tenantName:'Other'});
  const denied = await host.request('PUT',plan+'/mode',{auth:actors.owner.auth,json:{mode:'execute'}});
  assert.ok([403,404].includes(denied.status));
  const member = actors.member;
  const own = await host.createSession({title:'Membership change'},member.auth);
  const ownMode = api+'plan-todo/sessions/'+own.session_id+'/mode';
  const writeMode = mode => host.request('PUT',ownMode,{auth:member.auth,json:{mode}});
  assert.equal((await writeMode('plan')).status,200);
  await host.json('POST','/api/v1/tenants/other/members',{
    auth,json:{user_id:member.user.id,role:'viewer'},
  });
  assert.equal((await writeMode('execute')).status,401);
  const viewer = await host.login({email:member.email,password:member.password,tenant_id:'other'});
  assert.equal(viewer.status,200);
  const readOnly = {bearer:viewer.json.token};
  assert.equal((await host.request('PUT',ownMode,{auth:readOnly,json:{mode:'execute'}})).status,403);
  assert.equal((await host.json('GET',ownMode,{auth:readOnly})).mode,'plan');
  assert.equal((await get(plan+'/mode')).mode,'plan');
  await host.json('PUT',plan+'/mode',{auth,json:{mode:'execute'}});
  await host.configureMockLlm(mock,{auth});
  mock.enqueueTurns([
    {toolCalls:[{id:'todos',name:'todo_write',arguments:{
      items:[{id:'1',content:'Verify persistence',status:'in_progress'}],
    }}]},
    {toolCalls:[{id:'goal',name:'goal_set',arguments:{
      title:'Cloud goal',acceptance_criteria:['Survives a restart'],
    }}]},
    {text:'Saved'},
  ]);
  await host.json('POST',api+'agent-runtime/sessions/'+sid+'/messages',{auth,json:{message:'Save state'}});
  async function verify() {
    assert.equal((await get(plan+'/mode')).mode,'execute');
    assert.equal((await get(sessions[1].plan+'/mode')).mode,'plan');
    assert.equal((await get(plan+'/todos'))[0]?.content,'Verify persistence');
    assert.equal((await get(api+'orchestration/goals/'+sid))?.title,'Cloud goal');
    assert.deepEqual(await get(sessions[1].plan+'/todos'),[]);
  }
  await verify();
  const workflows = api+'workflows/workflows';
  const run = workflows+'/bound/run';
  await host.json('POST',workflows,{auth,json:{
    id:'bound', name:'Session-bound work',
    steps:[{kind:'approval_gate',id:'gate',prompt:'Continue?'}],
  }});
  const checkpoint = async () => {
    const waiting = await host.json('POST',run,{auth,json:{session_id:sid}});
    assert.equal(waiting.status,'awaiting_approval');
    return {session_id:sid,decision:{
      run_id:waiting.run_id,
      approval_call_id:JSON.parse(waiting.steps[0].output).approval_call_id,
      approve:true,
    }};
  };
  // Keep two independently signed layouts in use while the session has work
  // pending. Re-authenticate into the same profile after restarting the host.
  const layoutUpdate = floatingLayout(kit);
  await kit.install(host,['rightbar'],auth);
  const layout = '/api/v1/plugins/agistack.rightbar';
  async function panel(scope, expected_lease_id, status = 200) {
    const {slots} = await get('/api/v1/ui/assembly');
    const entry = slots.find(s=>s.plugin_id==='agistack.rightbar' && s.slot==='workspace.rightbar').module_url;
    const response = await host.request('POST','/api/v1/ui/leases',{auth,json:{
      plugin_id:'agistack.rightbar',scope,entry,expected_lease_id,
    }});
    assert.equal(response.status,status);
    return response.json;
  }
  const first = await panel(sid);
  const before = await get(layout+'/release');
  const updated = await installLocalPluginAndWait(host,layoutUpdate,{auth,acceptRisk:false});
  assert.equal(updated.status,'done',updated.error);
  const secondPanel = await panel(sessions[1].sid);
  const after = await get(layout+'/release');
  assert.equal(after.previous_artifact,before.artifact);
  assert.notEqual(after.artifact,before.artifact);
  assert.notEqual(first.graph.plugins[0].rev,secondPanel.graph.plugins[0].rev);
  const rollback = layout+'/rollback/';
  assert.equal((await host.request('POST',rollback+after.revision,{auth:actors.owner.auth})).status,403);
  assert.equal((await host.request('POST',rollback+before.revision,{auth})).status,400);
  const retained = await checkpoint();
  const obsolete = await checkpoint();
  await host.stop({keepDirs:true});
  await start();
  await verify();
  async function verifyPanels(restarted) {
    await panel(first.scope, secondPanel.lease_id, 404);
    for (const original of [first,secondPanel]) {
      const copy = await panel(original.scope, original.lease_id);
      assert.equal(copy.lease_id,original.lease_id);
      assert.deepEqual(copy.graph,original.graph);
      if (restarted) assert.notEqual(copy.generation,original.generation);
    }
  }
  await verifyPanels(true);
  const job = await host.json('POST',rollback+after.revision,{auth});
  const restored = await host.pollPluginTask(job.id,{auth});
  assert.equal(restored.status,'done',restored.error);
  assert.equal((await get(layout+'/release')).artifact,before.artifact);
  await verifyPanels(false);
  const resumed = await host.json('POST',run,{auth,json:retained});
  assert.equal(resumed.status,'completed');
  assert.deepEqual(await host.json('POST',run,{auth,json:retained}),resumed);
  const removed = await host.json('DELETE',api+'agent-runtime/sessions/'+sid,{auth});
  assert.equal(removed.deleted,true);
  const replacement = await host.createSession({session_id:sid,title:'New session with same ID'},auth);
  assert.equal(replacement.session_id,sid);
  assert.deepEqual(await get(plan+'/todos'),[]);
  for (const json of [obsolete,retained]) {
    assert.equal((await host.request('POST',run,{auth,json})).status,409);
  }
  await host.configureMockLlm(mock,{auth});
  const second = sessions[1];
  mock.enqueueTurns([
    {toolCalls:[{id:'submit',name:'submit_plan',arguments:{
      title:'Concurrent approval',content_markdown:'Only resume once',
    }}]},
    {text:'Ready'},
  ]);
  await host.json('POST',api+'agent-runtime/sessions/'+second.sid+'/messages',{
    auth,json:{message:'Plan the next step'},
  });
  const pending = await get(second.plan+'/plan');
  assert.equal(pending.status,'pending_approval');
  const decide = actor => host.request('POST',second.plan+'/plan/approve',{
    auth:actor,json:{approve:true,version:pending.version},
  });
  const external = await host.login({email:actors.owner.email,password:actors.owner.password,tenant_id:'other'});
  assert.equal(external.status,200);
  assert.ok([403,404].includes((await decide({bearer:external.json.token})).status));
  mock.enqueueTurn({text:'Resumed'});
  const responses = await Promise.all([decide(auth),decide(auth)]);
  assert.deepEqual(responses.map(r=>r.status),[200,200]);
  assert.equal(responses[0].json.receipt.operation_id,responses[1].json.receipt.operation_id);
  // The first reply may precede the agent's terminal write. Verify the
  // receiver directly, then reconcile through the same original decision.
  const op=responses[0].json.receipt.operation_id;
  const agent=api+'agent-runtime';
  await waitUntil(async()=>{
    const row=await get(agent+'/operations/'+op+'?session_id='+second.sid);
    return row.status==='completed';
  },{label:'completed approval '+op});
  const approved=await decide(auth);
  assert.equal(approved.status,200);
  assert.equal(approved.json.receipt.operation_id,op);
  assert.equal(approved.json.turn?.reason,'completed');
  const messages=findEventsByType(await get(agent+'/sessions/'+second.sid+'/events'),'user_message');
  assert.equal(messages.filter(e=>JSON.stringify(e).includes('op-'+op)).length,1);
  assert.equal((await get(second.plan+'/plan')).status,'approved');
}

test('signed Cloud session state survives restart on SQLite', t => cloudState(t,{}));
test('signed Cloud session state survives restart on PostgreSQL', {
  skip: !process.env.AGISTACK_MINIO_FIXTURE_ENDPOINT && 'requires dedicated PostgreSQL and MinIO fixtures',
}, t => cloudState(t,pgFixture()));
