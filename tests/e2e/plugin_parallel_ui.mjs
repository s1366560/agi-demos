import { layoutFrame, chat, sessionList } from './lib/plugin_frames.mjs';
// A real rightbar layout and two signed contributions run in the same document.
import assert from 'node:assert/strict';
import { copyFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { floatingLayout } from './lib/parallel_layout.mjs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import test from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { REPO_ROOT, assertBinaryExists, randomSecret, waitUntil } from './lib/env.mjs';
import { startHost } from './lib/host_process.mjs';
import { installLocalPluginAndWait, startCloudWithSuperadmin } from './lib/scenario_helpers.mjs';
import { assertGuestBoundary, guest, guestSelector } from './lib/plugin_frames.mjs';
import { signedPackages } from './lib/signed_packages.mjs';

const { chromium, _electron } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');
const desktop = join(REPO_ROOT,'apps/desktop');
const webDist = process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT,'apps/web/dist');
const id = 'example.parallel-notes';
const root = '/api/v1/plugins/' + id;
const primary = 'panel-primary';
const secondary = 'panel-secondary';

function pack(kit, version) {
  const src = join(kit.stage,'notes-' + version);
  mkdirSync(join(src,'ui/src'), {recursive:true});
  mkdirSync(join(src,'locale'));
  for (const locale of ['en','zh-CN']) {
    writeFileSync(join(src,'locale',locale+'.json'),JSON.stringify({
      meta: {title:'Notes', description:'Panel binding'}, ui:{},
    }));
  }
  writeFileSync(join(src,'agistack-plugin.toml'),`
schema_version = "2.1"
id = "${id}"
name = "Notes"
version = "1.0.${version}"
[runtime]
kind = "declarative"
parallel = true
[permissions]
required = ["ui:client_module", "ui:slot:rightbar.tab.body", "ui:slot:rightbar.tab.title"]
[assets]
ui_dir = "ui"
[ui]
isolation = "sandbox"
[[ui.slots]]
slot = "rightbar.tab.body"
id = "notes"
title = "Notes ${version}"
scope = "session"
renderer = "client_module"
entry = "ui/client.mjs"
export_name = "Notes"
tab = { locations = ["right", "float"], multiple = true, keep_mounted = true }
[[ui.slots]]
slot = "rightbar.tab.title"
id = "notes"
title = "Notes"
scope = "session"
renderer = "client_module"
entry = "ui/client.mjs"
export_name = "Title"
`);
  writeFileSync(join(src,'ui/src/panel.css'),'.shared-note { letter-spacing: '+version+'.125px; }');
  writeFileSync(join(src,'ui/src/late.ts'),
    "if(document.documentElement.hasAttribute('data-reject-import')) throw Error('test import failure');"+
    'export const format = (s: string) => '+(version === 1
    ? 's.toUpperCase()' : 'Array.from(s).reverse().join("")'));
  writeFileSync(join(src,'ui/src/index.tsx'),`
    import { createContext, useContext, useState } from 'react';
    import { createPortal } from 'react-dom';
    import { usePluginSdk } from '@agistack/plugin-ui-sdk';
    import './panel.css';
    const Step = createContext(0);
    export const agistackUi = {
      sdkVersion: 1,
      translations: {en:{apply:'Apply ${version}'}},
      provider: ({children}: React.PropsWithChildren) => <Step.Provider value={${version}}>{children}</Step.Provider>,
    };
    export function Title() { return <span>Notes ${version}</span>; }
    export function Notes({portalTarget}: {portalTarget:HTMLElement}) {
      const sdk = usePluginSdk();
      const step = useContext(Step);
      const [draft,setDraft] = useState('');
      const [n,set] = useState(0);
      const [out,result] = useState('');
      async function lazy() {
        try { result((await import('./late')).format(draft)); }
        catch { result('Chunk unavailable'); }
      }
      return <div className="shared-note" data-testid="notes-${version}" data-lease={sdk.execution!.id}
          data-generation={sdk.execution!.generation} style={{display:'grid', padding:12}}>
        <input aria-label="Draft" value={draft} onChange={e => setDraft(e.target.value)}
          onKeyDown={e => { if (e.key === 'Enter') set(n + step); }} />
        <button onClick={lazy}>{sdk.ui.translate('apply')}</button>
        <output>{n}</output>
        {createPortal(<span data-testid="preview-${version}">{out}</span>,portalTarget)}
      </div>;
    }
  `);
  return kit.pack(id,src);
}

const layoutRoot = '/api/v1/plugins/agistack.rightbar';
const options = {force:false,allow_incompatible:false,accept_risk:false};

