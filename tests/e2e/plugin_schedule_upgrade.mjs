// Run only with a disposable signed desktop Host. SQLite triggers cut power
// at the Agent reservation and receipt boundaries without testing backdoors.
import assert from 'node:assert/strict';
import {DatabaseSync} from 'node:sqlite';
import {join} from 'node:path';
import test from 'node:test';
import {waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {findEventsByType,installLocalPluginAndWait} from './lib/scenario_helpers.mjs';
import {signedPackages} from './lib/signed_packages.mjs';
import {release} from './lib/stream_upgrade.mjs';

const schedules='/api/v1/p/agistack.orchestration/schedules';
const control='/api/v1/plugins/agistack.orchestration';
const partition='agistack.orchestration:schedules';
const wait=(check,label)=>waitUntil(check,{timeoutMs:25000,label});

test('signed scheduler reserves once, recovers both sides of dispatch and fences a retiring worker',
  {timeout:600000},async t=>{
    const kit=signedPackages();
    const mock=await startMockLlm();
    let host,db,unblock;
    t.after(async()=>{
      unblock?.();
      db?.close();
      await host?.stop({keepDirs:true});
      await mock.close();
      kit.cleanup();
    });
    const [v1,v2]=release(kit,'orchestration',[
      ['backend/src/policy.rs','[Scheduled Trigger: {title}]','[V2 Trigger: {title}]'],
    ],false);
    host=await startHost(kit.options);
    await kit.install(host,['llm-router','agent-runtime']);
    async function install(pkg){
      const task=await installLocalPluginAndWait(host,pkg,{acceptRisk:false});
      assert.equal(task.status,'done',task.error);
      assert.equal(task.needs_restart,false);
    }
    await install(v1);
    assert.ok((await host.configureMockLlm(mock)).ok);
    mock.setDefaultTurn({text:'turn complete'});
    const get=path=>host.json('GET',path);
    const post=(path,json)=>host.json('POST',path,{json});
    const schedule=async sid=>{
      await host.createSession({session_id:sid,title:sid});
      const json={scope_id:sid,title:sid,kind:'after',after_seconds:1,prompt:'run '+sid};
      // A retiring worker may commit a receipt between load and create. Only
      // this explicit pre-commit conflict is safe to submit again.
      for (let attempt=0;attempt<3;attempt++) {
        const result=await host.request('POST',schedules,{json});
        if (result.status===409 && result.json?.error==='runtime error: schedule writer changed') continue;
        assert.equal(result.status,200,'create schedule '+sid);
        return result.json;
      }
      assert.fail('schedule writer did not stabilize for '+sid);
    };
    const events=async sid=>get('/api/v1/p/agistack.agent-runtime/sessions/'+sid+'/events');
    const messages=async sid=>findEventsByType(await events(sid),'user_message');
    const verify=async(sid,task,version)=>{
      await wait(async()=> (await messages(sid)).length,'delivery to '+sid);
      const items=await messages(sid);
      assert.equal(items.length,1,sid);
      const text=JSON.stringify(items[0]);
      assert.ok(text.includes(task.id+'@'+task.next_fire_at_ms),sid+' original occurrence');
      assert.ok(text.includes(version===1?'[Scheduled Trigger: ':'[V2 Trigger: '),sid+' policy version');
    };
    db=new DatabaseSync(join(kit.options.dataDir,'agistack.db'));
    db.exec('PRAGMA busy_timeout=5000');
    const outbox=()=>JSON.parse(db.prepare('SELECT body FROM plugin_journal_state WHERE plugin_id=?').get(partition).body).pending;
    const receipts=()=>db.prepare('SELECT body FROM plugin_journal_entries WHERE plugin_id=? ORDER BY seq').all(partition).map(row=>JSON.parse(row.body));
    const settle=async sid=>wait(()=>receipts().some(r=>r.session_id===sid&&r.status==='completed'),'completion '+sid);
    const restart=async()=>{
      await host.stop({keepDirs:true});
      host=await startHost(kit.options);
    };

    // Keep V1's reservation pending without blocking fresh V2 sessions.
    const pid=host.child.pid;
    db.exec(`CREATE TRIGGER reject_reservation BEFORE INSERT ON plugin_journal_entries
      WHEN NEW.plugin_id='agistack.agent-runtime:service:agistack.orchestration' AND NEW.item='frozen'
      BEGIN SELECT RAISE(ABORT,'simulated storage outage'); END;`);
    const first=await schedule('frozen');
    await wait(()=>Object.keys(outbox()).length===1,'V1 reserved');
    const [operation]=Object.keys(outbox());
    assert.match(operation,/^sched-/);
    assert.equal((await messages('frozen')).length,0);
    await install(v2);
    assert.equal((await get(schedules+'?unconfirmed=1'))[0].schedule_id,first.id);
    const live=await schedule('live-v2');
    await verify('live-v2',live,2);
    await settle('live-v2');
    assert.equal(host.child.pid,pid);
    assert.deepEqual(Object.keys(outbox()),[operation]);
    assert.equal((await messages('frozen')).length,0);
    await restart();
    db.exec('DROP TRIGGER reject_reservation');
    await verify('frozen',first,1);
    await settle('frozen');
    assert.equal(receipts().find(r=>r.session_id==='frozen').operation_id,operation);

    // V2's Agent has accepted a message, but acknowledgement to the sender
    // fails. After restarting, a receipt query must not start another turn.
    db.exec(`CREATE TRIGGER reject_ack BEFORE INSERT ON plugin_journal_entries
      WHEN NEW.plugin_id='${partition}' BEGIN SELECT RAISE(ABORT,'simulated lost ack'); END;`);
    const second=await schedule('ack');
    await verify('ack',second,2);
    await wait(async()=>findEventsByType(await events('ack'),'turn_end').length,'Agent finished');
    assert.equal(Object.keys(outbox()).length,1);
    await restart();
    db.exec('DROP TRIGGER reject_ack');
    await settle('ack');
    assert.equal((await messages('ack')).length,1);

    // Keep a genuine V2 model call alive. V1 must claim the next occurrence
    // while the old activation still has an execution lease.
    const held=new Promise(resolve=>{unblock=resolve;});
    let entered=false;
    mock.enqueueTurn({text:'held',beforeChunk:async()=>{entered=true;await held;}});
    const prior=await schedule('prior');
    await wait(()=>entered,'blocked V2');
    const releaseInfo=await get(control+'/release');
    const rollback=await post(control+'/rollback/'+releaseInfo.revision);
    const done=await host.pollPluginTask(rollback.id,{timeoutMs:90000});
    assert.equal(done.status,'done',done.error);
    const restored=await schedule('restored');
    await verify('restored',restored,1);
    await settle('restored');
    unblock();
    await verify('prior',prior,2);
    await settle('prior');
    await restart();
    assert.equal((await get(schedules+'?unconfirmed=1')).length,0);
    for(const sid of ['frozen','live-v2','ack','prior','restored']){
      assert.equal((await messages(sid)).length,1,sid);
      assert.equal(receipts().filter(r=>r.session_id===sid&&r.status==='completed').length,1);
    }
  });
