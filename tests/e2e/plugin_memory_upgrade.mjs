// A real signed package replacement while the first HTTP embedding is in flight.
import assert from 'node:assert/strict';
import {createServer} from 'node:http';
import {once} from 'node:events';
import {DatabaseSync} from 'node:sqlite';
import {join} from 'node:path';
import test from 'node:test';
import {waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {installLocalPluginAndWait} from './lib/scenario_helpers.mjs';
import {signedPackages} from './lib/signed_packages.mjs';
import {release} from './lib/stream_upgrade.mjs';

const id='agistack.memory-graph';
const api='/api/v1/p/'+id;
const memories=api+'/memories';
const control='/api/v1/plugins/'+id;

test('signed memory replacement fences a delayed embedding and reports partial writes',
  {timeout:420000},async t=>{
    const kit=signedPackages();
    const gate=Promise.withResolvers();
    const calls=[];
    const embeddings=createServer(async(req,res)=>{
      let raw='';
      for await(const chunk of req) raw+=chunk;
      const {input}=JSON.parse(raw);
      calls.push(input);
      if(input==='V1\nold') await gate.promise;
      res.writeHead(200,{'Content-Type':'application/json'});
      res.end(JSON.stringify({data:[{embedding:[1,0]}]}));
    });
    const mock=await startMockLlm();
    let host,db;
    t.after(async()=>{
      gate.resolve();
      db?.close();
      await host?.stop();
      embeddings.closeAllConnections();
      embeddings.close();
      await mock.close();
      kit.cleanup();
    });
    const [one,two]=release(kit,'memory-graph',[
      ['backend/src/policy.rs','const TITLE_PREFIX: &str = "";','const TITLE_PREFIX: &str = "[V2] ";'],
    ]);
    embeddings.listen(0,'127.0.0.1');
    await once(embeddings,'listening');
    Object.assign(kit.options.env,{
      AGISTACK_EMBED_URL:'http://127.0.0.1:'+embeddings.address().port,
      AGISTACK_EMBED_API_KEY:undefined,OLLAMA_EMBED_MODEL:undefined,
    });
    host=await startHost(kit.options);
    kit.trust(host.dataDir,host.profile);
    const post=(path,json)=>host.json('POST',path,{json});
    const list=()=>host.json('GET',memories);
    async function publish(pkg) {
      const task=await installLocalPluginAndWait(host,pkg,{acceptRisk:false});
      assert.equal(task.status,'done',task.error);
      assert.equal(task.needs_restart,false);
    }
    await publish(one);
    db=new DatabaseSync(join(host.dataDir,'agistack.db'));
    const count=db.prepare('SELECT COUNT(*) AS n FROM memory_vectors WHERE item_id=?');
    const first=post(memories,{title:'V1',content:'old'});
    // Avoid a timeout waiting for a mock if the initial operation failed.
    await Promise.race([
      waitUntil(()=>calls.includes('V1\nold'),{label:'first embedding',timeoutMs:5000}),
      first.then(()=>assert.fail('V1 did not wait for the test embedding')),
    ]);
    const original=(await list()).find(item=>item.title==='V1');
    assert.ok(original);
    await publish(two);
    const deleted=await host.json('DELETE',memories+'/'+original.id);
    assert.equal(deleted.deleted,true);
    gate.resolve();
    const outcome=await first;
    assert.equal(outcome.index_status,'superseded');
    assert.equal(outcome.indexed_vector,false);
    assert.equal((await list()).some(item=>item.id===original.id),false);
    assert.equal(count.get(original.id).n,0);
    const current=await post(memories,{title:'next',content:'live'});
    assert.equal(current.title,'[V2] next');
    assert.equal(current.index_status,'indexed');
    assert.equal(count.get(current.id).n,1);
    assert.ok(calls.includes('[V2] next\nlive'));
    // Fault is local to this test's disposable database.
    db.exec("CREATE TRIGGER deny_new_index BEFORE INSERT ON memory_vectors BEGIN SELECT RAISE(ABORT,'index unavailable'); END");
    const failed=await post(memories,{title:'fallback',content:'searchable'});
    assert.equal(failed.index_status,'index_failed');
    assert.equal(failed.indexed_vector,false);
    assert.ok((await list()).some(item=>item.id===failed.id && item.content==='searchable'));
    await kit.install(host,['llm-router','agent-runtime']);
    await host.configureMockLlm(mock);
    const {session_id}=await host.createSession({title:'memory-test'});
    mock.enqueueTurns([{text:'OK'},{toolCalls:[{id:'saved',name:'memory_save',arguments:{title:'model',content:'fact'}}]}]);
    await post('/api/v1/p/agistack.agent-runtime/sessions/'+session_id+'/messages',{message:'retain this fact'});
    const distilled=await post(api+'/distill/'+session_id,{});
    assert.equal(distilled.memories_saved,1,JSON.stringify(distilled));
    assert.equal(distilled.index_failures,1,JSON.stringify(distilled));
    assert.ok((await list()).some(item=>item.title==='[V2] model'));
    db.exec('DROP TRIGGER deny_new_index');
    const state=await host.json('GET',control+'/release');
    const job=await post(control+'/rollback/'+state.revision);
    assert.equal((await host.pollPluginTask(job.id)).status,'done');
    assert.equal((await post(memories,{title:'restored',content:'test'})).title,'restored');
    assert.equal(count.get(current.id).n,1);
    assert.equal(count.get(original.id).n,0);
  });
