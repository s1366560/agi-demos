// Two Chrome pages keep separate signed UI graphs. Both send new work to
// the published Bot while a previously admitted model call is still live.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {createRequire} from 'node:module';
import {join} from 'node:path';
import test from 'node:test';
import {REPO_ROOT,waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {installLocalPluginAndWait} from './lib/scenario_helpers.mjs';
import {signedPackages} from './lib/signed_packages.mjs';
import {botSurfaces,assertGuestBoundary} from './lib/plugin_frames.mjs';
import {release} from './lib/stream_upgrade.mjs';

const {chromium}=createRequire(join(REPO_ROOT,'apps/web/package.json'))('playwright-core');
const web=process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT,'apps/web/dist');
const plugin='agistack.bot';
const api='/api/v1/p/'+plugin;
const control='/api/v1/plugins/'+plugin;
const marker='[V2] ';
const botName='Release review';

test('Bot pages keep their original UI and send work to the live version through rollback',
  {timeout:600000},async t=>{
    const kit=signedPackages();
    const mock=await startMockLlm();
    let host,browser;
    const held=Promise.withResolvers();
    t.after(async()=>{
      held.resolve();
      await browser?.close();
      await host?.stop();
      await mock.close();
      kit.cleanup();
    });
    const [one,two]=release(kit,'bot',[
      ['ui/src/BotWorkspace.tsx',"<div className={'bot-app'",`<div data-test-version="0.3.1" className={'bot-app'`],
      ['backend/src/policy.rs','let system = instruction(observe, direct || report);','$& let system = format!("[V2] {system}");'],
    ]);
    host=await startHost({...kit.options,extraArgs:['--web-dist',web]});
    const pid=host.child.pid;
    const get=url=>host.json('GET',url);
    async function publish(pkg){
      const task=await installLocalPluginAndWait(host,pkg,{acceptRisk:false});
      assert.equal(task.status,'done',task.error);
      assert.equal(task.needs_restart,false);
      assert.equal(host.child.pid,pid);
      return get(control+'/release');
    }
    await kit.install(host,['llm-router']);
    const v1=await publish(one);
    assert.equal((await host.configureMockLlm(mock)).ok,true);
    await host.json('POST',api+'/bots',{json:{name:botName,concurrency:4}});

    const calls=[];
    mock.setDefaultTurn(({body})=>{
      const next=body.messages.some(m=>m.role==='system' && JSON.stringify(m.content).includes(marker));
      const index=calls.length;
      const reply=(next?'Second':'First')+' policy response '+index;
      calls.push({next,reply,decision:body.tools?.some(t=>t.function?.name==='bot_decide')});
      return {
        beforeChunk:index===0?()=>held.promise:undefined,
        toolCalls:[{id:randomUUID(),name:'bot_decide',arguments:{
          action:'answer',text:reply,verified:true,verification:'Checked the message',
        }}],
      };
    });

    browser=await chromium.launch({headless:true,...(process.env.CHROME_BIN?
      {executablePath:process.env.CHROME_BIN}:{channel:'chrome'})});
    const context=await browser.newContext({viewport:{width:1540,height:1000}});
    const origin=new URL(host.url).origin;
    await context.route('**/*',route=>{
      const req=route.request();
      return new URL(req.url()).origin===origin?
        route.continue({headers:{...req.headers(),...host.authHeaders()}}):route.abort();
    });
    const failures=[];
    function checkLease(response,lease){
      const headers=response.request().headers();
      assert.ok(headers['x-agistack-ui-lease']===lease.lease_id,'wrong Bot page lease');
      assert.equal(headers['x-agistack-plugin-generation'],lease.generation);
    }
    async function checkUi(doc){
      await doc.page.bringToFront();
      const app=botSurfaces(doc.page).app;
      await app.locator('.bt-island').getByText(botName,{exact:true}).first().waitFor();
      await assertGuestBoundary(app);
      assert.equal(await app.getAttribute('data-test-version'),doc.next?'0.3.1':null);
    }
    async function open(next,{early=false}={}){
      const page=await context.newPage();
      page.setDefaultTimeout(20000);
      const leases=new Map();
      // Delay the first package lease until the independently loaded header
      // has been clicked. The shell must not mount an unleased workspace.
      const gate=Promise.withResolvers();
      if(early){
        await page.route('**/api/v1/ui/leases',async route=>{
          const request=route.request();
          if(request.method()==='POST' && request.postDataJSON()?.plugin_id===plugin) await gate.promise;
          await route.fallback();
        });
      }
      page.on('response',async response=>{
        const path=new URL(response.url()).pathname;
        if(path==='/api/v1/ui/leases'){
          const lease=await response.json().catch(()=>null);
          if(lease?.plugin_id===plugin) leases.set(lease.lease_id,lease);
        }
        if(path.startsWith(api+'/') && !response.ok()) failures.push(path+' '+response.status());
      });
      await page.goto(host.url);
      const openButton=botSurfaces(page).header;
      await assertGuestBoundary(openButton);
      const [snapshot]=await Promise.all([
        page.waitForResponse(r=>new URL(r.url()).pathname===api+'/snapshot'),
        openButton.click().finally(gate.resolve),
      ]);
      assert.equal(snapshot.status(),200);
      const key=snapshot.request().headers()['x-agistack-ui-lease'];
      assert.ok(key,'snapshot must use the Bot page lease');
      const lease=await waitUntil(()=>leases.get(key),{timeoutMs:10000,label:'Bot page package lease'});
      assert.ok(lease.scope.startsWith('page-'));
      checkLease(snapshot,lease);
      const rev=lease.graph.plugins.find(row=>row.plugin_id===plugin)?.rev;
      assert.ok(rev);
      const doc={page,lease,next,rev};
      await checkUi(doc);
      return doc;
    }
    async function send(doc,next){
      await checkUi(doc);
      const index=calls.length;
      const input=botSurfaces(doc.page).app.locator('.bot-composer textarea');
      await input.fill('Check release request '+index);
      const [response]=await Promise.all([
        doc.page.waitForResponse(r=>r.request().method()==='POST' && new URL(r.url()).pathname===api+'/messages'),
        input.press('Enter'),
      ]);
      assert.equal(response.status(),202);
      checkLease(response,doc.lease);
      const receipt=await response.json();
      assert.ok(receipt.request_id && receipt.task_id && receipt.message_id);
      await waitUntil(()=>calls[index],{label:'Bot model dispatch '+index,timeoutMs:20000});
      assert.ok(calls[index].decision);
      assert.equal(calls[index].next,next,'Bot request used the wrong signed policy');
      return {doc,receipt,reply:calls[index].reply};
    }
    async function verify({doc,receipt,reply}){
      await doc.page.bringToFront();
      const snapshot=await waitUntil(async()=>{
        const state=await get(api+'/snapshot');
        const task=state.tasks.find(t=>t.task_id===receipt.task_id);
        return task?.state==='completed' && state;
      },{label:'Bot task completion',timeoutMs:20000});
      const task=snapshot.tasks.find(t=>t.task_id===receipt.task_id);
      assert.equal(task.request_id,receipt.request_id);
      assert.equal(task.result,reply);
      const events=snapshot.messages.filter(m=>m.task_id===receipt.task_id);
      assert.equal(events.filter(m=>m.from==='user').length,1);
      const answers=events.filter(m=>m.type==='task.result');
      assert.equal(answers.length,1);
      const row=botSurfaces(doc.page).app.locator('.bot-thread [data-message-id="'+answers[0].message_id+'"]');
      await row.getByText(reply,{exact:true}).first().waitFor();
    }
    async function draft(doc){
      const input=botSurfaces(doc.page).app.locator('.bot-composer textarea');
      await input.fill('Unsent message');
      const element=await input.elementHandle();
      return async()=>assert.ok(await element.evaluate(el=>el.isConnected && el.value==='Unsent message'),
        'the original Bot composer and draft must survive publication');
    }

    const a=await open(false,{early:true});
    const first=await send(a,false);
    const draftA=await draft(a);
    const v2=await publish(two);
    assert.equal(v2.previous_artifact,v1.artifact);
    await draftA();
    const b=await open(true);
    assert.notEqual(b.rev,a.rev);
    assert.ok(a.lease.lease_id!==b.lease.lease_id);
    await verify(await send(b,true));
    await verify(await send(a,true));
    const old=(await get(api+'/snapshot')).tasks.find(t=>t.task_id===first.receipt.task_id);
    assert.equal(old.state,'planning');
    held.resolve();
    await verify(first);
    const draftB=await draft(b);
    const job=await host.json('POST',control+'/rollback/'+v2.revision);
    const rolled=await host.pollPluginTask(job.id,{timeoutMs:90000});
    assert.equal(rolled.status,'done',rolled.error);
    assert.equal((await get(control+'/release')).artifact,v1.artifact);
    await draftB();
    await verify(await send(b,false));
    await checkUi(a);
    const restored=await open(false);
    assert.equal(restored.rev,a.rev);
    await verify(await send(restored,false));
    assert.equal(calls.length,5);
    assert.equal(host.child.pid,pid);
    assert.deepEqual(failures,[]);
  });
