import { assertGuestBoundary, chat, sessionList, guest } from './lib/plugin_frames.mjs';
// Keep the host, document and live socket fixed while both signed publishers
// change. Assert the rendered controls, observed wire frames and actual model IO.
import assert from 'node:assert/strict';
import {copyFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {join} from 'node:path';
import test from 'node:test';
import {REPO_ROOT,assertBinaryExists,randomSecret,waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {allowLoopbackNetworkPolicy} from './lib/phase_mocks.mjs';
import {findEventsByType,getEventData,installLocalPluginAndWait,startCloudWithSuperadmin} from './lib/scenario_helpers.mjs';
import {signedPackages} from './lib/signed_packages.mjs';
import {cancelLiveStream,sendDuringHistoryLoad,streamPackages} from './lib/stream_upgrade.mjs';

const {chromium,_electron}=createRequire(join(REPO_ROOT,'apps/web/package.json'))('playwright-core');
const desktop=join(REPO_ROOT,'apps/desktop');
const web=process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT,'apps/web/dist');
const agent='agistack.agent-runtime', model='agistack.llm-router';
const apiRoot='/api/v1/p/'+agent+'/sessions/';
const A='stream-a', B='stream-b', C='stream-c';
const prompt=id=>'request-'+id;
const start=id=>'partial-'+id;
const end=id=>'finished-'+id;
const draft=id=>'unsent-'+id;
const input=page=>chat(page).locator('.composer-textarea');

async function fixture(t) {
  const kit=signedPackages();
  t.after(kit.cleanup);
  const mock=await startMockLlm();
  t.after(()=>mock.close());
  const {agent1,agent2,model1,model2}=await streamPackages(kit);
  let image;
  const feeds=[[model,model1,model2],[agent,agent1,agent2]].map(([id,first,second])=>({
    id,first,second,path:join(kit.stage,id+'.agipkg'),
  }));
  async function seed(host,auth) {
    kit.trust(host.dataDir,host.profile);
    for (const {id,first,path} of feeds) {
      copyFileSync(first,path);
      const task=await installLocalPluginAndWait(host,path,{auth,acceptRisk:false});
      assert.equal(task.status,'done',id+' '+task.error);
    }
    if (host.profile==='cloud') await allowLoopbackNetworkPolicy(host,auth);
    await host.configureMockLlm(mock,{auth});
    await host.createSession({session_id:A,title:A},auth);
    image=await host.json('POST',apiRoot+A+'/attachments',{auth,json:{
      session_id:A,filename:'pixel.png',mime_type:'image/png',
      data_base64:'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=',
    }});
  }
  async function publish(api,rollback=false) {
    for (const {id,second,path} of rollback ? [...feeds].reverse() : feeds) {
      const prefix='/api/v1/plugins/'+id;
      if (!rollback) copyFileSync(second,path);
      const release=await api('GET',prefix+'/release');
      const job=rollback ? await api('POST',prefix+'/rollback/'+release.revision)
        : await api('POST',prefix+'/update',{force:false,allow_incompatible:false,accept_risk:false});
      const task=await waitUntil(async()=>{
        const result=await api('GET','/api/v1/plugins/tasks/'+job.id);
        return ['done','failed','cancelled'].includes(result.status) && result;
      },{label:'publish '+id});
      assert.equal(task.status,'done',id+' '+task.error);
      assert.equal(task.needs_restart,false);
    }
  }
  async function send(page,id,v2=false) {
    const gate=Promise.withResolvers();
    t.after(gate.resolve);
    let body;
    mock.enqueueScript(request=>{
      body=request.body;
      const preview=id===A?' [image:'+image.id+']':'';
      return {text:[start(id),' '+end(id)+preview],beforeChunk:n=>n===1 ? gate.promise : undefined};
    });
    await input(page).fill(prompt(id));
    await chat(page).locator('.composer-send-btn').click();
    await chat(page).getByTestId('agent-timeline').getByText(start(id),{exact:false}).first().waitFor();
    assert.equal(body.stream,true);
    assert.equal(body.store,v2 ? false : undefined);
    const message=JSON.stringify(body.messages.findLast(m=>m.role==='user'));
    assert.ok(message.includes(prompt(id)));
    assert.equal(message.includes('[V2] '+prompt(id)),v2);
    await input(page).fill(draft(id));
    const element=await input(page).elementHandle();
    return {finish:gate.resolve,element,id};
  }
  return {kit,seed,send,publish};
}

function observe(page) {
  page.setDefaultTimeout(20000);
  const leases=new Map(), renewed=new Set(), wires=[],sockets=[];
  const calls=new Set(), images=[];
  page.on('response',async r=>{
    const path=new URL(r.url()).pathname;
    if (path==='/api/v1/ui/leases' && r.ok()) {
      const value=await r.json().catch(()=>null);
      if (value) leases.set(value.plugin_id,value.lease_id);
    }
    if (path.endsWith('/renew') && r.ok()) renewed.add(path.split('/').at(-2));
    if (path.startsWith('/api/v1/p/') && r.ok()) {
      const headers=r.request().headers();
      if (headers['x-agistack-plugin-generation']) calls.add(headers['x-agistack-ui-lease']);
      if (path.startsWith('/api/v1/p/'+agent+'/attachments/')) {
        const params=new URL(r.url()).searchParams;
        if (params.has('__agistack_generation')) images.push(params.get('__agistack_lease'));
      }
    }
  });
  page.on('websocket',ws=>{
    if (new URL(ws.url()).pathname!=='/api/v1/ws') return;
    sockets.push(ws);
    ws.on('framereceived',({payload})=>wires.push(JSON.parse(String(payload))));
  });
  return {page,wires,sockets,leases,renewed,calls,images};
}

async function open(client,id,v2=false) {
  const {page,leases,calls}=client;
  await page.getByTestId('nav-view-'+agent+':chat').click();
  await sessionList(page).getByTestId('session-item-'+id).locator('.session-item-hit').click();
  await chat(page).locator('[data-session-id="'+id+'"]').waitFor();
  await assertGuestBoundary(input(page));
  await waitUntil(()=>[model,agent].every(p=>leases.has(p) && calls.has(leases.get(p))),
    {label:'authorized SDK calls from both page providers'});
  await layout(page,v2);
}

async function layout(page,v2) {
  const selector=guest(page,'agistack.llm-router','composer.model-selector').getByTestId('composer-model-selector');
  await selector.waitFor();
  await waitUntil(()=>selector.evaluate((el,weight)=>getComputedStyle(el).fontWeight===weight,v2?'700':'500'),
    {label:'published model selector font weight'});
  await waitUntil(()=>chat(page).locator('.chat-topbar-right').evaluate((el,reversed)=>{
    const [first,last]=[el.firstElementChild,el.lastElementChild].map(node=>node.getBoundingClientRect().x);
    return getComputedStyle(el).flexDirection===(reversed?'row-reverse':'row') && (reversed?first>last:first<last);
  },v2),{label:'published agent toolbar order'});
  await waitUntil(async()=>{
    const [actions,header]=await Promise.all([
      chat(page).locator('.chat-topbar-right > .session-action-btn').boundingBox(),
      page.locator('[data-chat-slot="header"]').boundingBox(),
    ]);
    return actions && header && actions.x+actions.width<=header.x;
  },{label:'the host notification area leaves the session menu accessible in both toolbar orders'});
}

async function continuous(client,turn,v2=false) {
  const {page,sockets,leases,renewed}=client;
  await waitUntil(()=>[agent,model].every(p=>renewed.has(leases.get(p))),{label:'same tickets renewed after publication'});
  assert.equal(sockets.length,1);
  assert.equal(sockets[0].isClosed(),false);
  assert.ok(await turn.element.evaluate(el=>el.isConnected));
  assert.equal(await input(page).inputValue(),draft(turn.id));
  await chat(page).locator('.composer-stop-btn').waitFor();
  await layout(page,v2);
  await chat(page).locator('.chat-topbar-right > .session-action-btn').click();
  const [response,download]=await Promise.all([
    page.waitForResponse(r=>r.url().includes('/export?format=md')),
    page.waitForEvent('download'),
    chat(page).getByTestId('export-md').click(),
  ]);
  assert.equal(download.suggestedFilename(),turn.id+'.md');
  assert.equal(await download.failure(),null);
  const route=new URL(response.url());
  assert.equal(route.searchParams.get('__agistack_lease'),leases.get(agent));
  assert.ok(route.searchParams.get('__agistack_generation'));
  assert.deepEqual([...route.searchParams.keys()],['format','__agistack_generation','__agistack_lease']);
  assert.equal(response.status(),200,'the original lease still serves exports');
}

async function verify(client,api,id,v2=false,cancelled=false) {
  const {page,wires}=client;
  const reason=cancelled?'aborted':'completed';
  const events=await waitUntil(async()=>{
    const rows=await api('GET',apiRoot+id+'/events');
    return getEventData(findEventsByType(rows,'turn_end').at(-1)).reason===reason && rows;
  },{label:id+' completed once with '+reason});
  const messages=findEventsByType(events,'user_message');
  assert.equal(messages.length,1);
  assert.equal(JSON.stringify(messages).includes('[V2] '+prompt(id)),v2);
  assert.equal(findEventsByType(events,'turn_end').length,1);
  assert.equal(new Set(events.map(row=>row.seq)).size,events.length);
  await waitUntil(()=>wires.some(row=>row.session_id===id && row.wire==='projection' &&
    row.snapshot.last_turn_end_reason===reason),{label:'final projection of '+id});
  const text=wires.filter(row=>row.wire==='stream_frame' && row.session_id===id && row.frame.frame==='text_delta')
    .map(row=>row.frame.text).join('');
  assert.equal(text.split(' [image:')[0],cancelled?start(id):start(id)+' '+end(id));
  if (!cancelled) await chat(page).getByTestId('agent-timeline').getByText(end(id),{exact:false}).first().waitFor();
  if (id===A) {
    await waitUntil(()=>chat(page).locator('.md-img-thumb img').first().evaluate(img=>img.complete && img.naturalWidth===1),
      {label:'the original leased attachment renders after the upgrade'});
    assert.ok(client.images.includes(client.leases.get(agent)));
  }
  assert.equal(await input(page).inputValue(),draft(id));
}

test('Chrome keeps both live providers through publish, rollback and independent cancellation',{timeout:600000},async t=>{
  const {kit,seed,send,publish}=await fixture(t);
  const {host,adminAuth,adminEmail,adminPassword}=await startCloudWithSuperadmin(t,{
    adminPassword:'Aa!'+randomSecret(),hostOpts:{env:kit.options.env,extraArgs:['--web-dist',web]},
  });
  await seed(host,adminAuth);
  const api=(method,path,json)=>host.json(method,path,{auth:adminAuth,json});
  const browser=await chromium.launch({headless:true,...(process.env.CHROME_BIN
    ? {executablePath:process.env.CHROME_BIN} : {channel:'chrome'})});
  try {
    const context=await browser.newContext({viewport:{width:1540,height:1000}});
    async function login(id,v2=false) {
      const page=await context.newPage();
      const client=observe(page);
      await page.goto(host.url);
      await page.getByTestId('host-login-email').fill(adminEmail);
      await page.getByTestId('host-login-password').fill(adminPassword);
      await page.getByTestId('host-login-submit').click();
      await open(client,id,v2);
      return client;
    }
    const a=await login(A);
    const first=await send(a.page,A);
    await publish(api);
    await continuous(a,first);
    await host.createSession({session_id:B,title:B},adminAuth);
    const b=await login(B,true);
    const second=await sendDuringHistoryLoad(b.page,B,()=>send(b.page,B,true));
    await publish(api,true);
    await continuous(b,second,true);
    await cancelLiveStream(b,B);
    await verify(b,api,B,true,true);
    second.finish();
    await continuous(a,first);
    first.finish();
    await verify(a,api,A);
    assert.equal(a.wires.some(frame=>frame.session_id===B),false);
    await host.createSession({session_id:C,title:C},adminAuth);
    const c=await login(C);
    const third=await send(c.page,C);
    third.finish();
    await verify(c,api,C);
  } finally {await browser.close();}
});

test('Electron keeps a live stream and takes the new controls on renderer reload',{timeout:600000},async t=>{
  const {kit,seed,send,publish}=await fixture(t);
  const host=await startHost(kit.options);
  try { await seed(host); }
  finally {await host.stop({keepDirs:true});}
  const {PATH,TMPDIR,LANG,DISPLAY,XAUTHORITY,SystemRoot}=process.env;
  const {workspaceDir,dataDir}=kit.options;
  const app=await _electron.launch({
    acceptDownloads:true,
    executablePath:createRequire(join(desktop,'package.json'))('electron'),
    args:[join(desktop,'dist/main.js'),'--user-data-dir='+join(kit.stage,'profile')],
    cwd:workspaceDir,
    env:{...kit.options.env,PATH,TMPDIR,LANG,DISPLAY,XAUTHORITY,SystemRoot,ZDOTDIR:kit.stage,
      AGISTACK_WORKSPACE:workspaceDir,AGISTACK_ALLOWED_WORKSPACE_ROOTS:workspaceDir,
      AGISTACK_DATA_DIR:dataDir,AGISTACK_HOST_BIN:assertBinaryExists('host'),
      AGISTACK_WEB_DIST:web,AGISTACK_MODELS_DEV_OFFLINE:'1'},
  });
  try {
    const page=await app.firstWindow();
    await chat(page).locator('.composer-textarea').waitFor();
    const api=(method,path,json)=>page.evaluate(async ({method,path,json})=>{
      const response=await fetch(path,{method,headers:{'Content-Type':'application/json'},body:JSON.stringify(json)});
      if (!response.ok) throw new Error(path+' '+response.status);
      return response.json();
    },{method,path,json});
    const client=observe(page);
    await page.reload();
    await open(client,A);
    const first=await send(page,A);
    await publish(api);
    await continuous(client,first);
    first.finish();
    await verify(client,api,A);
    await api('POST',apiRoot.slice(0,-1),{session_id:B,title:B});
    const next=observe(page);
    await page.reload();
    await open(next,B,true);
    const second=await send(page,B,true);
    await publish(api,true);
    await continuous(next,second,true);
    second.finish();
    await verify(next,api,B,true);
  } finally {await app.close();}
});
