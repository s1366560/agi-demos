// Exercise two signed plan packages, the unmodified chat and a loopback model.
// The transcript, layout and actual SDK request headers are independent checks.
import { chat, sessionList, visibleInShell } from './lib/plugin_frames.mjs';
import assert from 'node:assert/strict';
import {copyFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {join} from 'node:path';
import test from 'node:test';
import {REPO_ROOT,assertBinaryExists,randomSecret,waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {newPrompt,planPackages} from './lib/plan_upgrade.mjs';
import {findEventsByType,findToolResults,installLocalPluginAndWait,startCloudWithSuperadmin} from './lib/scenario_helpers.mjs';
import {allowLoopbackNetworkPolicy} from './lib/phase_mocks.mjs';
import {signedPackages} from './lib/signed_packages.mjs';

const {chromium,_electron}=createRequire(join(REPO_ROOT,'apps/web/package.json'))('playwright-core');
const web=process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT,'apps/web/dist');
const desktop=join(REPO_ROOT,'apps/desktop');
const lifecycle='/api/v1/plugins/agistack.plan-todo';
const agent='/api/v1/p/agistack.agent-runtime/sessions/';
const plans='/api/v1/p/agistack.plan-todo/sessions/';
const oldPrompt='Plan approved. Proceed with executing the plan';
const A='plan-ui-a', B='plan-ui-b', C='plan-ui-c';
const continuation={[A]:'Original behavior',[B]:'New behavior',[C]:'Rolled back behavior'};
const title=(id,version)=>id+' revision '+version;

async function fixture(t) {
  const kit=signedPackages();
  t.after(kit.cleanup);
  const mock=await startMockLlm();
  t.after(()=>mock.close());
  const {v1,v2}=await planPackages(kit);
  const feed=join(kit.stage,'plan.agipkg');
  copyFileSync(v1,feed);
  async function seed(host,auth) {
    await kit.install(host,['llm-router','agent-runtime','rightbar'],auth);
    const task=await installLocalPluginAndWait(host,feed,{auth,acceptRisk:false});
    assert.equal(task.status,'done',task.error);
    if (host.profile === 'cloud') await allowLoopbackNetworkPolicy(host, auth);
    await host.configureMockLlm(mock,{auth});
    for (const session_id of [C,B,A]) await host.createSession({session_id,title:session_id},auth);
  }
  async function publish(api,rollback=false) {
    if (!rollback) copyFileSync(v2,feed);
    const release=await api('GET',lifecycle+'/release');
    const job=rollback ? await api('POST',lifecycle+'/rollback/'+release.revision)
      : await api('POST',lifecycle+'/update',{force:false,allow_incompatible:false,accept_risk:false});
    const task=await waitUntil(async()=>{
      const row=await api('GET','/api/v1/plugins/tasks/'+job.id);
      return ['done','failed','cancelled'].includes(row.status) && row;
    },{label:'publish signed plan package'});
    assert.equal(task.status,'done',task.error);
    assert.equal(task.needs_restart,false);
  }
  async function submit(api,id,count=1) {
    const message=message=>api('POST',agent+id+'/messages',{message});
    mock.enqueueTurns([{toolCalls:[{id:'task',name:'todo_write',arguments:{
      items:[{id:'1',content:'Review task '+id,status:'in_progress'}],
    }}]},{text:'Tasks recorded'}]);
    await message('Record tasks for '+id);
    assert.equal((await api('GET',plans+id+'/todos'))[0]?.content,'Review task '+id);
    await api('PUT',plans+id+'/mode',{mode:'plan'});
    for(let n=1;n<=count;n++){
      mock.enqueueTurns([{toolCalls:[{id:'plan-'+n,name:'submit_plan',arguments:{
        title:title(id,n),content_markdown:'Confirm requirements '+id,
      }}]},{text:'Ready to review'}]);
      await message('Prepare revision '+n);
    }
    const events=await api('GET',agent+id+'/events');
    assert.equal(findToolResults(events,'plan-'+count)[0]?.is_error,false);
    const pending=await api('GET',plans+id+'/plan');
    assert.equal(pending.version,count);
    assert.equal(pending.status,'pending_approval');
    assert.equal((await api('GET',plans+id+'/mode')).mode,'plan');
  }
  async function verify(api,id,expected) {
    await waitUntil(async () => {
      const saved=await api('GET',plans+id+'/plan');
      const events=await api('GET',agent+id+'/events');
      const resumed=findEventsByType(events,'user_message').map(item=>JSON.stringify(item))
        .filter(item=>item.includes('Proceed with executing the plan'));
      if (!resumed.length || saved.receipt?.status !== 'dispatched') return false;
      assert.equal(resumed.length,1);
      assert.ok(resumed[0].includes(expected));
      assert.ok(resumed[0].includes('op-'+saved.receipt.operation_id));
      return true;
    },{label:'exactly one matching continuation for '+id});
  }
  return {kit,mock,seed,publish,submit,verify};
}

async function select(page,id) {
  page.setDefaultTimeout(20000);
  await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
  await sessionList(page).getByTestId('session-item-'+id).locator('.session-item-hit').click();
  await chat(page).locator('[data-session-id="'+id+'"]').first().waitFor();
}

const surface=(root,role)=>root.frameLocator('iframe[data-plugin-frame="agistack.plan-todo"][data-plan-role="'+role+'"]');

async function review(page,api,id,revision=1) {
  await select(page,id);
  // Review replaces the mode picker and composer while approval is pending.
  // Verify both the selected session's mode and its interactive approval gate.
  const gate=chat(page).getByTestId('hitl-takeover-gate');
  await gate.waitFor();
  const card=surface(page,'review').getByTestId('plan-review-card').filter({hasText:title(id,revision)});
  await card.waitFor();
  assert.equal((await api('GET',plans+id+'/mode')).mode,'plan');
  assert.equal(await page.locator('iframe[data-plan-role="mode"]').count(),0);
  assert.equal(await chat(page).locator('.composer-textarea').count(),0);
  assert.equal(await chat(page).getByTestId('composer-plus-btn').count(),0);
  const actions=card.locator('.hitl-actions');
  assert.equal(await actions.evaluate(el=>getComputedStyle(el).flexDirection),id===B?'column':'row');
  await waitUntil(()=>actions.evaluate((el,column)=>{
    const field=el.querySelector('input').getBoundingClientRect();
    const button=el.querySelector('[data-testid="plan-approve"]').getBoundingClientRect();
    return field.width>0 && button.width>0 && (column ? button.y>=field.bottom-1 : button.x>=field.right-1);
  },id===B),{label:'approval buttons follow the published layout for '+id});
  const todos=surface(page,'todos').getByTestId('todo-checklist');
  const header=todos.locator('button').first();
  if (await header.getAttribute('aria-expanded')==='false') await header.click();
  await todos.getByText('Review task '+id).waitFor();
  return card;
}

async function sidebar(page,card,id) {
  await card.getByRole('button').last().click();
  const tab=surface(page,'tab').getByTestId('rightbar-plan-tab');
  await tab.getByText('Review task '+id).waitFor();
  await tab.getByText('Confirm requirements '+id).waitFor();
  await chat(page).getByTestId('toggle-rightbar-btn').click();
}

async function approve(page,id,card) {
  const response=page.waitForResponse(r=>r.url().endsWith(plans+id+'/plan/approve') && r.request().method()==='POST');
  await card.getByTestId('plan-approve').click();
  const res=await response;
  const headers=res.request().headers();
  assert.ok(headers['x-agistack-plugin-generation']);
  assert.ok(headers['x-agistack-ui-lease']);
  assert.equal(res.status(),200);
  const {receipt}=await res.json();
  assert.ok(receipt.operation_id);
  await card.waitFor({state:'detached'});
  await surface(page,'todos').locator('[data-testid="plan-dispatch"][data-status="dispatched"]').first().waitFor();
  // Dispatch precedes the continuation turn. The composer can still be
  // replaced while that turn starts, so wait for the visible result first.
  await chat(page).getByTestId('agent-timeline').getByText(continuation[id],{exact:false}).first().waitFor();
  await chat(page).locator('.composer-send-btn').waitFor();
  const plus=chat(page).getByTestId('composer-plus-btn');
  await visibleInShell(page,plus,'agent');
  await plus.click();
  const menu=chat(page).getByTestId('plus-command-popover');
  await menu.waitFor();
  await waitUntil(()=>surface(page,'mode').locator('.mode-toggle button').evaluateAll(buttons=>
    buttons.length===2 && buttons[0].getAttribute('aria-pressed')==='true'
      && buttons[1].getAttribute('aria-pressed')==='false'
  ),{label:'execution mode confirmed after approval for '+id});
  await page.keyboard.press('Escape');
  await menu.waitFor({state:'detached'});
  return receipt.operation_id;
}

test('Chrome keeps two signed plan versions in separate sessions, restores and rolls back', {timeout:540000},async t=>{
  const {kit,mock,seed,submit,publish,verify}=await fixture(t);
  const {host,adminAuth,adminEmail,adminPassword}=await startCloudWithSuperadmin(t,{
    adminPassword:'Aa!'+randomSecret(),hostOpts:{env:kit.options.env,extraArgs:['--web-dist',web]},
  });
  const api=(method,path,json)=>host.json(method,path,{auth:adminAuth,json});
  await seed(host,adminAuth);
  await submit(api,A,7);
  const browser=await chromium.launch({headless:true,...(process.env.CHROME_BIN
    ? {executablePath:process.env.CHROME_BIN} : {channel:'chrome'})});
  try {
    const context=await browser.newContext({viewport:{width:1540,height:1000}});
    const a=await context.newPage(), b=await context.newPage();
    async function login(page) {
      await page.goto(host.url);
      await page.getByTestId('host-login-email').fill(adminEmail);
      await page.getByTestId('host-login-password').fill(adminPassword);
      await page.getByTestId('host-login-submit').click();
    }
    await login(a);
    const first=await review(a,api,A,7);
    await sidebar(a,first,A);
    await first.getByRole('textbox').fill('retained draft');
    await publish(api);
    await submit(api,B);
    await login(b);
    const second=await review(b,api,B);
    await sidebar(b,second,B);
    assert.equal(await first.getByRole('textbox').inputValue(),'retained draft');
    await publish(api,true);
    await submit(api,C);
    await login(b);
    const restored=await review(b,api,B);
    mock.enqueueTurn({text:continuation[B]});
    await approve(b,B,restored);
    await verify(api,B,newPrompt);
    await review(b,api,C);
    const duplicate=await review(b,api,A,7);
    await duplicate.getByRole('textbox').fill('retained draft');
    // Hold both HTTP requests until both users have clicked. A fast SSE
    // delivery must not turn this into two sequential clicks on one page.
    let unlock;
    const barrier=new Promise(resolve=>{unlock=resolve;});
    let waiting=0;
    for(const page of [a,b]) await page.route('**'+plans+A+'/plan/approve',async route=>{
      if (++waiting===2) unlock();
      await barrier;
      await route.continue();
    },{times:1});
    mock.enqueueTurn({text:continuation[A]});
    const [x,y]=await Promise.all([approve(a,A,first),approve(b,A,duplicate)]);
    assert.equal(x,y);
    await verify(api,A,oldPrompt);
    const last=await review(a,api,C);
    mock.enqueueTurn({text:continuation[C]});
    await approve(a,C,last);
    await verify(api,C,oldPrompt);
  } finally {await browser.close();}
});

test('Electron restores two signed plan sessions after a full process restart', {timeout:480000},async t=>{
  const {kit,mock,seed,submit,publish,verify}=await fixture(t);
  const host=await startHost(kit.options);
  try {
    await seed(host);
    await submit((method,path,json)=>host.json(method,path,{json}),A);
  } finally {await host.stop({keepDirs:true});}
  const {PATH,TMPDIR,LANG,DISPLAY,XAUTHORITY,SystemRoot}=process.env;
  const {workspaceDir,dataDir}=kit.options;
  const launch=()=>_electron.launch({
    executablePath:createRequire(join(desktop,'package.json'))('electron'),
    args:[join(desktop,'dist/main.js'),'--user-data-dir='+join(kit.stage,'profile')],
    cwd:workspaceDir,
    env:{...kit.options.env,PATH,TMPDIR,LANG,DISPLAY,XAUTHORITY,SystemRoot,ZDOTDIR:kit.stage,
      AGISTACK_WORKSPACE:workspaceDir,AGISTACK_ALLOWED_WORKSPACE_ROOTS:workspaceDir,
      AGISTACK_DATA_DIR:dataDir,AGISTACK_HOST_BIN:assertBinaryExists('host'),
      AGISTACK_WEB_DIST:web,AGISTACK_MODELS_DEV_OFFLINE:'1'},
  });
  const http=page=>(method,path,json)=>page.evaluate(async ({method,path,json})=>{
    const response=await fetch(path,{method,headers:{'Content-Type':'application/json'},body:JSON.stringify(json)});
    if (!response.ok) throw new Error(path+' '+response.status);
    return response.json();
  },{method,path,json});
  const app=await launch();
  try {
    const page=await app.firstWindow();
    const api=http(page);
    const old=await review(page,api,A);
    await old.getByRole('textbox').fill('preserved');
    await publish(api);
    await submit(api,B);
    assert.equal(await old.getByRole('textbox').inputValue(),'preserved');
    await review(page,api,B);
  } finally {await app.close();}
  const again=await launch();
  try {
    const page=await again.firstWindow();
    const api=http(page);
    mock.enqueueTurn({text:continuation[B]});
    await approve(page,B,await review(page,api,B));
    await verify(api,B,newPrompt);
    mock.enqueueTurn({text:continuation[A]});
    await approve(page,A,await review(page,api,A));
    await verify(api,A,oldPrompt);
  } finally {await again.close();}
});
