// One card fits in a Wasm host request. The complete history does not.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import {signedPackages} from './lib/signed_packages.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {release} from './lib/stream_upgrade.mjs';
import {installLocalPluginAndWait,findToolResults,extractToolResultText} from './lib/scenario_helpers.mjs';

test('signed deliverables append and read more than 256 KiB after reboot',async t=>{
  const kit = signedPackages();
  let host;
  const model = await startMockLlm();
  t.after(async ()=>{await host?.stop();await model.close();kit.cleanup();});
  host = await startHost(kit.options);
  await kit.install(host,['llm-router','agent-runtime']);
  const [first,next] = release(kit,'deliverables',[
    ['backend/src/guest.rs',/\n(\s+)title,\n\s+kind,/, '\n$1title: format!("[V2] {title}"),\n$1kind,'],
  ],false);
  const pid = host.child.pid;
  const install = async pkg => {
    const task = await installLocalPluginAndWait(host,pkg,{acceptRisk:false});
    assert.equal(task.status,'done',task.error);
    assert.equal(task.needs_restart,false);
    assert.equal(host.child.pid,pid);
  };
  await install(first);
  await host.configureMockLlm(model);
  const {session_id} = await host.createSession({title:'Cards'});
  const api = '/api/v1/p/agistack.';
  const agent = api+'agent-runtime/sessions/'+session_id;
  const path = api+'deliverables/sessions/'+session_id+'/deliverables';
  const cards = Array.from({length:6},(_,i)=>({
    id:'card-'+i,name:'present_deliverable',
    arguments:{title:'Report '+i,kind:'report',content:String(i).repeat(48*1024)},
  }));
  let initial;
  for (const [index,card] of cards.entries()) {
    if (index===3) {
      initial = await host.json('GET',path,{query:{limit:2}});
      assert.equal(initial.next_cursor,2);
      await install(next);
      assert.equal((await host.request('GET',api+'deliverables/changes')).status,503);
    }
    if (index===5) {
      const route='/api/v1/plugins/agistack.deliverables';
      const {revision}=await host.json('GET',route+'/release');
      const job=await host.json('POST',route+'/rollback/'+revision,{json:{}});
      const task=await host.pollPluginTask(job.id);
      assert.equal(task.status,'done',task.error);
      assert.equal(task.needs_restart,false);
      assert.equal(host.child.pid,pid);
    }
    model.enqueueTurns([{toolCalls:[card]},{text:'Stored'}]);
    await host.json('POST',agent+'/messages',{json:{message:'Create '+card.arguments.title}});
    const [result] = findToolResults(await host.json('GET',agent+'/events'),card.id);
    assert.equal(result?.is_error,false,result ? extractToolResultText(result).slice(0,100):card.id);
    const {items}=await host.json('GET',path,{query:{limit:1,cursor:index}});
    assert.equal(items[0].title,expectedTitle(index));
  }
  await host.stop();
  host=await startHost(kit.options);
  assert.deepEqual(await host.json('GET',path,{query:{limit:2}}),initial);
  const stored = [...initial.items];
  let cursor = initial.next_cursor;
  do {
    const page = await host.json('GET',path,{query:{limit:2,cursor}});
    assert.equal(page.items.length,2);
    stored.push(...page.items);
    cursor=page.next_cursor;
    if (cursor!==null) assert.equal(cursor,stored.length);
  } while(cursor!==null);
  assert.deepEqual(stored.map(item=>item.id),cards.map(card=>'call-'+card.id));
  for (const [index,card] of cards.entries()) {
    const item=stored.find(c=>c.title===expectedTitle(index));
    assert.equal(item?.id,'call-'+card.id);
    assert.ok(item.content===card.arguments.content);
  }
  assert.equal((await host.request('GET',path+'?cursor=100')).status,400);

  function expectedTitle(index) {
    return (index===3 || index===4 ? '[V2] ' : '') + cards[index].arguments.title;
  }
});
