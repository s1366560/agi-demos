// Exercise both signed publishers against a single running host. Gate actual
// network packets and tool calls so publication cannot race the assertion.
import assert from 'node:assert/strict';
import {existsSync,writeFileSync} from 'node:fs';
import {join} from 'node:path';
import test from 'node:test';
import {DatabaseSync} from 'node:sqlite';
import {waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {signedPackages} from './lib/signed_packages.mjs';
import {streamPackages} from './lib/stream_upgrade.mjs';
import {connectRawWs} from './lib/ws_client.mjs';
import {findEventsByType,findToolResults,installLocalPluginAndWait,waitForPendingApproval} from './lib/scenario_helpers.mjs';

const agent='agistack.agent-runtime', router='agistack.llm-router';
const api='/api/v1/p/'+agent;
const path=id=>api+'/sessions/'+id;
const release=id=>'/api/v1/plugins/'+id+'/release';
const prompt=id=>'prompt-'+id;
const message=id=>({message:prompt(id),attachment_ids:[]});
const seq=ws=>ws.jsonFrames.filter(f=>f.wire==='session_event').map(f=>f.event.seq);
const delta=(ws,text)=>ws.waitForJson(f=>f.frame?.frame==='text_delta' && f.frame.text===text,10000);
const ended=(ws,reason='completed')=>ws.waitForJson(f=>f.wire==='projection' &&
  f.snapshot.last_turn_end_reason===reason,10000);

test('stream upgrades keep turns pinned across tool execution, approval and rollback',{timeout:600000},async t=>{
  const kit=signedPackages();
  const mock=await startMockLlm();
  const sockets=[];
  const gates=[];
  let host;
  t.after(async()=>{
    for(const gate of gates) gate.resolve();
    for(const ws of sockets) await ws.close();
    await host?.stop();
    await mock.close();
    kit.cleanup();
  });
  const {model1,model2,agent1,agent2,oldModel,oldAgent}=await streamPackages(kit,{legacy:true});
  host=await startHost(kit.options);
  const pid=host.child.pid;
  const get=url=>host.json('GET',url);
  const post=(url,json)=>host.json('POST',url,{json});
  const events=id=>get(path(id)+'/events');
  async function publish(pkg,id) {
    const task=await installLocalPluginAndWait(host,pkg,{acceptRisk:false});
    assert.equal(task.status,'done',id+' '+task.error);
    assert.equal(task.needs_restart,false);
    if(pkg!==oldModel && pkg!==oldAgent) return get(release(id));
  }
  async function rollback(id) {
    const before=await get(release(id));
    const job=await post('/api/v1/plugins/'+id+'/rollback/'+before.revision);
    const task=await host.pollPluginTask(job.id);
    assert.equal(task.status,'done',id+' '+task.error);
    assert.equal(task.needs_restart,false);
  }
  async function open(id,after_seq) {
    if(after_seq===undefined) await host.createSession({session_id:id,title:id});
    const ws=await connectRawWs(host.wsUrl+'/api/v1/ws',{headers:host.authHeaders()});
    sockets.push(ws);
    ws.sendJson({type:'subscribe',session_id:id,after_seq});
    await ws.waitForJson(f=>f.wire==='projection' && f.session_id===id,5000);
    return ws;
  }
  kit.trust(host.dataDir,host.profile);
  await publish(oldModel,router);
  await publish(oldAgent,agent);
  await host.configureMockLlm(mock,{model:'first'});
  const legacy=await pause('legacy');
  check('legacy');
  await publish(model1,router);
  const initial=await publish(agent1,agent);
  legacy.finish();
  await delta(legacy.ws,'legacy-b');
  await ended(legacy.ws);
  await waitUntil(async()=> (await get(api+'/operations/op-legacy?session_id=legacy')).status==='completed',
    {label:'legacy receipt',timeoutMs:5000});
  assert.deepEqual(initial.unavailable_optional,['capability:dev-workspace','capability:workspace-tools']);
  const noWorkspace=await host.request('POST',api+'/sessions',{json:{
    title:'missing provider',workspace_binding:{
      workspace_id:'missing',revision:1,folders:[{source_root:host.workspaceDir,path:host.workspaceDir}],
    },
  }});
  assert.equal(noWorkspace.status,503);
  await kit.install(host,['tools-workspace']);
  assert.deepEqual((await get(release(agent))).unavailable_optional,['capability:dev-workspace']);
  await host.json('PUT',api+'/permissions',{json:{preset:'workspace_write'}});
  function requests() {return mock.requests.filter(r=>r.body?.messages).map(r=>r.body);}
  function check(id,modelV2=false,agentV2=false,model='first') {
    const body=requests().at(-1);
    assert.equal(body?.model,model,id);
    assert.equal(body.stream,true);
    assert.equal(body.store,modelV2?false:undefined,id);
    const user=JSON.stringify(body.messages.findLast(m=>m.role==='user'));
    assert.ok(user.includes(prompt(id)),id);
    assert.equal(user.includes('[V2] '+prompt(id)),agentV2,id);
  }
  async function pause(id) {
    const ws=await open(id);
    const gate=Promise.withResolvers();
    gates.push(gate);
    mock.enqueueTurn({text:[id+'-a',id+'-b'],beforeChunk:i=>i===1?gate.promise:undefined});
    const command={...message(id),operation_id:'op-'+id};
    ws.sendJson({type:'send_message',session_id:id,...command});
    await delta(ws,id+'-a');
    return {ws,command,finish:gate.resolve};
  }
  async function tool(id,command) {
    await host.createSession({session_id:id,title:id});
    mock.enqueueTurn({toolCalls:[{id,name:'bash',arguments:{command}}]});
    const turn=host.request('POST',path(id)+'/messages',{json:message(id),timeoutMs:90000});
    const [pending]=await waitForPendingApproval(host,id);
    assert.equal(pending.call_id,id);
    const approve=()=>post(path(id)+'/approvals/'+id,{decision:'approve_once'});
    return {approve,async verify(){
      const res=await turn;
      assert.equal(res.json?.reason,'completed',id+' '+res.status);
      const rows=await events(id);
      const results=findToolResults(rows,id);
      assert.equal(results.length,1);
      assert.equal(results[0].is_error,false,JSON.stringify(results[0]).slice(0,300));
      // The terminal card also contains the command text, even on failure.
      const output=JSON.parse(results[0].content[0].text);
      assert.equal(output.exit_code,0,id);
      assert.equal(output.stdout.trim(),'gate-open',id);
      assert.equal(findEventsByType(rows,'turn_end').length,1);
    }};
  }
  const old=await pause('old');
  check('old');
  const waiting=await tool('waiting','echo gate-open');
  check('waiting');
  // The bash tool uses /bin/sh, where brace expansion is optional. Only the
  // resume file should open this gate. The sandbox bounds the wait to 30 s.
  const running=await tool('running',
    'touch started || exit 1; while [ ! -f resume ]; do sleep 1 || exit 1; done; echo gate-open');
  await running.approve();
  await waitUntil(()=>existsSync(join(host.workspaceDir,'started')),{label:'tool started',timeoutMs:5000});
  await publish(model2,router);
  const middle=await pause('middle');
  check('middle',true);
  middle.finish();
  await ended(middle.ws);
  await host.configureMockLlm(mock,{model:'second'});
  await publish(agent2,agent);
  const newer=await pause('new');
  check('new',true,true,'second');
  // Both continuations must use the original transport and original model.
  assert.equal(findToolResults(await events('running'),'running').length,0,'tool finished before release');
  mock.enqueueTurn({text:'running done'});
  writeFileSync(join(host.workspaceDir,'resume'),'go');
  await running.verify();
  check('running');
  mock.enqueueTurn({text:'waiting done'});
  await waiting.approve();
  await waiting.verify();
  check('waiting');
  const retry=await post(path('old')+'/messages',old.command);
  assert.equal(retry.operation_id,old.command.operation_id);
  assert.equal(retry.status,'running');
  old.finish();
  await delta(old.ws,'old-b');
  await ended(old.ws);
  assert.equal((await post(path('old')+'/messages',old.command)).status,'completed');
  const rows=await events('old');
  assert.equal(findEventsByType(rows,'user_message').length,1);
  assert.equal(findEventsByType(rows,'turn_end').length,1);
  assert.deepEqual(seq(old.ws),rows.map(r=>r.seq));
  const pivot=seq(old.ws).at(-1);
  await old.ws.close();
  sockets.splice(sockets.indexOf(old.ws),1);
  mock.enqueueTurn({text:'continuation'});
  await post(path('old')+'/messages',message('continue'));
  check('continue',true,true,'second');
  const replay=await open('old',pivot);
  const tail=(await events('old')).filter(r=>r.seq>pivot);
  await waitUntil(()=>seq(replay).length>=tail.length,{label:'replay after cutover'});
  assert.deepEqual(seq(replay),tail.map(r=>r.seq));
  const cancelling=await pause('cancel');
  check('cancel',true,true,'second');
  await rollback(agent);
  const restoredAgent=await pause('agent-restored');
  check('agent-restored',true,false,'second');
  restoredAgent.finish();
  await ended(restoredAgent.ws);
  await rollback(router);
  assert.equal((await post(path('cancel')+'/cancel',{})).cancelled,true);
  await ended(cancelling.ws,'aborted');
  newer.finish();
  await delta(newer.ws,'new-b');
  await ended(newer.ws);
  assert.deepEqual(seq(newer.ws),(await events('new')).map(r=>r.seq));
  assert.ok(!cancelling.ws.jsonFrames.some(f=>f.frame?.text==='cancel-b'));
  assert.equal(host.child.pid,pid);
  assert.equal(host.child.exitCode,null);
  for(const ws of sockets) assert.deepEqual(ws.jsonFrames.filter(f=>f.wire==='error')
    .map(f=>[f.session_id,f.operation_id,f.failure?.code]),[]);
  mock.enqueueTurn({text:'rolled back'});
  await post(path('new')+'/messages',message('rolled'));
  check('rolled',false,false,'second');

  // This database belongs only to this disposable profile. Simulate a
  // rejected KV commit and verify both the active and restored handles.
  const db=new DatabaseSync(join(host.dataDir,'agistack.db'));
  try {
    db.exec(`CREATE TRIGGER reject_binding BEFORE INSERT ON runtime_settings
      WHEN NEW.namespace='kv:default:agistack.llm-router:active_binding'
      BEGIN SELECT RAISE(ABORT,'injected failure'); END`);
    const res=await host.request('POST','/api/v1/p/'+router+'/configure',{json:{
      provider_id:'openai_compatible',base_url:mock.openaiBaseUrl,model:'discarded',activate:true,
    }});
    assert.equal(res.status,503);
  } finally {
    db.exec('DROP TRIGGER IF EXISTS reject_binding');
    db.close();
  }
  mock.enqueueTurn({text:'still active'});
  await post(path('new')+'/messages',message('active'));
  check('active',false,false,'second');
  for(const ws of sockets.splice(0)) await ws.close();
  await host.stop();
  host=await startHost(kit.options);
  mock.enqueueTurn({text:'retained'});
  await post(path('new')+'/messages',message('retained'));
  check('retained',false,false,'second');
  const prior=requests().length;
  await post('/api/v1/plugins/'+router+'/toggle',{enabled:false,cascade:false});
  assert.ok((await get(release(agent))).unavailable_optional.includes('capability:llm'));
  const missing=await host.request('POST',path('new')+'/messages',{json:message('absent')});
  assert.equal(missing.status,503);
  assert.match(missing.text,/MODEL_UNAVAILABLE/);
  assert.equal(requests().length,prior);
  assert.ok(!JSON.stringify(await events('new')).includes(prompt('absent')));
});
