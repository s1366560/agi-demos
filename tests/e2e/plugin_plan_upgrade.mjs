// A fixed host, real signed guests and a loopback model. Verify execution via
// the durable agent transcript, independently of the approval response.
import assert from 'node:assert/strict';
import test from 'node:test';
import {once} from 'node:events';
import {randomSecret,waitUntil} from './lib/env.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {signedPackages} from './lib/signed_packages.mjs';
import {planPackages,newPrompt} from './lib/plan_upgrade.mjs';
import {pgFixture} from './lib/plan_pg.mjs';
import {
  findEventsByType, findToolResults, installLocalPluginAndWait, startCloudWithSuperadmin,
} from './lib/scenario_helpers.mjs';
import {allowLoopbackNetworkPolicy} from './lib/phase_mocks.mjs';

const id='agistack.plan-todo';
const api='/api/v1/p/'+id+'/sessions/';
const agent='/api/v1/p/agistack.agent-runtime/sessions/';
const lifecycle='/api/v1/plugins/'+id;
const leases='/api/v1/ui/leases';
const approval=(version=1)=>({version,approve:true});
const oldPrompt='Plan approved. Proceed with executing the plan';

async function run(t,storage) {
  const kit=signedPackages();
  const mock=await startMockLlm();
  const options={...kit.options,profile:'cloud',skipDefaultPlugins:true,env:{...kit.options.env,...storage}};
  const password='Aa!'+randomSecret();
  let host, auth;
  t.after(async()=>{await host?.stop();await mock.close();kit.cleanup();});
  async function boot() {
    const server=await startCloudWithSuperadmin(t,{adminPassword:password,hostOpts:options});
    host=server.host;
    auth=server.adminAuth;
    await allowLoopbackNetworkPolicy(host, auth);
  }
  const json=(method,path,body)=>host.json(method,path,{auth,json:body});
  const get=path=>json('GET',path);
  const install=async pkg=>{
    const task=await installLocalPluginAndWait(host,pkg,{auth,acceptRisk:false});
    assert.equal(task.status,'done',task.error);
    assert.equal(task.needs_restart,false);
    return get(lifecycle+'/release');
  };
  async function submit(sid,count=1) {
    const created=await host.createSession({session_id:sid,title:sid},auth);
    assert.equal(created.session_id,sid);
    await json('PUT',api+sid+'/mode',{mode:'plan'});
    for(let n=1;n<=count;n++) {
      mock.enqueueTurns([{toolCalls:[{id:'plan-'+n,name:'submit_plan',arguments:{
        title:sid+' revision '+n,content_markdown:'- [ ] Evaluate option '+n,
      }}]},{text:'Waiting for approval'}]);
      await json('POST',agent+sid+'/messages',{message:'Prepare revision '+n});
      const events=await get(agent+sid+'/events');
      const result=findToolResults(events,'plan-'+n)[0];
      assert.equal(result?.is_error,false,JSON.stringify(result)?.slice(0,300));
      const pending=await get(api+sid+'/plan');
      assert.equal(pending.status,'pending_approval');
      assert.equal(pending.version,n);
    }
  }
  async function open(sid,scope=sid) {
    const {slots,session_plugins}=await get('/api/v1/ui/assembly');
    assert.ok(session_plugins.includes(id));
    const entry=slots.find(item=>item.plugin_id===id && item.slot==='rightbar.tab.body').module_url;
    return json('POST',leases,{session_id:sid,scope,plugin_id:id,entry});
  }
  const headers=row=>row ? {'x-agistack-ui-lease':row.lease_id,'x-agistack-plugin-generation':row.generation} : {};
  const release=row=>json('DELETE',leases+'/'+row.lease_id);
  const route=(sid,row)=>host.request('GET',api+sid+'/plan',{auth,headers:headers(row)});
  const decide=(sid,body=approval(),row)=>host.request('POST',api+sid+'/plan/approve',{auth,json:body,headers:headers(row)});
  const rev=row=>row.graph.plugins.find(x=>x.plugin_id===id).rev;
  const incoming=async sid=>findEventsByType(await get(agent+sid+'/events'),'user_message')
    .map(x=>JSON.stringify(x)).filter(text=>text.includes('Proceed with executing the plan'));
  async function verify(sid,prompt,receipt){
    const messages=await incoming(sid);
    assert.equal(messages.length,1,'exactly one resume for '+sid);
    assert.ok(messages[0].includes(prompt));
    assert.ok(messages[0].includes('op-'+receipt.operation_id));
    const stored=await get(api+sid+'/plan');
    assert.equal(stored.receipt.operation_id,receipt.operation_id);
    assert.equal(stored.status,'approved');
  }
  async function finish(sid,prompt,row) {
    mock.enqueueTurn({text:'Resumed '+sid});
    const res=await decide(sid,approval(),row);
    assert.equal(res.status,200,res.text.slice(0,300));
    await verify(sid,prompt,res.json.receipt);
    return res.json.receipt;
  }
  await boot();
  await kit.install(host,['llm-router','agent-runtime'],auth);
  const pkg=await planPackages(kit);
  // First cross the delegation boundary. A generic update must not add
  // session-document authority or abandon the old pending plan.
  await host.configureMockLlm(mock,{auth});
  const legacy=await installLocalPluginAndWait(host,pkg.legacy,{auth,acceptRisk:false});
  assert.equal(legacy.status,'done',legacy.error);
  await submit('legacy-plan');
  const denied=await installLocalPluginAndWait(host,pkg.v1,{auth,acceptRisk:false});
  assert.equal(denied.status,'failed',denied.error);
  assert.equal((await get(api+'legacy-plan/plan')).status,'pending_approval');
  const report=await json('POST','/api/v1/plugins/inspect',{spec:pkg.v1});
  assert.ok(report.session_document_migration);
  const upgrade=await json('POST','/api/v1/plugins/install',{
    spec:pkg.v1,expected_sha256:report.package_sha256,
    session_document_migration:report.session_document_migration,
  });
  const migrated=await host.pollPluginTask(upgrade.id,{auth});
  assert.equal(migrated.status,'done',migrated.error);
  await finish('legacy-plan',oldPrompt);
  const initial=await get(lifecycle+'/release');
  await submit('plan-a',7);
  const a=await open('plan-a');
  // Keep V1 executing at the model boundary. V2 must both admit and finish
  // a separate approval before the original model response is released.
  await submit('live-v1');
  let unblock;
  const pending=new Promise(resolve=>{unblock=resolve;});
  let seen;
  const entered=new Promise(resolve=>{seen=resolve;});
  mock.enqueueScript(async()=>{seen();await pending;return {text:'V1 finished after V2'};});
  const legacyRunning=decide('live-v1');
  let upgraded, reserved;
  try {
    await Promise.race([entered,legacyRunning.then(()=>{throw Error('Expected model dispatch');})]);
    upgraded=await install(pkg.v2);
    assert.equal(upgraded.previous_artifact,initial.artifact);
    await submit('live-v2');
    await finish('live-v2',newPrompt);
    const ack=await legacyRunning;
    assert.equal(ack.status,200);
    reserved=ack.json.receipt;
    assert.ok(['accepted','running'].includes(reserved.agent_status));
  } finally {unblock();}
  await waitUntil(async()=>{
    const result=await get('/api/v1/p/agistack.agent-runtime/operations/'+reserved.operation_id+'?session_id=live-v1');
    return result.status==='completed';
  },{label:'V1 completes after cutover'});
  const confirmed=await decide('live-v1');
  assert.equal(confirmed.json.receipt.operation_id,reserved.operation_id);
  assert.equal(confirmed.json.receipt.agent_status,'completed');
  await verify('live-v1',oldPrompt,confirmed.json.receipt);
  await submit('plan-b');
  const b=await open('plan-b');
  assert.notEqual(rev(a),rev(b));
  assert.equal((await route('plan-a',a)).status,200);
  assert.equal((await route('plan-b',a)).status,409);
  const fake={...a,generation:b.generation};
  assert.equal((await route('plan-a',fake)).status,409);
  await host.stop({keepDirs:true});
  await boot();
  await host.configureMockLlm(mock,{auth});
  assert.equal((await route('plan-a',a)).status,409);
  const restored=await open('plan-a');
  assert.equal(restored.lease_id,a.lease_id);
  assert.equal(rev(restored),rev(a));
  const other=await open('plan-a','second-window');
  assert.equal(rev(other),rev(a));
  mock.enqueueTurn({text:'Resumed A'});
  const responses=await Promise.all([
    decide('plan-a',approval(7),restored),decide('plan-a',approval(7),other),decide('plan-a',approval(6)),
  ]);
  assert.deepEqual(responses.map(r=>r.status),[200,200,409],JSON.stringify(responses.map(r=>[r.status,r.json?.error,r.json?.receipt?.status])));
  const receipt=responses[0].json.receipt;
  assert.equal(responses[1].json.receipt.operation_id,receipt.operation_id);
  assert.equal((await decide('plan-a',{version:7,approve:false})).status,409);
  await verify('plan-a',oldPrompt,receipt);
  await release(restored);
  await release(other);
  const job=await json('POST',lifecycle+'/rollback/'+upgraded.revision);
  const rolled=await host.pollPluginTask(job.id,{auth});
  assert.equal(rolled.status,'done',rolled.error);
  assert.equal((await get(lifecycle+'/release')).artifact,initial.artifact);
  const recovered=await open('plan-b');
  assert.equal(rev(recovered),rev(b));
  await release(recovered);
  const blocked=await installLocalPluginAndWait(host,pkg.uiOnly,{auth,acceptRisk:false});
  assert.match(blocked.error,/parallel_slots_busy/);
  await submit('plan-c');
  const c=await open('plan-c');
  assert.equal(rev(c),rev(a));
  await finish('plan-c',oldPrompt,c);
  await release(c);
  await finish('plan-b',newPrompt);
  await verify('plan-a',oldPrompt,receipt);

  // The recipient can submit a newer revision synchronously, before the
  // response for this rejection has returned to the first guest.
  const amend='revise-now';
  await submit(amend);
  const reject={approve:false,version:1,feedback:'Please include cost'};
  mock.enqueueTurns([{toolCalls:[{id:'revised',name:'submit_plan',arguments:{
    title:'Revised',content_markdown:'Cost and alternatives',
  }}]},{text:'Revised for review'}]);
  const rejection=await decide(amend,reject);
  assert.equal(rejection.status,200);
  assert.equal(rejection.json.receipt.approve,false);
  const revised=await get(api+amend+'/plan');
  assert.equal(revised.version,2);
  assert.equal(revised.status,'pending_approval');
  assert.equal((await decide(amend,reject)).json.receipt.operation_id,rejection.json.receipt.operation_id);
  assert.equal((await decide(amend,approval(1))).status,409);
  const feedback=findEventsByType(await get(agent+amend+'/events'),'user_message')
    .filter(msg=>JSON.stringify(msg).includes(reject.feedback));
  assert.equal(feedback.length,1);
  mock.enqueueTurn({text:'Accepted revision'});
  const accepted=await decide(amend,approval(2));
  assert.equal(accepted.status,200);
  assert.notEqual(accepted.json.receipt.operation_id,rejection.json.receipt.operation_id);
  await verify(amend,oldPrompt,accepted.json.receipt);

  // Keep the host, Agent and model unchanged. These versions are the same
  // SemVer; the client URL and actual outgoing prompt must follow the bytes.
  for (const [sid,control,expected] of [
    ['ui-only',pkg.uiOnly,oldPrompt], ['wasm-only',pkg.backendOnly,newPrompt],
  ]) {
    const pointer=await install(control);
    assert.notEqual(pointer.artifact,initial.artifact);
    await submit(sid);
    const row=await open(sid);
    await finish(sid,expected,row);
    await release(row);
  }

  await install(pkg.faults);
  for (const sid of ['cut-commit','cut-receipt','cut-agent']) {
    await submit(sid);
    if (sid==='cut-agent') {
      let release;
      const blocked=new Promise(resolve=>{release=resolve;});
      let seen;
      const received=new Promise(resolve=>{seen=resolve;});
      mock.enqueueScript(async()=>{seen();await blocked;return {text:'Interrupted'};});
      const running=decide(sid).catch(()=>null);
      try {
        await Promise.race([received,running.then(()=>{throw Error('Dispatch never reached the model');})]);
        const exited=once(host.child,'exit');
        host.child.kill('SIGKILL');
        await exited;
      } finally {release();await running;}
    } else {
      mock.enqueueTurn({text:'One resume for '+sid});
      assert.equal((await decide(sid)).status,503);
      const committed=await get(api+sid+'/plan');
      assert.equal(committed.status,'approved');
      assert.equal(committed.receipt.status,'pending');
      assert.equal((await incoming(sid)).length,sid==='cut-commit'?0:1);
      const exited=once(host.child,'exit');
      host.child.kill('SIGKILL');
      await exited;
    }
    await host.stop({keepDirs:true});
    await boot();
    await host.configureMockLlm(mock,{auth});
    const before=await get(api+sid+'/plan');
    assert.ok(before.receipt.operation_id);
    const retry=await decide(sid);
    assert.equal(retry.status,200,retry.text.slice(0,250));
    const final=retry.json.receipt;
    assert.equal(final.operation_id,before.receipt.operation_id);
    if (sid!=='cut-agent') assert.equal(final.agent_status,'completed');
    else assert.ok(['unknown','failed','cancelled'].includes(final.agent_status),JSON.stringify(final));
    await verify(sid,oldPrompt,final);
    const again=await decide(sid);
    assert.equal(again.status,200);
    assert.equal(again.json.receipt.operation_id,final.operation_id);
    await verify(sid,oldPrompt,final);
  }
  const stale=await open('cut-agent');
  assert.equal((await json('DELETE',agent+'cut-agent')).deleted,true);
  await host.createSession({session_id:'cut-agent',title:'New incarnation'},auth);
  assert.notEqual((await route('cut-agent',stale)).status,200);
  assert.equal(await get(api+'cut-agent/plan'),null);
  assert.notEqual((await decide('cut-agent')).status,200);
}
test('signed plan revisions, rollback and recovery on SQLite', {timeout:480000}, t=>run(t,{}));
test('signed plan revisions, rollback and recovery on PostgreSQL', {
  timeout:480000, skip:!process.env.AGISTACK_MINIO_FIXTURE_ENDPOINT && 'requires dedicated PostgreSQL and MinIO fixtures',
}, t=>run(t,pgFixture()));