async function finish(api,job) {
  return waitUntil(async () => {
    const item = await api('GET','/api/v1/plugins/tasks/'+job.id);
    return ['done','failed','cancelled'].includes(item.status) && item;
  },{label:'parallel publication'});
}

async function rollback(api,plugin) {
  const previous = await api('GET',plugin+'/release');
  const job = await api('POST',plugin+'/rollback/'+previous.revision);
  const task = await finish(api,job);
  assert.equal(task.status,'done',task.error);
  assert.equal((await api('GET',plugin+'/release')).artifact,previous.previous_artifact);
}

function fixtures(t) {
  const kit = signedPackages();
  t.after(kit.cleanup);
  const versions = [1,2,3].map(v=>pack(kit,v));
  const layoutUpdate = floatingLayout(kit);
  const feed = join(kit.stage,'notes.agipkg');
  const layout = join(kit.stage,'layout.agipkg');
  copyFileSync(kit.pack('rightbar'),layout);
  copyFileSync(versions[0],feed);
  async function seed(host,auth) {
    await kit.install(host,['llm-router','agent-runtime'],auth);
    const installed = await installLocalPluginAndWait(host,layout,{auth,acceptRisk:false});
    assert.equal(installed.status,'done',installed.error);
    const task = await installLocalPluginAndWait(host,feed,{auth,acceptRisk:false});
    assert.equal(task.status,'done',task.error);
    for (const session_id of [secondary,primary]) await host.createSession({session_id,title:session_id},auth);
  }
  async function update(api,version) {
    copyFileSync(versions[version-1],feed);
    const task = await finish(api,await api('POST',root+'/update',options));
    if (version===3) {
      assert.equal(task.status,'failed');
      assert.match(JSON.stringify(task),/parallel_slots_busy|two active|still in use|two versions/i);
    } else assert.equal(task.status,'done',task.error);
  }
  async function publishLayout(api) {
    copyFileSync(layoutUpdate,layout);
    const task = await finish(api,await api('POST',layoutRoot+'/update',options));
    assert.equal(task.status,'done',task.error);
  }
  return {kit,seed,update,publishLayout};
}

