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
import {release} from './lib/stream_upgrade.mjs';
import {recordingDesktop} from './lib/recording_desktop.mjs';
import {signedPackages} from './lib/signed_packages.mjs';

const api='/api/v1/p/agistack.';
const plugins='/api/v1/plugins/agistack.';
const session=id=>api+'agent-runtime/sessions/'+id;
const tabs=title=>[{tabId:7, windowId:1, title, url:'http://127.0.0.1/', active:true}];
const listTabs=['browser__browser_list_tabs',{backend:'chrome'}];
const definition=['lsp__lsp',{operation:'goToDefinition',file_path:'main.c',line:1,character:1}];
function reaped(pid) {
  try { process.kill(pid,0); return false; }
  catch(error) { if(error.code==='ESRCH') return true; throw error; }
}

test('signed Browser and LSP keep active calls on their original process and target',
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
      mark('lsp-one-resume');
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

// The current public CUA line uses signed Wasm policies with one host-owned
// desktop helper. A different release must never acquire a second device.
test('signed CUA versions share a desktop helper and retain their own app ordering',
  {timeout:420000,skip:process.platform==='win32'},async t=>{
    const kit=signedPackages();
    const desktop=recordingDesktop(kit);
    const mock=await startMockLlm();
    mock.setDefaultTurn({text:'done'});
    let host;
    t.after(async()=>{
      desktop.resume();
      await host?.stop();
      await mock.close();
      kit.cleanup();
    });
    const [one,two]=release(kit,'cua',[
      ['backend/src/policy.rs','const ORDER: &str = "id";','const ORDER: &str = "displayName";'],
    ]);
    host=await startHost(kit.options);
    await kit.install(host,['llm-router','agent-runtime']);
    const pid=host.child.pid;
    assert.ok((await host.configureMockLlm(mock)).ok);
    const get=path=>host.json('GET',path);
    const post=(path,json)=>host.json('POST',path,{json});
    const access=api+'cua/access/';
    const install=async pkg=>{
      const task=await installLocalPluginAndWait(host,pkg,{acceptRisk:false});
      assert.equal(task.status,'done',task.error);
      assert.equal(task.needs_restart,false);
    };
    async function list(id,ptc=false) {
      await host.createSession({session_id:id,title:id});
      const tool=ptc?{name:'cua_run_code',arguments:{code:'return await cua.listApps()'}}:
        {name:'cua',arguments:{method:'listApps',params:{}}};
      mock.enqueueTurn({toolCalls:[{id,...tool}]});
      await host.json('POST',session(id)+'/messages',{json:{message:'List the fixture apps'},timeoutMs:90000});
      const calls=findToolResults(await get(session(id)+'/events'),id);
      assert.equal(calls.length,1,id);
      const text=extractToolResultText(calls[0]);
      assert.equal(calls[0].is_error,false,text.slice(0,200));
      return text;
    }
    const before=/com\.demo\.Alpha[\s\S]*com\.demo\.Zeta/;
    const after=/com\.demo\.Zeta[\s\S]*com\.demo\.Alpha/;
    await install(one);
    const old=list('cua-old');
    let completed=false;
    old.then(()=>{completed=true;},()=>{completed=true;});
    await Promise.race([
      waitUntil(desktop.ready,{timeoutMs:15000,label:'first recording helper request'}),
      old.then(()=>assert.fail('old listing finished early')),
    ]);
    await install(two);
    assert.match(await list('cua-current'),after);
    assert.equal(completed,false);
    desktop.resume();
    assert.match(await old,before);
    assert.match(await list('cua-nested',true),after);
    const id='com.demo.Alpha';
    await post(access+'decision',{id,decision:'always_deny'});
    const info=await get(plugins+'cua/release');
    const job=await post(plugins+'cua/rollback/'+info.revision);
    const task=await host.pollPluginTask(job.id,{timeoutMs:60000});
    assert.equal(task.status,'done',task.error);
    assert.equal(task.needs_restart,false);
    assert.equal((await get(access+'applications')).refusals[0].id,id);
    assert.match(await list('cua-restored'),before);
    assert.equal(host.child.pid,pid);
    const children=desktop.pids();
    assert.equal(children.length,1);
    await post(plugins+'cua/toggle',{enabled:false,cascade:false});
    await waitUntil(()=>reaped(children[0]),{label:'last CUA release retired the helper'});
  });
