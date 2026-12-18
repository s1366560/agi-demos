// Run against a compiled Host. Only the model router and the Bot are installed.
import assert from 'node:assert/strict';
import {join} from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import test from 'node:test';
import {waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {installLocalPluginAndWait} from './lib/scenario_helpers.mjs';
import {signedPackages} from './lib/signed_packages.mjs';
import {release} from './lib/stream_upgrade.mjs';

const bot = '/api/v1/p/agistack.bot';
const plugin = '/api/v1/plugins/agistack.bot';

test('signed Bot changes only new claims and drains old model calls across publication and rollback',
  {timeout:600_000},async t=>{
    const kit = signedPackages();
    const mock = await startMockLlm();
    const work = [];
    const options = {...kit.options,skipDefaultPlugins:true};
    let host, db, unexpected = 0;
    t.after(async()=>{
      for (const item of work) item.gate?.resolve();
      db?.close();
      await host?.stop({keepDirs:true});
      await mock.close();
      kit.cleanup();
    });
    const [v1,v2,legacy] = release(kit,'bot',[
      ['backend/src/policy.rs','let system = instruction(observe, direct || report);','$& let system = format!("[V2] {system}");'],
    ],true);
    host = await startHost(options);
    let pid = host.child.pid;
    const get = path => host.json('GET',path);
    const post = (path,json={}) => host.json('POST',path,{json});
    const send = item => post(bot+'/messages',item.message);
    const operation = item => get(bot+'/operations/'+item.message.message_id);
    const deployed = async task => {
      assert.equal(task.status,'done',task.error);
      assert.equal(task.needs_restart,false);
      assert.equal(host.child.pid,pid);
      return get(plugin+'/release');
    };
    const publish = async pkg => deployed(await installLocalPluginAndWait(host,pkg,{acceptRisk:false}));
    await kit.install(host,['llm-router']);
    const seeded=await installLocalPluginAndWait(host,legacy,{acceptRisk:false});
    assert.equal(seeded.status,'done',seeded.error);
    const caps = await get(bot+'/capabilities');
    assert.ok(caps.targets.every(id=>!id.startsWith('agent:') && !id.startsWith('acp:')));
    assert.ok((await host.configureMockLlm(mock)).ok);

    mock.setDefaultTurn(async ({body},response)=>{
      const messages = body.messages || [];
      const input = JSON.stringify(messages.filter(m=>m.role==='user'));
      const item = work.find(w=>input.includes(w.message.text));
      const tool = body.tools?.find(t=>t.function?.name==='bot_decide');
      if (!item || !tool?.function.parameters.properties.action.enum.includes('answer')) {
        unexpected++;
        return {status:400};
      }
      const system = messages.filter(m=>m.role==='system');
      const call = {v2:JSON.stringify(system).includes('[V2] '),aborted:false};
      item.calls.push(call);
      response.once('close',()=>{call.aborted=!response.writableEnded;});
      if (item.gate) await item.gate.promise;
      return {toolCalls:[{id:'answer-'+item.label,name:'bot_decide',arguments:{
        action:'answer',text:item.answer,verified:true,verification:'Direct answer',
      }}]};
    });
    const create = async (label,v2,hold=false) => {
      const saved = await post(bot+'/bots',{name:'Test '+label,targets:[]});
      const message = {conversation_id:'bot:'+saved.id,message_id:'msg-'+label,text:'Independent work '+label+'.'};
      const item = {message,label,v2,answer:'Done '+label,calls:[],gate:hold?Promise.withResolvers():null};
      work.push(item);
      return item;
    };
    const checkCall = item => {
      assert.equal(item.calls.length,1,item.label+' model call count');
      assert.equal(item.calls[0].aborted,false,item.label+' original model request aborted');
      assert.equal(item.calls[0].v2,item.v2,item.label+' wrong package at model');
    };
    const waitForCall = async item => {
      await waitUntil(()=>item.calls.length || unexpected,{timeoutMs:15_000,label:item.label+' model admission'});
      assert.equal(unexpected,0);
      checkCall(item);
      const pending = await operation(item);
      assert.equal(pending.status,'running');
      assert.equal(pending.session_id,item.message.conversation_id);
      item.receipt = {message_id:pending.message_id,request_id:pending.request_id,task_id:pending.task_id};
      assert.equal(item.receipt.message_id,item.message.message_id);
      assert.ok(item.receipt.request_id && item.receipt.task_id);
    };
    const retry = async item => {
      const copies = await Promise.all([send(item),send(item)]);
      assert.deepEqual(copies,[item.receipt,item.receipt]);
      const conflict = await host.request('POST',bot+'/messages',{json:{...item.message,text:'Changed work'}});
      assert.equal(conflict.status,409);
      checkCall(item);
    };
    const done = async item => {
      item.gate?.resolve();
      const result = await waitUntil(async()=>{
        const row = await operation(item);
        return !['accepted','running'].includes(row.status) && row;
      },{timeoutMs:20_000,label:item.label+' completion'});
      assert.equal(result.status,'completed',item.label+' '+(result.failure?.code||result.status));
      assert.equal(result.task_id,item.receipt.task_id);
      assert.equal(result.request_id,item.receipt.request_id);
      checkCall(item);
    };
    const completeNew = async item => {
      item.receipt = await send(item);
      await done(item);
    };
    const prior=await create('initial',false,true);
    await send(prior);
    await waitForCall(prior);
    const initial=await publish(v1);
    await done(prior);
    await retry(prior);
    // Observe actual persisted ownership while the model is blocked. Crossing
    // the original deadline proves renewal, not just a short successful RPC.
    db = new DatabaseSync(join(host.dataDir,'agistack.db'),{readOnly:true});
    const query = db.prepare(`SELECT json_extract(job.value,'$.due') AS due,
      json_extract(job.value,'$.fence') AS fence
      FROM plugin_journal_state state, json_each(state.body,'$.jobs') job
      WHERE state.plugin_id='agistack.bot' AND json_extract(job.value,'$.task.task_id')=?`);
    const publication = db.prepare("SELECT rev,body FROM plugin_journal_state WHERE plugin_id='agistack.bot:publication'");
    const firstPublication = publication.get();
    const claim = item => query.get(item.receipt.task_id);
    const renewed = async (item,original) => {
      assert.ok(original?.fence && original.due>0);
      await waitUntil(()=>Date.now()>original.due,{timeoutMs:15_000,label:item.label+' original lease expiry'});
      const active = claim(item);
      checkCall(item);
      assert.ok(active && active.fence===original.fence,item.label+' was reclaimed');
      assert.ok(active.due>Date.now(),item.label+' lease expired');
      assert.equal((await operation(item)).status,'running');
    };

    // Drop the response body before decoding the receipt. The operation ID
    // alone must recover the submitted task, including through a new package.
    const old = await create('amber',false,true);
    const lost = await fetch(host.url+bot+'/messages',{
      method:'POST',headers:{...host.authHeaders(),'Content-Type':'application/json'},
      body:JSON.stringify(old.message),signal:AbortSignal.timeout(15_000),
    });
    assert.equal(lost.status,202);
    await lost.body.cancel();
    await waitForCall(old);
    const before = claim(old);
    const upgraded = await publish(v2);
    assert.equal(upgraded.previous_artifact,initial.artifact);
    assert.notEqual(upgraded.artifact,initial.artifact);
    await retry(old);
    const current = await create('cobalt',true,true);
    const received = await send(current);
    await waitForCall(current);
    assert.deepEqual(current.receipt,received);
    assert.notEqual(current.receipt.task_id,old.receipt.task_id);
    const batch = [];
    for (const name of ['coral','silver','jade','gold']) batch.push(await create(name,true));
    await Promise.all(batch.map(completeNew));
    await renewed(old,before);
    await done(old);
    await retry(old);

    const during = claim(current);
    const secondPublication = publication.get();
    assert.notEqual(secondPublication.body,firstPublication.body);
    const rollback = await post(plugin+'/rollback/'+upgraded.revision);
    const restored = await deployed(await host.pollPluginTask(rollback.id));
    assert.equal(restored.artifact,initial.artifact);
    assert.equal(restored.previous_artifact,upgraded.artifact);
    await retry(current);
    await completeNew(await create('bronze',false));
    await renewed(current,during);
    await done(current);
    await retry(current);
    db.close();
    db = undefined;

    const file=join(host.dataDir,'agistack.db');
    await host.stop({keepDirs:true});
    // Reproduce the crash window after the installation pointer commits
    // rollback, before its worker publishes the next scheduler revision.
    db = new DatabaseSync(file);
    const interrupted = db.prepare("UPDATE plugin_journal_state SET rev=?,body=? WHERE plugin_id='agistack.bot:publication' AND rev=? AND body=?");
    assert.equal(interrupted.run(secondPublication.rev,secondPublication.body,
      secondPublication.rev+1,firstPublication.body).changes,1);
    db.close();
    db=undefined;
    host = await startHost(options);
    pid = host.child.pid;
    assert.ok((await host.configureMockLlm(mock)).ok);
    assert.equal((await get(plugin+'/release')).artifact,initial.artifact);
    for (const item of work) {
      assert.deepEqual(await send(item),item.receipt);
      assert.equal((await operation(item)).status,'completed');
    }
    await completeNew(await create('quartz',false));
    const snapshot = await get(bot+'/snapshot');
    for (const item of work) {
      const rows = snapshot.tasks.filter(task=>task.task_id===item.receipt.task_id);
      assert.equal(rows.length,1,item.label);
      assert.equal(rows[0].state,'completed');
      assert.equal(rows[0].result,item.answer);
      checkCall(item);
    }

    // A permission change also applies to work retained by the previous
    // release. Neither pending result may commit or cause another inference.
    const retiring = await create('opal',false,true);
    await send(retiring);
    await waitForCall(retiring);
    await publish(v2);
    const active = await create('ruby',true,true);
    await send(active);
    await waitForCall(active);
    const inFlight = [retiring,active];
    const grants = (await get('/api/v1/plugins')).plugins.find(p=>p.id==='agistack.bot').permissions_granted;
    const generate = 'event:request:llm.bot.generate';
    assert.ok(grants.includes(generate));
    db = new DatabaseSync(join(host.dataDir,'agistack.db'),{readOnly:true});
    const expiry = db.prepare(`SELECT max(json_extract(job.value,'$.due')) AS due
      FROM plugin_journal_state state, json_each(state.body,'$.jobs') job
      WHERE state.plugin_id='agistack.bot' AND json_extract(job.value,'$.task.task_id') IN (?,?)`)
      .get(...inFlight.map(item=>item.receipt.task_id)).due;
    assert.ok(expiry>Date.now());
    await host.json('PUT',plugin+'/permissions',{json:{granted_permissions:grants.filter(g=>g!==generate)}});
    await waitUntil(()=>inFlight.every(item=>item.calls[0].aborted),{timeoutMs:10_000,label:'both revoked requests closed'});
    for (const item of inFlight) item.gate.resolve();
    await waitUntil(()=>Date.now()>expiry,{timeoutMs:15_000,label:'revoked worker lease expiry'});
    for (const item of inFlight) {
      const final = await operation(item);
      assert.equal(final.task_id,item.receipt.task_id);
      assert.notEqual(final.status,'completed');
      assert.equal(item.calls.length,1);
    }
    assert.equal(unexpected,0);
    assert.equal(mock.requests.filter(r=>r.body?.messages).length,work.length);
  });