async function select(page,sid) {
  page.setDefaultTimeout(16000);
  await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
  await sessionList(page).getByTestId('session-item-'+sid).locator('.session-item-hit').click();
  await chat(page).locator('[data-session-id="'+sid+'"]').first().waitFor();
}
const bodySelector = v => guestSelector(id,'rightbar.tab.body','1.0.'+v);
const inPanel = (page,v) => page.frameLocator(bodySelector(v));
const body = (page,v) => inPanel(page,v).getByTestId('notes-'+v);
const preview = (page,v) => inPanel(page,v).getByTestId('preview-'+v);
const draft = (page,v) => body(page,v).getByRole('textbox');
async function open(page,v) {
  const sidebar = layoutFrame(page).getByTestId('right-sidebar-host');
  await chat(page).getByTestId('toggle-rightbar-btn').waitFor();
  if (!await sidebar.isVisible()) await chat(page).getByTestId('toggle-rightbar-btn').click();
  await sidebar.getByTestId('rightbar-add-btn').waitFor();
  if (!await sidebar.getByTestId('rightbar-guide').isVisible()) await sidebar.getByTestId('rightbar-add-btn').click();
  await sidebar.getByTestId('rightbar-guide-notes').filter({hasText:'Notes '+v}).click();
}
async function assertPanel(page,v) {
  const panel = body(page,v);
  await panel.waitFor();
  await assertGuestBoundary(panel);
  await waitUntil(async () => await panel.evaluate(el=>getComputedStyle(el).letterSpacing) === v+'.125px',
    {label:'isolated CSS for '+v});
  assert.equal(await panel.getByRole('button').textContent(),'Apply '+v);
  return panel.getAttribute('data-lease');
}
async function firstPanel(page) {
  await select(page,primary);
  await open(page,1);
  const first = await assertPanel(page,1);
  await draft(page,1).fill('first');
  await layoutFrame(page).getByTestId('rightbar-tab-notes').click({button:'right'});
  await layoutFrame(page).getByTestId('rightbar-move-float').click();
  await layoutFrame(page).getByTestId('rightbar-window').waitFor();
  await draft(page,1).focus();
  return first;
}
async function exercise(page,api,update,first,interrupt=false) {
  await draft(page,1).focus();
  await update(api,2);
  assert.equal(await draft(page,1).evaluate(el => el.getRootNode().activeElement===el),true);
  const modules = '**/plugins/'+id+'/leases/*/modules/*/ui/';
  const failEntry = route=>route.abort('failed');
  if (interrupt) await page.route(modules+'client.mjs',failEntry);
  await open(page,2);
  if (interrupt) {
    const sidebar = layoutFrame(page).getByTestId('right-sidebar-host');
    const retry = page.locator('[data-host-region=right] [data-slot="rightbar.tab.body"] > button');
    const title = page.locator('[data-host-region=right] [data-slot="rightbar.tab.title"] > button');
    // Title and body race for the same entry in separate documents. Hold
    // failures until both surfaces expose an independent retry.
    await Promise.all([retry.waitFor(),title.waitFor({state:'attached'})]);
    await page.unroute(modules+'client.mjs',failEntry);
    assert.equal(await draft(page,1).inputValue(),'first');
    // Chunks are fetched by the host when preparing a frame. A failed
    // dependency must permit the same retry as a failed entry module.
    const chunk = modules+'assets/*.mjs';
    await page.route(chunk,route=>route.abort('failed'),{times:1});
    const interrupted = page.waitForEvent('requestfailed',request=>
      request.url().includes('/plugins/'+id+'/leases/') && /\/ui\/assets\/[^/]+\.mjs$/.test(request.url()));
    await retry.click();
    await interrupted;
    await retry.click();
    await title.click();
    await guest(page,id,'rightbar.tab.title','1.0.2').getByText('Notes 2').waitFor();
  }
  const second = await assertPanel(page,2);
  assert.notEqual(first,second);
  assert.notEqual(await body(page,1).getAttribute('data-generation'),await body(page,2).getAttribute('data-generation'));
  assert.equal(await draft(page,1).inputValue(),'first');
  await draft(page,2).fill('second');
  await draft(page,2).press('Enter');
  await draft(page,1).press('Enter');
  for (const v of [1,2]) {
    assert.equal(await body(page,v).locator('output').textContent(),String(v));
    await assertPanel(page,v);
  }
  await update(api,3);
  assert.equal(await draft(page,2).inputValue(),'second');
  if (interrupt) {
    // The prefetched module still evaluates lazily in its own document.
    await body(page,2).evaluate(node=>node.ownerDocument.documentElement.setAttribute('data-reject-import',''));
    await body(page,2).getByRole('button').click();
    await preview(page,2).filter({hasText:'Chunk unavailable'}).waitFor();
    await body(page,1).getByRole('button').click();
    await preview(page,1).filter({hasText:'FIRST'}).waitFor();
  }
  return [first,second];
}
async function restored(page,ids) {
  await select(page,primary);
  for(const v of [1,2]) assert.equal(await assertPanel(page,v),ids[v-1]);
  await layoutFrame(page).getByTestId('rightbar-window-title').getByRole('button').last().click();
  await page.locator(bodySelector(1)).waitFor({state:'detached'});
  assert.equal(await page.locator(guestSelector(id)).count(),2);
  for (const slot of ['rightbar.tab.body','rightbar.tab.title']) {
    await guest(page,id,slot,'1.0.2').locator('style[data-plugin="'+id+'"]').waitFor({state:'attached'});
  }
  assert.equal(await assertPanel(page,2),ids[1]);
}

