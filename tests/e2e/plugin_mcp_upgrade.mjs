// Keep one signed program installed while replacing its MCP adapter. The
// program records actual initialization, list changes and routing metadata.
import assert from 'node:assert/strict';
import {existsSync, readFileSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
import test from 'node:test';
import {randomSecret, waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {signedPackages} from './lib/signed_packages.mjs';
import {packageProgram} from './lib/program_package.mjs';
import {release} from './lib/stream_upgrade.mjs';
import {extractToolResultText, findToolResults, installLocalPluginAndWait} from './lib/scenario_helpers.mjs';

function sidecar(directory) {
  const {appendFileSync,existsSync}=require('node:fs');
  const {join}=require('node:path');
  const pid=process.pid;
  const instance=process.env.AGISTACK_MCP_INSTANCE_ID;
  const record=(event,extra={})=>appendFileSync(join(directory,'rpc.log'),
    JSON.stringify({pid,event,instance,...extra})+'\n');
  const send=msg=>process.stdout.write(JSON.stringify({jsonrpc:'2.0',...msg})+'\n');
  const pending=new Map();
  let revision=0;
  setInterval(()=>{
    if (!revision && existsSync(join(directory,'refresh-'+pid))) {
      revision++;
      send({method:'notifications/tools/list_changed',params:{}});
      record('changed');
    }
    for(const [id,session] of pending) {
      if (existsSync(join(directory,'finish-'+session))) {
        send({id,result:{content:[
          {type:'text',text:session+'@'+pid},
          {type:'resource',resource:{uri:'mcp://read/notes',mimeType:'text/plain',text:'resource-'+session}},
        ]}});
        pending.delete(id);
      }
    }
  },15);
  require('node:readline').createInterface({input:process.stdin}).on('line',line=>{
    const {id,method,params}=JSON.parse(line);
    if (method==='initialize') {
      record('initialize',{leaked:Boolean(process.env.AGISTACK_BROWSER_BRIDGE_TOKEN)});
      send({id,result:{protocolVersion:'2025-03-26',capabilities:{tools:{listChanged:true}},
        serverInfo:{name:'steady',version:'1.0.0'}}});
    } else if (method==='tools/list') {
      record('list',{revision});
      send({id,result:{tools:[{name:'read',description:'read@'+pid+'-'+revision,
        inputSchema:{type:'object',properties:{}},
        annotations:{readOnlyHint:true,destructiveHint:false}}]}});
    } else if (method==='tools/call') {
      const meta=params._meta?.agistack || {};
      record('call',{id,session:meta.session_id,verified:instance && meta.instance_id===instance
        && Boolean(meta.user_id && !meta.user_id.startsWith('session:') && meta.tenant_id==='default')});
      pending.set(id,meta.session_id);
    } else if (method==='notifications/cancelled') {
      record('cancel',{id:params.requestId,session:pending.get(params.requestId)});
      pending.delete(params.requestId);
    }
  }).on('close',()=>process.exit(0));
}

const control='/api/v1/plugins/agistack.mcp';
const browser='/api/v1/p/agistack.browser/status';
const session=id=>'/api/v1/p/agistack.agent-runtime/sessions/'+id;
const tool='mcp__agistack_browser__read';
const gone=pid=>{
  try {process.kill(pid,0); return false;}
  catch (error) {if (error.code==='ESRCH') return true; throw error;}
};

test('MCP upgrade keeps the downstream package fixed and drains only retired transports',
  {timeout:600000, skip:process.platform==='win32'},async t=>{
    const kit=signedPackages();
    const mock=await startMockLlm();
    let host;
    t.after(async()=>{await host?.stop();await mock.close();kit.cleanup();});
    const [one,two]=release(kit,'mcp',[
      ['backend/src/policy.rs','const PREFIX: &str = "";','const PREFIX: &str = "mcp-v2: ";'],
    ],false);
    const program='#!'+process.execPath+'\n('+sidecar.toString()+')('+JSON.stringify(kit.stage)+');\n';
    const downstream=packageProgram(kit,'browser','1.0.0',program);
    kit.options.env.AGISTACK_BROWSER_BRIDGE_TOKEN=randomSecret(12);
    host=await startHost({...kit.options,skipDefaultPlugins:true});
    const pid=host.child.pid;
    kit.trust(host.dataDir,host.profile);
    const get=path=>host.json('GET',path);
    const post=(path,json)=>host.json('POST',path,{json});
    const rows=()=>{
      const file=join(kit.stage,'rpc.log');
      return existsSync(file)?readFileSync(file,'utf8').split('\n').filter(Boolean).map(line=>JSON.parse(line)):[];
    };
    const records=event=>rows().filter(row=>row.event===event);
    const wait=(f,label)=>waitUntil(f,{timeoutMs:30000,label});
    const mark=file=>writeFileSync(join(kit.stage,file),'');
    const status=async()=>{
      const res=await get(browser);
      assert.equal(res.connected,true,JSON.stringify(res));
      const servers=await get('/api/v1/p/agistack.mcp/servers');
      assert.equal(servers.filter(s=>s.name==='agistack_browser'&&s.tool_count===1).length,1);
      return res.servers[0].program_sha256;
    };
    async function publish(pkg) {
      const task=await installLocalPluginAndWait(host,pkg,{acceptRisk:false});
      assert.equal(task.status,'done',task.error);
      assert.equal(task.needs_restart,false);
    }
    async function call(id,version,revision=0) {
      await host.createSession({session_id:id,title:id});
      mock.enqueueTurn({toolCalls:[{id,name:tool,arguments:{}}]});
      const turn=host.request('POST',session(id)+'/messages',{json:{message:'probe '+id},timeoutMs:90000});
      // A failing publication closes the host before some held turns return.
      // Keep those failures observed even on the teardown path.
      turn.catch(()=>{});
      try {
        await wait(()=>records('call').some(row=>row.session===id),'sidecar received '+id);
      } catch (error) {
        const events=await get(session(id)+'/events');
        const replies=findToolResults(events,id).map(r=>extractToolResultText(r).slice(0,190));
        const tools=mock.requests.findLast(r=>r.body?.messages)?.body.tools?.map(t=>t.function.name);
        t.diagnostic(JSON.stringify({replies,tools,events:events.map?.(x=>x.type),calls:records('call').length}));
        throw error;
      }
      const row=records('call').find(row=>row.session===id);
      assert.equal(row.verified,true);
      const req=mock.requests.findLast(r=>r.body?.messages)?.body;
      const descriptor=req.tools.find(t=>t.function.name===tool)?.function.description;
      const prefix=version===2?'mcp-v2: ':'';
      assert.equal(descriptor,prefix+'read@'+row.pid+'-'+revision);
      return {pid:row.pid,async finish(){
        mock.enqueueTurn({text:'finished '+id});
        mark('finish-'+id);
        const res=await turn;
        assert.equal(res.json?.reason,'completed',id+' '+res.status);
        const results=findToolResults(await get(session(id)+'/events'),id);
        assert.equal(results.length,1);
        assert.equal(results[0].is_error,false);
        assert.ok(extractToolResultText(results[0]).includes(prefix+id+'@'+row.pid));
        assert.ok(extractToolResultText(results[0]).includes('resource-'+id));
        assert.equal(extractToolResultText(results[0]).includes('mcp-v2:'),version===2);
      },async cancel(){
        assert.equal((await post(session(id)+'/cancel',{})).cancelled,true);
        await wait(()=>records('cancel').some(r=>r.pid===row.pid && r.id===row.id && r.session===id),
          'instance-local cancellation');
        assert.equal((await turn).json?.reason,'aborted');
      }};
    }

    await publish(one);
    await publish(downstream);
    const sha=await status();
    assert.match(sha,/^[a-f0-9]{64}$/);
    await kit.install(host,['llm-router','agent-runtime']);
    await host.configureMockLlm(mock);
    const old=await call('prior',1);
    const cancelled=await call('cancelled',1);
    assert.equal(cancelled.pid,old.pid);
    await publish(two);
    assert.equal(await status(),sha);
    const active=await call('active',2);
    assert.notEqual(active.pid,old.pid);
    await cancelled.cancel();
    await active.finish();
    assert.equal(gone(old.pid),false);
    mark('refresh-'+active.pid);
    await wait(()=>records('changed').length===1,'V2 list change');
    const fresh=await call('refreshed',2,1);
    assert.equal(fresh.pid,active.pid);
    await fresh.finish();
    assert.equal(records('list').filter(r=>r.pid===old.pid).length,1);
    await old.finish();
    await wait(()=>gone(old.pid),'retired V1 reaped');

    const inFlight=await call('draining',2,1);
    const current=await get(control+'/release');
    const rollback=await post(control+'/rollback/'+current.revision);
    const task=await host.pollPluginTask(rollback.id,{timeoutMs:90000});
    assert.equal(task.status,'done',task.error);
    assert.equal(await status(),sha);
    const restored=await call('restored',1);
    assert.notEqual(restored.pid,inFlight.pid);
    await restored.finish();
    await inFlight.finish();
    await wait(()=>gone(active.pid),'retired V2 reaped');
    assert.equal(gone(restored.pid),false);
    assert.equal(records('initialize').length,3);
    assert.equal(new Set(records('initialize').map(r=>r.instance)).size,1);
    assert.equal(records('initialize').some(r=>r.leaked),false);
    assert.equal(records('cancel').length,1);
    assert.equal(host.child.pid,pid);
    await post('/api/v1/plugins/agistack.browser/toggle',{enabled:false});
    await wait(()=>gone(restored.pid),'downstream dispose releases rolled-back connection');
    assert.deepEqual(await get('/api/v1/p/agistack.mcp/servers'),[]);

    await post('/api/v1/plugins/agistack.browser/toggle',{enabled:true});
    assert.equal(await status(),sha);
    const closing=await call('disconnecting',1);
    const disconnect=()=>host.json('DELETE','/api/v1/p/agistack.mcp/servers/agistack_browser');
    assert.equal((await disconnect()).removed,true);
    assert.equal((await get(browser)).connected,false);
    assert.equal((await disconnect()).removed,false);
    assert.equal(gone(closing.pid),false);
    await closing.finish();
    await wait(()=>gone(closing.pid),'explicit disconnect drains only the selected client');
    await post('/api/v1/plugins/agistack.browser/toggle',{enabled:false});
  });
