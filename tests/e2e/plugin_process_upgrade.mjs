// Keep the MCP publisher fixed and actually replace each signed stdio program.
// Run only controlled loopback and recording peers in an isolated profile.
import assert from 'node:assert/strict';
import {existsSync, realpathSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
import test from 'node:test';
import {randomSecret, waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockBrowserBridgeServer} from './lib/mcp_stdio.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {processFixtures} from './lib/process_fixtures.mjs';
import {extractToolResultText, findToolResults, installLocalPluginAndWait} from './lib/scenario_helpers.mjs';
import {signedPackages} from './lib/signed_packages.mjs';

const api='/api/v1/p/agistack.';
const plugins='/api/v1/plugins/agistack.';
const session=id=>api+'agent-runtime/sessions/'+id;
const tabs=title=>[{tabId:7, windowId:1, title, url:'http://127.0.0.1/', active:true}];
const listTabs=['browser__browser_list_tabs',{backend:'chrome'}];
const listApps=['cua__computer_list_apps',{}];
const definition=['lsp__lsp',{operation:'goToDefinition',file_path:'main.c',line:1,character:1}];
function reaped(pid) {
  try { process.kill(pid,0); return false; }
  catch(error) { if(error.code==='ESRCH') return true; throw error; }
}

test('signed Browser, CUA and LSP keep active calls on their original process and target',
  {timeout:600000,skip:process.platform==='win32'},async t=>{
    const kit=signedPackages();
    const mock=await startMockLlm();
    mock.setDefaultTurn({text:'done'});
    const target=processFixtures(kit);
    const mark=name=>writeFileSync(target.marker(name),'');
    const expectedToken=randomSecret(16);
    const browserGate=Promise.withResolvers();
    let entered=false;
    const first=await startMockBrowserBridgeServer({expectedToken,tabs:async()=>{
      entered=true;
      await browserGate.promise;
      return tabs('private-v1');
    }});
    const second=await startMockBrowserBridgeServer({tabs:tabs('isolated-v2')});
    let host;
    t.after(async()=>{
      browserGate.resolve();
      for(const id of ['cua','lsp']) mark(id+'-one-resume');
      await host?.stop();
      await Promise.all([mock.close(),first.close(),second.close()]);
      kit.cleanup();
    });
    const {env,dataDir}=kit.options;
    env.AGISTACK_BROWSER_BRIDGE_TOKEN=expectedToken;
    env.AGISTACK_BROWSER_BRIDGE_URL=first.wsUrl;
    kit.trust(dataDir,'desktop');
    writeFileSync(join(dataDir,'profiles/desktop/profile.patch.yaml'),JSON.stringify({
      version:2,revision:0,rows:{'agistack.browser':{config:{bridge_url:first.wsUrl}}},
    }));
    host=await startHost(kit.options);
    const original=host.child.pid;
    const get=path=>host.json('GET',path);
    const post=(path,json)=>host.json('POST',path,{json});
    const wait=(condition,label)=>waitUntil(condition,{label,timeoutMs:15000});
    const status=async id=>(await get(api+id+'/status')).servers[0];
    async function check(id,sha) {
      const server=await status(id);
      assert.equal(server.connected,true,id+' '+server.error);
      assert.equal(server.program_sha256,sha);
      assert.equal(host.child.pid,original);
    }
    async function install(id,pack,v2=false) {
      const task=await installLocalPluginAndWait(host,v2?pack.after:pack.before,{acceptRisk:false});
      assert.equal(task.status,'done',id+' '+task.error);
      assert.equal(task.needs_restart,false);
      if(v2 && !pack.native) assert.ok(target.history().some(line=>line.startsWith('exec-'+id+'-')));
      await check(id,v2?pack.current:pack.previous);
    }
    async function rollback(id,pack) {
      const release=await get(plugins+id+'/release');
      const job=await post(plugins+id+'/rollback/'+release.revision);
      const task=await host.pollPluginTask(job.id,{timeoutMs:90000});
      assert.equal(task.status,'done',id+' '+task.error);
      assert.equal(task.needs_restart,false);
      await check(id,pack.previous);
      // The launcher variant additionally records every PID for reap checks.
      if(pack.native) return;
      const children=target.history().filter(line=>line.startsWith('exec-'+id+'-'))
        .map(line=>Number(line.split('-').at(-1)));
      assert.ok(children.length>0 && children.every(pid=>pid>0));
      await wait(()=>children.every(reaped),id+' replaced processes exited');
    }
    async function configure(id,config) {
      await host.json('PUT',plugins+id+'/config',{json:{config}});
      await post(plugins+id+'/toggle',{enabled:false,cascade:false});
      await post(plugins+id+'/toggle',{enabled:true,cascade:false});
    }
    async function turn(id,[suffix,args],expectError=false) {
      await host.createSession({session_id:id,title:id});
      mock.enqueueTurn({toolCalls:[{id,name:'mcp__agistack_'+suffix,arguments:args}]});
      const result=await host.request('POST',session(id)+'/messages',{json:{message:'Check '+id},timeoutMs:90000});
      assert.equal(result.status,200,id);
      const calls=findToolResults(await get(session(id)+'/events'),id);
      assert.equal(calls.length,1,id);
      const text=extractToolResultText(calls[0]);
      assert.equal(calls[0].is_error,expectError,id+' '+text.slice(0,256));
      return text;
    }
    async function pause(id,tool,ready=()=>existsSync(target.marker(id+'-ready'))) {
      mark(id+'-pause');
      const result=turn(id,tool);
      let done=false;
      const readyOrDone=wait(()=>done||ready(),id+' reached original peer');
      await Promise.race([readyOrDone,result.then(()=>assert.fail(id+' was not held by the peer'))])
        .finally(()=>{done=true;});
      return {async finish() {
        mark(id+'-resume');
        return result;
      }};
    }
    await kit.install(host,['mcp','llm-router','agent-runtime']);
    await host.configureMockLlm(mock);

    const browser=target.browser(second);
    await install('browser',browser);
    const prior=await pause('browser-one',listTabs,()=>entered);
    await install('browser',browser,true);
    assert.equal(second.upgrades.length,1);
    assert.ok(!second.upgrades[0].headers.authorization);
    assert.match(await turn('browser-two',listTabs),/isolated-v2/);
    browserGate.resolve();
    assert.match(await prior.finish(),/private-v1/);
    await rollback('browser',browser);
    assert.match(await turn('browser-restored',listTabs),/private-v1/);
    // Same bytes, different URL. A credential must be bound to both.
    await configure('browser',{bridge_url:second.wsUrl,sidecar_bin:''});
    await check('browser',browser.previous);
    assert.match(await turn('browser-moved',listTabs),/isolated-v2/);
    assert.ok(second.upgrades.length>=2);
    assert.ok(second.upgrades.every(event=>!event.headers.authorization));

    const cua=target.cua();
    await install('cua',cua);
    const ongoing=await pause('cua-one',listApps);
    await install('cua',cua,true);
    const count=mock.requests.length;
    const next=turn('cua-two',listApps);
    await wait(()=>mock.requests.length>count,'next request admitted');
    assert.ok(!target.history().includes('start-two'));
    assert.match(await ongoing.finish(),/record-only-one/);
    assert.match(await next,/record-only-two/);
    assert.deepEqual(target.history().filter(x=>/^(start|end)-/.test(x)),
      ['start-one','end-one','start-two','end-two']);
    await rollback('cua',cua);
    assert.match(await turn('cua-restored',listApps),/record-only-one/);
    const beforeRevoke=target.history();
    await host.json('PUT',plugins+'cua/permissions',{json:{
      granted_permissions:['route:register:/status','event:request:mcp.server.status',
        'event:request:mcp.server.disconnect'],
    }});
    assert.equal((await status('cua')).connected,false);
    await turn('cua-revoked',listApps,true);
    assert.deepEqual(target.history(),beforeRevoke);

    const lsp=target.lsp();
    const missing=await installLocalPluginAndWait(host,lsp.before,{acceptRisk:false});
    assert.equal(missing.status,'done',missing.error);
    assert.equal((await status('lsp')).error,'workspace_unavailable');
    await kit.install(host,['dev-workspace']);
    await wait(async()=>(await status('lsp')).connected,'LSP workspace activation');
    await check('lsp',lsp.previous);
    const workspace=api+'dev-workspace/workspace';
    const current=await get(workspace);
    const initial=await pause('lsp-one',definition);
    await install('lsp',lsp,true);
    const selected=await post(workspace+'/switch',{revision:current.revision,path:target.second});
    assert.equal(selected.current_root,realpathSync(target.second));
    await wait(async()=>(await status('lsp')).workspace_revision===selected.revision,'LSP rebind');
    await check('lsp',lsp.current);
    const fresh=await turn('lsp-two',definition);
    assert.match(fresh,/second\/main.c/);
    assert.match(fresh,/beta-root/);
    assert.match(fresh,/two/);
    const old=await initial.finish();
    assert.match(old,/workspace\/main.c/);
    assert.match(old,/alpha-root/);
    assert.match(old,/one/);
    await rollback('lsp',lsp);
    const restored=await turn('lsp-restored',definition);
    assert.match(restored,/second\/main.c/);
    assert.match(restored,/beta-root/);
    assert.match(restored,/\bone\b/);
    assert.doesNotMatch(restored,/\btwo\b/);
    writeFileSync(join(target.second,'main.c'),'malformed');
    assert.match(await turn('malformed',definition,true),/protocol error/i);
    await configure('lsp',{command:target.marker('no-language-server')});
    assert.equal((await status('lsp')).error,'no_tools');
  });

// Bypass the Host queue intentionally. This also models a cancelled parent
// request while its sidecar is still inside a native exchange.
test('a new CUA process cannot dispatch while the previous recording helper is busy',
  {timeout:30000,skip:process.platform==='win32'},async t=>{
    const {spawn}=await import('node:child_process');
    const {createInterface}=await import('node:readline');
    const kit=signedPackages();
    const target=processFixtures(kit);
    const children=[];
    const mark=name=>writeFileSync(target.marker(name),'');
    t.after(async()=>{
      mark('click-one-resume');
      for(const child of children) {
        const exited=new Promise(resolve=>child.once('exit',resolve));
        child.stdin.end();
        if(child.exitCode===null && !child.signalCode) await exited;
      }
      kit.cleanup();
    });
    function recorder(instance) {
      const helper=instance==='one'?kit.options.env.AGISTACK_CUA_HELPER_BIN:target.helper(instance);
      // No inherited helper, desktop environment, host credential or real target.
      const child=spawn(target.executable('cua'),['--helper-bin',helper],{
        env:{HOME:kit.stage,PATH:'/usr/bin:/bin',AGISTACK_MCP_INSTANCE_ID:instance,
          AGISTACK_DEVICE_ID:'record-only'},
      });
      children.push(child);
      const stream=createInterface({input:child.stdout})[Symbol.asyncIterator]();
      const meta={device_id:'record-only',instance_id:instance,user_id:'operator',tenant_id:'local'};
      let id=0;
      return async (snapshot,user='operator')=>{
        const args={app:'com.example.record-only'};
        if(snapshot) Object.assign(args,{element_index:0,snapshot_id:'observed-'+snapshot});
        child.stdin.write(JSON.stringify({jsonrpc:'2.0',id:++id,method:'tools/call',params:{
          name:snapshot?'computer_click':'computer_get_app_state',arguments:args,
          _meta:{agistack:{...meta,user_id:user}},
        }})+'\n');
        const row=JSON.parse((await stream.next()).value);
        assert.equal(row.id,id);
        return row.result;
      };
    }
    const first=recorder('one');
    const second=recorder('two');
    assert.equal((await first()).isError,false);
    mark('click-one-pause');
    const pending=first('one');
    await waitUntil(()=>existsSync(target.marker('click-one-ready')),{label:'recorded first action',timeoutMs:6000});
    assert.equal((await second('one')).content[0].text,'cua_device_unavailable');
    mark('click-one-resume');
    assert.equal((await pending).isError,false);
    assert.equal((await second('one')).isError,true);
    assert.equal((await second()).isError,false);
    assert.equal((await second('two','different-operator')).isError,true);
    assert.equal((await second('two')).isError,false);
    assert.deepEqual(target.history(),['record-click-one','record-click-two']);
  });
