// Real signed plugins and host, with a deterministic provider on a private loopback port.
import { chat, sessionList } from './lib/plugin_frames.mjs';
import assert from 'node:assert/strict';
import {existsSync,readFileSync,writeFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {join} from 'node:path';
import test from 'node:test';
import {REPO_ROOT,assertBinaryExists,randomSecret,waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {findEventsByType,findToolResults,getEventData,startCloudWithSuperadmin} from './lib/scenario_helpers.mjs';
import {allowLoopbackNetworkPolicy} from './lib/phase_mocks.mjs';
import {packageVersion,signedPackages} from './lib/signed_packages.mjs';

const {chromium,_electron}=createRequire(join(REPO_ROOT,'apps/web/package.json'))('playwright-core');
const desktop=join(REPO_ROOT,'apps/desktop');
const web=process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT,'apps/web/dist');
const agent='agistack.agent-runtime';
const root='/api/v1/p/'+agent;
const paused='supervision-replan', cancelled='supervision-stop';
const reassessed='supervision-reassess', ended='supervision-end';
const abandoned='supervision-discard-steering';
const prompt='Inspect the workspace and keep the original task in context.';
const guidance='Check the current state before writing marker-429.';
const liveGuidance='Keep marker-808 from live steering in the plan.';
const skipped=['unissued-one','unissued-two'];
const bash=(id,command)=>({id,name:'bash',arguments:{command}});
const eventsOf=(events,type)=>findEventsByType(events,type).map(getEventData);
const audit=(events,type)=>eventsOf(events,'plugin_custom')
  .filter(p=>p.plugin_id===agent && p.event_type===type).map(p=>p.payload);

async function seed(host,kit,mock,auth) {
  await kit.install(host,['llm-router','agent-runtime','tools-workspace'],auth);
  if (host.profile === 'cloud') await allowLoopbackNetworkPolicy(host, auth);
  await host.configureMockLlm(mock,{auth});
  await host.json('PUT',root+'/permissions',{auth,json:{preset:'workspace_write'}});
  for (let n=1;n<=7;n++) writeFileSync(join(host.workspaceDir,'note-'+n),'note '+n);
  for (const id of [paused,cancelled,reassessed,ended,abandoned]) await host.createSession({session_id:id,title:id},auth);
}

function scenario(mock,stop,cloud=false,pauseAt=Infinity) {
  const reviews=[], steps=[];
  const gate=Promise.withResolvers();
  mock.setDefaultTurn(async ({body})=>{
    if (body.tools?.some(tool=>tool.function?.name==='submit_supervisor_verdict')) {
      reviews.push(body);
      if (stop && reviews.length===2) await gate.promise;
      if (reviews.length===pauseAt) return {toolCalls:[{
        id:'assessment-'+pauseAt, name:'submit_supervisor_verdict',
        arguments:{health:'goal_drift',next:'escalate',rationale:'Check the current goal.'},
      }]};
      return {text:'No structured decision'};
    }
    steps.push(body);
    const n=steps.length;
    if (n<=7) return {toolCalls:[{id:'read-'+n,name:'read',arguments:{path:'note-'+n}}]};
    if (n===8) return {toolCalls:skipped.map(id=>bash(id,'printf forbidden >> '+id))};
    if (n===9 && Number.isFinite(pauseAt)) return {text:'Replanned with guidance.'};
    if (n===9) return {toolCalls:[bash('fresh-write','printf once >> approved-marker')]};
    // Cloud requires Docker for shell commands. Exercise a real denial there
    // and perform a single permitted, independently observable file write.
    if (cloud && n===10) return {toolCalls:[{id:'allowed-write',name:'write',
      arguments:{path:'permitted-marker',content:'once'}}]};
    return {text:'Final marker recorded.'};
  });
  return {reviews,steps,release:gate.resolve};
}

async function open(page,id) {
  await page.getByTestId('nav-view-'+agent+':chat').click();
  await sessionList(page).getByTestId('session-item-'+id).locator('.session-item-hit').click();
  await chat(page).locator('[data-session-id="'+id+'"]').waitFor();
}

async function run(page,mock,get,workspace,kit,t,login) {
  const {plugins}=await get('/api/v1/plugins');
  for (const name of ['llm-router','agent-runtime','tools-workspace']) {
    const id='agistack.'+name;
    const active=plugins.find(entry=>entry.id===id);
    assert.equal(active?.state,'active',id);
    assert.equal(active.version,packageVersion(kit.pack(name)),id);
    t.diagnostic(id+'@'+active.version);
  }
  assert.equal((await get(root+'/permissions')).preset,'workspace_write');
  const send=async (id,retrying=true)=>{
    await open(page,id);
    await chat(page).locator('.composer-textarea').fill(prompt);
    await chat(page).locator('.composer-send-btn').click();
    if (!retrying) return;
    await chat(page).getByTestId('supervision-progress').waitFor();
    await chat(page).locator('.composer-stop-btn').waitFor();
  };
  const events=id=>get(root+'/sessions/'+id+'/events');
  const operation=(id,op)=>get(root+'/operations/'+encodeURIComponent(op)+'?session_id='+id);
  const checkSkipped=rows=>{
    for (const id of skipped) {
      assert.equal(audit(rows,'tool.dispatch.v1').some(x=>x.call_id===id),false);
      assert.equal(existsSync(join(workspace,id)),false);
      assert.equal(findToolResults(rows,id).length,1);
      assert.equal(findToolResults(rows,id)[0].error.code,'TOOL_BATCH_SKIPPED');
    }
  };

  const stop=scenario(mock,true);
  try {
    await send(cancelled);
    await waitUntil(()=>stop.reviews.length===2,{label:'second review in flight'});
    await chat(page).locator('.composer-textarea').fill(liveGuidance);
    await chat(page).locator('.composer-textarea').press('Enter');
    const queued=chat(page).locator('[data-testid^="pending-steer-"]').filter({hasText:liveGuidance});
    await queued.waitFor();
    const queuedId=(await queued.getAttribute('data-testid')).slice('pending-steer-'.length);
    await waitUntil(async()=> (await operation(cancelled,queuedId)).status==='completed',
      {label:'queued steering before stopping the review'});
    await chat(page).locator('.composer-stop-btn').click();
    await waitUntil(async()=>eventsOf(await events(cancelled),'turn_end').at(-1)?.reason==='aborted',
      {label:'stop bound to the live turn'});
    const rows=await events(cancelled);
    assert.equal(audit(rows,'supervisor.review.v1').at(-1).decision,'cancelled');
    assert.deepEqual(audit(rows,'supervisor.steering_discarded.v1').map(x=>x.message),['op-'+queuedId]);
    await queued.waitFor({state:'hidden'});
    assert.equal(stop.steps.length,8);
    assert.equal(stop.reviews.length,2);
    checkSkipped(rows);
  } finally {stop.release();}

  const cloud=Boolean(login);
  const {steps,reviews}=scenario(mock,false,cloud);
  await send(paused);
  await chat(page).locator('.composer-textarea').fill(liveGuidance);
  await chat(page).locator('.composer-textarea').press('Enter');
  const pending=chat(page).locator('[data-testid^="pending-steer-"]').filter({hasText:liveGuidance});
  await pending.waitFor();
  const steer=(await pending.getAttribute('data-testid')).slice('pending-steer-'.length);
  await waitUntil(async()=> (await operation(paused,steer)).status==='completed',
    {label:'accepted live guidance'});
  const panel=chat(page).getByTestId('supervision-panel');
  const skip=panel.getByRole('button',{name:/Skip this review and replan|跳过本次监督并重新规划/});
  await skip.waitFor({timeout:140000});
  assert.equal(steps.length,8);
  assert.equal(reviews.length,6);
  const before=await events(paused);
  checkSkipped(before);
  assert.equal(audit(before,'supervisor.attempt.v1').length,6);
  const verdict=audit(before,'supervisor.review.v1').at(-1);
  assert.equal(verdict.decision,'unavailable');
  assert.equal(verdict.exhausted,true);
  const parent=audit(before,'operation.bound.v1').at(-1).message.slice(3);
  const initial=await operation(paused,parent);
  assert.equal(initial.status,'awaiting_user');
  assert.ok(initial.failure.actions.includes('skip_once'));
  assert.deepEqual(await get(root+'/sessions/'+paused+'/approvals'),[]);

  await open(page,cancelled);
  await panel.waitFor({state:'hidden'});
  await page.reload();
  if (login) await login();
  await open(page,paused);
  await skip.waitFor();
  for (const id of skipped) {
    await chat(page).getByTestId('timeline-tool-'+id).getByText(/Not run|未执行/).waitFor();
  }
  assert.equal(await chat(page).getByTestId('hitl-fallback-banner').count(),0);
  const posts=[];
  page.on('request',req=>{
    const url=new URL(req.url());
    if (req.method()==='POST' && url.pathname===root+'/operations/'+parent+'/review' &&
        url.searchParams.get('action')==='supervision') posts.push(req.postDataJSON());
  });
  await panel.getByRole('textbox').fill(guidance);
  await skip.press('Enter');
  const approval=chat(page).getByTestId('approval-card-fresh-write');
  await approval.waitFor();
  const waiting=sessionList(page).getByTestId('session-item-'+paused)
    .locator('[data-session-status="awaiting_approval"]');
  await waiting.waitFor();
  assert.equal(posts.length,1);
  assert.equal(posts[0].action,'skip_once');
  assert.equal(posts[0].guidance,guidance);
  assert.equal(posts[0].expected_revision,initial.revision);
  assert.equal(existsSync(join(workspace,'approved-marker')),false);
  assert.equal(steps.length,9);
  assert.ok(JSON.stringify(steps[8].messages).includes(guidance));
  assert.ok(JSON.stringify(steps[8].messages).includes(prompt));
  assert.ok(JSON.stringify(steps[8].messages).includes(liveGuidance),'guidance from the review must survive reload');
  await approval.getByRole('button',{name:cloud ? /Deny|拒绝/ : /Approve Once|本次允许/}).click();
  await chat(page).getByText('Final marker recorded.',{exact:false}).first().waitFor();
  await waitUntil(async()=>eventsOf(await events(paused),'turn_end').at(-1)?.reason==='completed',
    {label:'approval continuation completed'});
  await waiting.waitFor({state:'hidden'});
  const after=await events(paused);
  assert.deepEqual(audit(after,'supervisor.intervention.v1').map(x=>x.action),['skip_once']);
  assert.equal(eventsOf(after,'user_message').filter(x=>x.message_id==='op-'+steer).length,1);
  checkSkipped(after);
  if (cloud) {
    assert.equal(existsSync(join(workspace,'approved-marker')),false);
    assert.equal(findToolResults(after,'fresh-write')[0].is_error,true);
    assert.equal(audit(after,'tool.dispatch.v1').filter(x=>x.call_id==='allowed-write').length,1);
    const [write]=findToolResults(after,'allowed-write');
    assert.equal(write.is_error,false);
    assert.equal(readFileSync(join(workspace,'permitted-marker'),'utf8'),'once');
  } else {
    assert.equal(audit(after,'tool.dispatch.v1').filter(x=>x.call_id==='fresh-write').length,1);
    assert.equal(readFileSync(join(workspace,'approved-marker'),'utf8'),'once');
  }
  assert.equal(reviews.length,6);
  assert.equal(posts.length,1);
  const settled=await operation(paused,parent);
  assert.ok(settled.successor_id);
  assert.ok(!settled.failure.actions.includes('skip_once'));
  const successor=await operation(paused,settled.successor_id);
  assert.equal(successor.request_id,posts[0].request_id);
  assert.equal(successor.session_id,paused);

  // Reassessment starts a new review, not a new generation. A real escalation
  // must disallow skip and let the owner guide the existing task instead.
  const again=scenario(mock,false,cloud,7);
  await send(reassessed);
  const retry=panel.getByRole('button',{name:/Reassess|重新评估/});
  await retry.waitFor({timeout:140000});
  assert.equal(again.reviews.length,6);
  await retry.click();
  const guide=panel.getByRole('button',{name:/Send guidance and replan|提交指导并重新规划/});
  await guide.waitFor();
  assert.equal(await guide.isDisabled(),true);
  assert.equal(await skip.count(),0);
  assert.equal(again.reviews.length,7);
  assert.equal(again.steps.length,8);
  await panel.getByRole('textbox').fill(guidance);
  await guide.click();
  await waitUntil(async()=>eventsOf(await events(reassessed),'turn_end').at(-1)?.reason==='completed',
    {label:'reassessment and explicit guidance'});
  const guided=await events(reassessed);
  assert.deepEqual(audit(guided,'supervisor.review.v1').map(x=>x.decision),['unavailable','paused']);
  assert.deepEqual(audit(guided,'supervisor.intervention.v1').map(x=>x.action),['reassess','guide']);
  assert.equal(again.steps.length,9);
  assert.ok(JSON.stringify(again.steps[8].messages).includes(guidance));
  assert.ok(JSON.stringify(again.steps[8].messages).includes(prompt));
  checkSkipped(guided);

  const end=scenario(mock,false,cloud,1);
  await send(ended,false);
  const terminate=panel.getByRole('button',{name:/End task|结束任务/});
  await terminate.waitFor();
  const origin=audit(await events(ended),'operation.bound.v1').at(-1).message.slice(3);
  const [ending]=await Promise.all([
    page.waitForResponse(res=>res.request().method()==='POST' && new URL(res.url()).pathname===root+'/operations/'+origin+'/review'),
    terminate.click(),
  ]);
  assert.equal(ending.request().postDataJSON().action,'end_task');
  assert.equal(ending.status(),200);
  const confirmation=await ending.json();
  assert.equal(confirmation.session_id,ended);
  assert.equal(confirmation.status,'cancelled');
  await waitUntil(async()=>{
    const prior=await operation(ended,origin);
    return prior.successor_id===confirmation.operation_id && (await operation(ended,prior.successor_id)).status==='cancelled';
  },{label:'end original task once'});
  const terminal=chat(page).getByText(/^(Task ended|任务已结束)$/);
  await terminal.waitFor();
  await page.reload();
  if (login) await login();
  await open(page,ended);
  await terminal.waitFor();
  await chat(page).locator('.composer-textarea').waitFor();
  assert.equal(await panel.count(),0);
  assert.equal(end.reviews.length,1);
  assert.equal(end.steps.length,8);
  checkSkipped(await events(ended));

  const old=scenario(mock,true,cloud,2);
  let oldSteer;
  try {
    await send(abandoned);
    await waitUntil(()=>old.reviews.length===2,{label:'hold review before ending'});
    await chat(page).locator('.composer-textarea').fill(liveGuidance);
    await chat(page).locator('.composer-textarea').press('Enter');
    await pending.waitFor();
    oldSteer=(await pending.getAttribute('data-testid')).slice('pending-steer-'.length);
    await waitUntil(async()=> (await operation(abandoned,oldSteer)).status==='completed',
      {label:'guidance accepted before ending'});
  } finally { old.release(); }
  await terminate.click();
  await terminal.waitFor();
  await chat(page).getByText(liveGuidance).waitFor({state:'hidden'});
  await page.reload();
  if (login) await login();
  await open(page,abandoned);
  await terminal.waitFor();
  const fresh='Summarize the workspace. This is a new independent task.';
  await chat(page).locator('.composer-textarea').fill(fresh);
  await chat(page).locator('.composer-send-btn').click();
  await waitUntil(async()=>eventsOf(await events(abandoned),'turn_end').at(-1)?.reason==='completed',
    {label:'new task after ending with queued guidance'});
  const independent=await events(abandoned);
  assert.equal(old.steps.length,9);
  assert.ok(JSON.stringify(old.steps[8].messages).includes(fresh));
  assert.ok(!JSON.stringify(old.steps[8].messages).includes(liveGuidance));
  assert.equal(eventsOf(independent,'user_message').filter(x=>x.message_id==='op-'+oldSteer).length,0);
  assert.deepEqual(audit(independent,'supervisor.steering_discarded.v1').map(x=>x.message),['op-'+oldSteer]);
  await chat(page).getByText(liveGuidance).waitFor({state:'hidden'});
  checkSkipped(independent);
}

test('Chrome stops supervision and replans once without bypassing approval',{timeout:600000},async t=>{
  const kit=signedPackages();
  const mock=await startMockLlm();
  const {host,adminAuth,adminEmail,adminPassword}=await startCloudWithSuperadmin(t,{
    adminPassword:'Aa!'+randomSecret(),hostOpts:{env:kit.options.env,extraArgs:['--web-dist',web]},
  });
  t.after(kit.cleanup);
  t.after(()=>mock.close());
  await seed(host,kit,mock,adminAuth);
  const browser=await chromium.launch({headless:true,...(process.env.CHROME_BIN
    ? {executablePath:process.env.CHROME_BIN} : {channel:'chrome'})});
  try {
    const page=await browser.newPage({viewport:{width:1440,height:960}});
    await page.goto(host.url);
    // The web shell keeps the authentication token in memory only.
    const login=async()=>{
      await page.getByTestId('host-login-email').fill(adminEmail);
      await page.getByTestId('host-login-password').fill(adminPassword);
      await page.getByTestId('host-login-submit').click();
    };
    await login();
    await run(page,mock,path=>host.json('GET',path,{auth:adminAuth}),host.workspaceDir,kit,t,login);
  } finally {await browser.close();}
});

test('Electron stops supervision and replans once without bypassing approval',{timeout:600000},async t=>{
  const kit=signedPackages();
  t.after(kit.cleanup);
  const mock=await startMockLlm();
  t.after(()=>mock.close());
  const host=await startHost(kit.options);
  try {await seed(host,kit,mock);}
  finally {await host.stop({keepDirs:true});}
  const {PATH,TMPDIR,LANG,DISPLAY,XAUTHORITY,SystemRoot}=process.env;
  const {workspaceDir,dataDir}=kit.options;
  const app=await _electron.launch({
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
    const get=path=>page.evaluate(async url=>{
      const response=await fetch(url);
      if (!response.ok) throw new Error(url+' '+response.status);
      return response.json();
    },path);
    // Runtime permission overrides do not survive the restart into Electron.
    await page.evaluate(async path=>{
      const response=await fetch(path,{method:'PUT',headers:{'Content-Type':'application/json'},
        body:JSON.stringify({preset:'workspace_write'})});
      if (!response.ok) throw new Error(path+' '+response.status);
    },root+'/permissions');
    await run(page,mock,get,workspaceDir,kit,t);
  } finally {await app.close();}
});