test('Chrome renews independent signed panels across two pages and delayed imports', {timeout:360000},async t=>{
  const {kit,seed,update,publishLayout}=fixtures(t);
  const {host,adminAuth,adminEmail,adminPassword}=await startCloudWithSuperadmin(t,{
    adminPassword:randomSecret()+'!Aa',hostOpts:{env:kit.options.env,extraArgs:['--web-dist',webDist]},
  });
  await seed(host,adminAuth);
  const api = (method,path,json) => host.json(method,path,{auth:adminAuth,json});
  const browser = await chromium.launch({headless:true,...(process.env.CHROME_BIN
    ? {executablePath:process.env.CHROME_BIN} : {channel:'chrome'})});
  try {
    const context = await browser.newContext({viewport:{width:1440,height:900}});
    const a=await context.newPage(), b=await context.newPage();
    const renewals = new Map([[a,new Map()],[b,new Map()]]);
    for (const page of [a,b]) page.on('response',res=>{
      const id = res.url().match(/\/ui\/leases\/([^/]+)\/renew$/)?.[1];
      const counts = renewals.get(page);
      if (id && res.ok()) counts.set(id,(counts.get(id)??0)+1);
    });
    async function login(page) {
      await page.goto(host.url);
      await page.getByTestId('host-login-email').fill(adminEmail);
      await page.getByTestId('host-login-password').fill(adminPassword);
      await page.getByTestId('host-login-submit').click();
    }
    await login(a);
    const old = await firstPanel(a);
    await publishLayout(api);
    await login(b);
    await select(b,primary);
    assert.notEqual(await assertPanel(b,1),old,'two windows must not steal the same restored lease');
    await select(b,secondary);
    await b.locator(bodySelector(1)).waitFor({state:'detached'});
    await open(b,1);
    const other = await assertPanel(b,1);
    await layoutFrame(b).getByTestId('rightbar-window').waitFor();
    await layoutFrame(b).getByTestId('rightbar-dock-right').click();
    await rollback(api,layoutRoot);
    // A clean window has no saved layout or tab leases. The restored V1 guide
    // docks notes on the right, whereas B's V2 guide floated the same command.
    const fresh = await browser.newPage({viewport:{width:1440,height:900}});
    try {
      await login(fresh);
      await select(fresh,secondary);
      await open(fresh,1);
      const lease = await assertPanel(fresh,1);
      assert.notEqual(lease,other);
      assert.equal(await layoutFrame(fresh).getByTestId('rightbar-window').count(),0);
      assert.equal(await body(fresh.locator('[data-host-region=right]'),1).count(),1);
    } finally { await fresh.close(); }
    await layoutFrame(b).getByTestId('rightbar-tab-notes').waitFor();
    assert.equal(await draft(a,1).inputValue(),'first');
    await a.bringToFront();
    const ids = await exercise(a,api,update,old);
    const started=Date.now();
    while (Date.now()-started < 125_000) {
      await b.bringToFront();
      await delay(16_000);
      await a.bringToFront();
      await delay(16_000);
    }
    for(const [page,lease] of [[a,old],[b,other]]) {
      assert.ok(renewals.get(page)?.get(lease)>=2,'Each page renews its own binding');
      await draft(page,1).fill('first');
      await body(page,1).getByRole('button').click();
      await preview(page,1).filter({hasText:'FIRST'}).waitFor();
    }
    await body(a,2).getByRole('button').click();
    await preview(a,2).filter({hasText:'dnoces'}).waitFor();
    await rollback(api,root);
    assert.equal(await draft(a,2).inputValue(),'second');
    await layoutFrame(b).getByTestId('rightbar-tab-notes').click({button:'right'});
    await layoutFrame(b).getByTestId('rightbar-close-tab').click();
    await layoutFrame(b).getByTestId('rightbar-settings-btn').click();
    await layoutFrame(b).getByTestId('rightbar-use-published').click();
    await layoutFrame(b).getByTestId('rightbar-settings').waitFor({state:'detached'});
    await open(b,1);
    await layoutFrame(b).getByTestId('rightbar-tab-notes').waitFor();
    assert.notEqual(await assertPanel(b,1),other);
    await b.getByTestId('host-sign-out').click();
    await b.getByTestId('host-login-submit').waitFor();
    await assertPanel(a,1);
    await login(a);
    await restored(a,ids);
    await open(a,1);
    assert.notEqual(await assertPanel(a,1),ids[0]);
  } finally { await browser.close(); }
});

test('Electron restores both leased panels through a complete desktop restart', {timeout:260000},async t=>{
  const {kit,seed,update}=fixtures(t);
  const host=await startHost(kit.options);
  try {await seed(host);} finally {await host.stop({keepDirs:true});}
  const { PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot } = process.env;
  const { workspaceDir, dataDir }=kit.options;
  const launch=()=>_electron.launch({
    executablePath:createRequire(join(desktop,'package.json'))('electron'),
    args:[join(desktop,'dist/main.js'),'--user-data-dir='+join(kit.stage,'profile')],
    cwd:workspaceDir,
    env:{...kit.options.env,PATH,TMPDIR,LANG,DISPLAY,XAUTHORITY,SystemRoot,ZDOTDIR:kit.stage,
      AGISTACK_WORKSPACE:workspaceDir,AGISTACK_ALLOWED_WORKSPACE_ROOTS:workspaceDir,
      AGISTACK_DATA_DIR:dataDir,AGISTACK_HOST_BIN:assertBinaryExists('host'),
      AGISTACK_WEB_DIST:webDist,AGISTACK_MODELS_DEV_OFFLINE:'1'},
  });
  const app=await launch();
  let ids;
  try {
    const page=await app.firstWindow();
    const api=(method,path,body)=>page.evaluate(async ({method,path,body})=>{
      const res=await fetch(path,{method,headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});
      if (!res.ok) throw Error(path+' '+res.status);
      return res.json();
    },{method,path,body});
    ids=await exercise(page,api,update,await firstPanel(page),true);
  } finally {await app.close();}
  const restarted=await launch();
  try {await restored(await restarted.firstWindow(),ids);} finally {await restarted.close();}
});
