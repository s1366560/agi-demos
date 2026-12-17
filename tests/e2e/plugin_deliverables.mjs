// One card fits in a Wasm host request. The complete history does not.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import {signedPackages} from './lib/signed_packages.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {findToolResults,extractToolResultText} from './lib/scenario_helpers.mjs';

test('signed deliverables append and read more than 256 KiB after reboot',async t=>{
  const kit = signedPackages();
  let host;
  const model = await startMockLlm();
  t.after(async ()=>{await host?.stop();await model.close();kit.cleanup();});
  host = await startHost(kit.options);
  await kit.install(host,['llm-router','agent-runtime','deliverables']);
  await host.configureMockLlm(model);
  const {session_id} = await host.createSession({title:'Cards'});
  const api = '/api/v1/p/agistack.';
  const agent = api+'agent-runtime/sessions/'+session_id;
  const path = api+'deliverables/sessions/'+session_id+'/deliverables';
  const cards = Array.from({length:6},(_,i)=>({
    id:'card-'+i,name:'present_deliverable',
    arguments:{title:'Report '+i,kind:'report',content:String(i).repeat(48*1024)},
  }));
  for (const card of cards) {
    model.enqueueTurns([{toolCalls:[card]},{text:'Stored'}]);
    await host.json('POST',agent+'/messages',{json:{message:'Create '+card.arguments.title}});
    const [result] = findToolResults(await host.json('GET',agent+'/events'),card.id);
    assert.equal(result?.is_error,false,result ? extractToolResultText(result).slice(0,100):card.id);
  }
  await host.stop();
  host=await startHost(kit.options);
  const stored = [];
  let cursor = 0;
  do {
    const page = await host.json('GET',path,{query:{limit:2,cursor}});
    assert.equal(page.items.length,2);
    stored.push(...page.items);
    cursor=page.next_cursor;
    if (cursor!==null) assert.equal(cursor,stored.length);
  } while(cursor!==null);
  assert.equal(stored.length,cards.length);
  for (const card of cards) {
    const item=stored.find(c=>c.title===card.arguments.title);
    assert.equal(item?.id,'call-'+card.id);
    assert.ok(item.content===card.arguments.content);
  }
  assert.equal((await host.request('GET',path+'?cursor=100')).status,400);
});
