// Use separate signed hosts and a real reverse tunnel. The two independent
// model endpoints make an accidental local fallback observable.
import assert from 'node:assert/strict';
import {mkdirSync} from 'node:fs';
import {join} from 'node:path';
import test from 'node:test';
import {randomSecret,waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {pgFixture} from './lib/plan_pg.mjs';
import {startCloudWithSuperadmin} from './lib/scenario_helpers.mjs';
import {allowLoopbackNetworkPolicy} from './lib/phase_mocks.mjs';
import {signedPackages} from './lib/signed_packages.mjs';
import {connectRawWs} from './lib/ws_client.mjs';

const edge='/api/v1/p/agistack.cloud-edge';
const agent='/api/v1/p/agistack.agent-runtime';

async function verify(t,storage) {
  const kit=signedPackages();
  const plugins=['llm-router','agent-runtime','cloud-edge'];
  const desktop=await startHost(kit.options);
  const dataDir=join(kit.stage,'cloud');
  mkdirSync(dataDir);
  const {host:cloud,adminAuth:auth,adminPassword,adminEmail}=await startCloudWithSuperadmin(t,{
    adminPassword:'Aa!'+randomSecret(),
    hostOpts:{dataDir,workspaceDir:kit.options.workspaceDir,env:{...kit.options.env,...storage}},
  });
  const localModel=await startMockLlm();
  const cloudModel=await startMockLlm();
  t.after(async()=>{
    await desktop.stop();
    await cloud.stop();
    await localModel.close();
    await cloudModel.close();
    kit.cleanup();
  });
  await kit.install(cloud,plugins,auth);
  await kit.install(desktop,plugins);
  await allowLoopbackNetworkPolicy(cloud,auth);
  await cloud.configureMockLlm(cloudModel,{auth});
  await desktop.configureMockLlm(localModel);
  function client(host,auth) {
    return (method,path,json)=>host.json(method,edge+path,{auth,json});
  }
  const desk=client(desktop);
  const web=client(cloud,auth);
  const connect=async credentials=>{
    const res=await desktop.request('POST',edge+'/cloud/connect',{
      json:{cloud_url:cloud.url,device_name:'Desktop fixture',...credentials},
    });
    assert.equal(res.status,200);
    return waitUntil(async()=>{
      const status=await desk('GET','/cloud/status');
      return status.connected && status.device_id;
    },{label:'desktop registration'});
  };
  const device_id=await connect({email:adminEmail,password:adminPassword});
  const target={mode:'device',device_id};
  const online=async()=> (await web('GET','/devices')).devices
    .some(d=>d.device_id===device_id && d.kind==='desktop' && d.status==='online');
  await waitUntil(online,{label:'online device'});
  assert.ok((await desk('GET','/devices')).devices.some(d=>d.device_id===device_id));
  const presence=await web('POST','/devices/presence',{device_id:'web-edge',device_name:'Browser',kind:'web'});
  assert.equal(presence.kind,'web');
  const task=async (client,id)=>client('GET','/tasks/'+id);
  const req={device_id,prompt:'Run on desktop',idempotency_key:'edge-once'};
  localModel.enqueueTurns([{text:'Device answer'}]);
  const receipt=await desk('POST','/tasks',req);
  assert.equal((await web('POST','/tasks',req)).task_id,receipt.task_id);
  await waitUntil(async()=> (await task(desk,receipt.task_id)).status==='completed',{label:'task result'});
  assert.equal((await task(web,receipt.task_id)).final_text,'Device answer');
  assert.equal((await desk('GET','/tasks')).tasks.length,1);
  const conflict=await desktop.request('POST',edge+'/tasks',{json:{...req,prompt:'Different task'}});
  assert.equal(conflict.status,400);
  const missing=await desktop.request('GET',edge+'/tasks/ctask-'+'0'.repeat(32));
  assert.equal(missing.status,404);
  assert.equal((await desk('DELETE','/devices/web-edge')).removed,true);
  assert.ok(!(await web('GET','/devices')).devices.some(d=>d.device_id==='web-edge'));
  const spoof=await cloud.request('POST',edge+'/devices/presence',{auth,json:{device_id,device_name:'Web'}});
  assert.equal(spoof.status,400);
  assert.ok(await online());

  async function turn(host,auth,selection,model,label) {
    const api=client(host,auth);
    const {session_id:sid}=await host.createSession({title:label},auth);
    const path='/sessions/'+sid+'/target';
    assert.equal((await api('GET',path)).target.mode,'local');
    await api('PUT',path,selection);
    assert.deepEqual((await api('GET',path)).target,selection);
    model.enqueueTurns([{text:label}]);
    const operation_id='edge-'+randomSecret(8);
    const json={operation_id,message:'Answer on selected host'};
    const send=()=>host.json('POST',agent+'/sessions/'+sid+'/messages',{auth,json});
    const first=await send();
    const url=agent+'/operations/'+operation_id+'?session_id='+sid;
    const result=await waitUntil(async()=>{
      const r=await host.json('GET',url,{auth});
      return !['accepted','running','pending','unknown'].includes(r.status) && r;
    },{label:label+' receipt'});
    assert.equal(result.status,'completed',result.failure?.code);
    assert.ok(result.task_id);
    assert.equal(result.final_text,undefined);
    assert.equal((await send()).task_id,result.task_id);
    assert.equal(first.operation_id,operation_id);
    const answer=await host.json('GET',url+'&include_final_text=true',{auth});
    assert.equal(answer.final_text,label);
    assert.equal(answer.task_id,result.task_id);
    assert.equal(answer.revision,result.revision);
    assert.ok(Number.isSafeInteger(result.session_created_at_ms));
    assert.ok(result.revision>0);
    assert.equal(answer.session_created_at_ms,result.session_created_at_ms);
    await api('PUT',path,{mode:'local'});
    assert.equal((await api('GET',path)).target.mode,'local');
    assert.equal((await host.request('GET',url+'&include_final_text=true',{auth})).json?.final_text,undefined);
  }
  await turn(desktop,undefined,{mode:'cloud'},cloudModel,'Desktop to cloud');
  await turn(cloud,auth,target,localModel,'Cloud to device');
  await turn(desktop,undefined,target,localModel,'Desktop via cloud to device');
  assert.equal((await web('GET','/tasks')).tasks.length,3);
  const chats=model=>model.requests.filter(r=>r.method==='POST');
  assert.equal(chats(cloudModel).length,1);
  assert.equal(chats(localModel).length,3);

  // Another Desktop is online and the hub can run turns too. Neither may
  // receive a request for a tunnel which only supports receipt lookups.
  const limited={mode:'device',device_id:'receipts-only'};
  const {ticket}=await cloud.issueWsTicket(auth);
  const socket=await connectRawWs(cloud.wsUrl+edge+'/ws/device-tunnel?ticket='+encodeURIComponent(ticket));
  try {
    socket.sendJson({
      type:'device_hello',device_id:limited.device_id,device_name:'Receipt reader',
      kind:'headless',platform:process.platform,arch:process.arch,app_version:'test',
      capabilities:['task_receipts_v1'],workspaces:[],
    });
    await socket.waitForJson(f=>f.type==='hello_ack');
    const {session_id}=await cloud.createSession({title:'Explicit execution target'},auth);
    const path='/sessions/'+session_id+'/target';
    await web('PUT',path,limited);
    const rejected=await cloud.json('POST',agent+'/sessions/'+session_id+'/messages',{
      auth,json:{operation_id:'missing-agent',message:'Run only on the specified device'},
    });
    assert.equal(rejected.failure?.code,'REMOTE_OUTCOME_UNCONFIRMED');
    assert.deepEqual((await web('GET',path)).target,limited);
    assert.equal((await web('GET','/tasks')).tasks.length,3);
    assert.ok(!socket.jsonFrames.some(f=>f.type==='task_dispatch'));
    assert.equal(chats(cloudModel).length,1);
    assert.equal(chats(localModel).length,3);
  } finally {
    await socket.close();
  }

  // Hold the stream open until we see an actual cancellation. A stop request
  // by itself is not an acknowledgement from the execution host.
  let started=false;
  localModel.enqueueScript(async (_request,response)=>{
    started=true;
    await new Promise(resolve=>response.once('close',resolve));
  });
  const running=await web('POST','/tasks',{device_id,prompt:'Wait for cancellation'});
  await waitUntil(()=>started,{label:'device model stream'});
  const pending='/tasks/'+running.task_id;
  assert.equal((await desk('GET',pending)).status,'running');
  const approval=await cloud.request('POST',edge+pending+'/approve',{
    auth,json:{call_id:'unknown',decision:'approve'},
  });
  assert.ok([400,409].includes(approval.status));
  await desk('POST',pending+'/cancel',{});
  await waitUntil(async()=> (await web('GET',pending)).status==='cancelled',{label:'confirmed cancellation'});

  const listDevices=async(host,credentials,model)=>{
    const {session_id}=await host.createSession({title:'Find my desktop'},credentials);
    model.enqueueTurns([
      {toolCalls:[{id:'list-devices',name:'list_user_devices',arguments:{}}]},
      {text:'Listed devices'},
    ]);
    const sent=await host.json('POST',agent+'/sessions/'+session_id+'/messages',{
      auth:credentials,json:{message:'List my devices',operation_id:'tool-'+randomSecret(8)},
    });
    assert.equal(sent.status,'completed');
    const latest=chats(model).at(-1).body;
    assert.ok(latest.tools.some(t=>t.function?.name==='list_user_devices'));
    assert.ok(latest.tools.some(t=>t.function?.name==='dispatch_device_task'));
    assert.ok(latest.messages.some(m=>m.role==='tool' && JSON.stringify(m).includes(device_id)));
  };
  await listDevices(desktop,undefined,localModel);
  await listDevices(cloud,auth,cloudModel);
  const {session_id}=await cloud.createSession({title:'Delegate with a tool'},auth);
  const prompt='Unique delegated tool task';
  localModel.enqueueTurn({text:'Ran delegated tool task'});
  cloudModel.enqueueTurns([
    {toolCalls:[{id:'dispatch',name:'dispatch_device_task',arguments:{device_id,prompt}}]},
    {text:'Task submitted'},
  ]);
  const delivered=await cloud.json('POST',agent+'/sessions/'+session_id+'/messages',{
    auth,json:{message:'Submit to device',operation_id:'dispatch-'+randomSecret(8)},
  });
  assert.equal(delivered.status,'completed',delivered.failure?.code);
  await waitUntil(async()=> (await desk('GET','/tasks')).tasks.some(t=>
    t.prompt===prompt && t.status==='completed' && t.final_text==='Ran delegated tool task'
  ),{label:'delegated task'});
  const policy=async allow_remote_dispatch=>{
    await desktop.json('PUT','/api/v1/plugins/agistack.cloud-edge/config',{
      json:{config:{allow_remote_dispatch}},
    });
    await waitUntil(async()=> (await desk('GET','/cloud/status')).allow_remote_dispatch===allow_remote_dispatch);
  };
  await policy(false);
  const denied=await web('POST','/tasks',{device_id,prompt:'Blocked by device policy'});
  await waitUntil(async()=> (await task(web,denied.task_id)).status==='failed',{label:'device refusal'});
  await policy(true);
  assert.equal((await web('POST','/tasks',{device_id,prompt:denied.prompt})).status,'failed');

  const {session_id:sid}=await desktop.createSession({title:'Control a Cloud turn'});
  await desk('PUT','/sessions/'+sid+'/target',{mode:'cloud'});
  const control=agent+'/sessions/'+sid;
  cloudModel.enqueueTurn({text:'Legacy Cloud result'});
  const legacy=await desktop.json('POST',control+'/messages',{json:{message:'Legacy Cloud turn'}});
  assert.equal(legacy.session_id,sid);
  assert.equal(legacy.execution_target,'cloud');
  assert.equal(legacy.final_text,'Legacy Cloud result');
  const before=chats(localModel).length;
  let streaming=false;
  cloudModel.enqueueScript(async (_request,response)=>{
    streaming=true;
    await new Promise(resolve=>response.once('close',resolve));
  });
  const inflight=desktop.request('POST',control+'/messages',{
    json:{operation_id:'held-cloud-turn',message:'Wait for stop'},
  });
  await waitUntil(()=>streaming,{label:'cloud model stream'});
  assert.ok((await desktop.json('POST',control+'/steer',{json:{message:'Change direction'}})).ok);
  assert.ok((await desktop.json('POST',control+'/cancel',{json:{}})).cancelled);
  const inflightStatus=(await inflight).json.status;
  assert.ok(['accepted','cancelled'].includes(inflightStatus),inflightStatus);
  await waitUntil(async()=>
    (await desktop.json('GET',agent+'/operations/held-cloud-turn?session_id='+sid)).status==='cancelled',
  {label:'cancelled cloud turn receipt'});
  assert.equal((await desk('POST','/cloud/disconnect',{})).connected,false);
  await waitUntil(async()=>!(await online()),{label:'offline device'});
  const offline=await desktop.json('POST',control+'/messages',{
    json:{operation_id:'offline-cloud-turn',message:'Never execute locally'},
  });
  assert.equal(offline.failure?.code,'REMOTE_OUTCOME_UNCONFIRMED');
  assert.equal(chats(localModel).length,before);
  assert.equal(await connect({token:auth.bearer}),device_id);
  await waitUntil(online,{label:'reconnected device'});
  assert.equal((await task(desk,receipt.task_id)).final_text,'Device answer');
}

test('signed Desktop and Cloud with SQLite',t=>verify(t,{}));
test('signed Desktop and Cloud with PostgreSQL',{
  skip:!process.env.AGISTACK_MINIO_FIXTURE_ENDPOINT && 'requires PostgreSQL and MinIO fixtures',
},t=>verify(t,pgFixture()));
