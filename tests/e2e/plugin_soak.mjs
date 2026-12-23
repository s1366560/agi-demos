import { layoutFrame, chat, sessionList } from './lib/plugin_frames.mjs';
// Run node --test tests/e2e/plugin_soak.mjs with a built Host, SPA and Chrome.
// AGISTACK_SOAK_ROUNDS=1 runs a diagnostic cycle. Only the default is a 30-round sample.
// AGISTACK_HOST_BIN, AGISTACK_WEB_DIST and CHROME_BIN can point to isolated builds.
import assert from 'node:assert/strict';
import { copyFileSync, mkdtempSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { arch, platform, tmpdir } from 'node:os';
import { join } from 'node:path';
import { performance } from 'node:perf_hooks';
import test from 'node:test';
import { REPO_ROOT, randomSecret, waitUntil } from './lib/env.mjs';
import { installLocalPluginAndWait, startCloudWithSuperadmin } from './lib/scenario_helpers.mjs';
import { assertGuestBoundary, guestSelector } from './lib/plugin_frames.mjs';
import { signedPackages } from './lib/signed_packages.mjs';
import { feed, id, pack, root, session } from './lib/plugin_soak_fixture.mjs';
import { monitor, summarize } from './lib/plugin_soak_metrics.mjs';

const { chromium } = createRequire(join(REPO_ROOT,'apps/web/package.json'))('playwright-core');
const webDist = process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT,'apps/web/dist');
const rounds = Number(process.env.AGISTACK_SOAK_ROUNDS ?? 30);
assert.ok(Number.isInteger(rounds) && rounds > 0);
const clock = () => performance.now();
const pathOf = request => new URL(request.url()).pathname;
const bodySelector = v => guestSelector(id,'rightbar.tab.body','1.0.'+v);
const panel = (page,v) => page.frameLocator(bodySelector(v)).getByTestId('notes-'+v);
const sidebar = page => layoutFrame(page).getByTestId('right-sidebar-host');
const input = 'Orbit';

async function open(page,version) {
  const side = sidebar(page);
  if(!await side.isVisible()) await chat(page).getByTestId('toggle-rightbar-btn').click();
  await side.getByTestId('rightbar-add-btn').waitFor();
  if(!await side.getByTestId('rightbar-guide').isVisible()) await side.getByTestId('rightbar-add-btn').click();
  const guide=side.getByTestId('rightbar-guide-notes').filter({hasText:'Notes '+version});
  await guide.waitFor();
  const start=clock();
  const request=page.waitForRequest(req=>pathOf(req)==='/api/v1/ui/leases' && req.method()==='POST' &&
    req.postDataJSON()?.plugin_id===id).then(()=>Date.now());
  const entry=page.waitForResponse(res=>pathOf(res).startsWith(root+'/leases/') &&
    pathOf(res).endsWith('/ui/client.mjs') && ['fetch','script'].includes(res.request().resourceType()));
  await guide.click();
  const [first,loaded]=await Promise.all([request,entry]);
  assert.ok(loaded.ok());
  await loaded.finished();
  const entryMs=loaded.request().timing().responseEnd;
  assert.ok(entryMs>=0,'entry timing unavailable');
  const body=panel(page,version);
  await page.frameLocator(bodySelector(version)).locator('[data-testid="notes-'+version+'"][data-ready=true]').waitFor();
  await page.frameLocator(guestSelector(id,'rightbar.tab.title','1.0.'+version))
    .getByText('Notes '+version,{exact:true}).waitFor({state:'attached'});
  await assertGuestBoundary(body);
  await waitUntil(async()=>await body.evaluate(el=>getComputedStyle(el).letterSpacing)===version+'.125px',
    {label:'leased stylesheet'});
  assert.equal(await body.getByRole('button').textContent(),'Apply '+version);
  const lease=await body.getAttribute('data-lease');
  const generation=await body.getAttribute('data-generation');
  assert.ok(lease && generation);
  assert.ok(pathOf(loaded).includes('/leases/'+lease+'/'));
  return {version,lease,generation,first,entryMs,loadMs:clock()-start};
}

async function action(page,item) {
  const body=panel(page,item.version);
  assert.ok(await body.getAttribute('data-lease')===item.lease,'body unexpectedly rebound');
  assert.ok(await body.getAttribute('data-generation')===item.generation,'panel generation changed');
  assert.equal(await body.evaluate(el=>getComputedStyle(el).letterSpacing),item.version+'.125px');
  const count=Number(await body.locator('output').getAttribute('data-count'));
  const start=clock();
  await body.getByRole('button').click();
  const output=body.locator('output[data-count="'+(count+1)+'"]');
  await output.waitFor();
  assert.equal(await output.textContent(),session+'/'+item.version+'/'+(item.version===1 ? 'ORBIT':'tibrO'));
  return clock()-start;
}

async function float(page,item) {
  await sidebar(page).getByTestId('rightbar-tab-notes').click({button:'right'});
  await layoutFrame(page).getByTestId('rightbar-move-float').click();
  await panel(page.locator('[data-host-region=overlay]'),item.version).waitFor();
  await panel(page,item.version).getByRole('textbox').fill(input);
}

async function close(page,item,floating) {
  const read=()=>page.evaluate(async url=>(await fetch(url,{cache:'no-store'})).status,item.entry);
  assert.equal(await read(),200,'expected access to the original module before release');
  const start=clock();
  const deleted=page.waitForResponse(res=>res.request().method()==='DELETE' &&
    pathOf(res)==='/api/v1/ui/leases/'+item.lease);
  if(floating) await layoutFrame(page).getByTestId('rightbar-window-title').getByRole('button').last().click();
  else {
    await sidebar(page).getByTestId('rightbar-tab-notes').click({button:'right'});
    await layoutFrame(page).getByTestId('rightbar-close-tab').click();
  }
  assert.equal((await deleted).status(),204);
  await page.locator(bodySelector(item.version)).waitFor({state:'detached'});
  const status=await read();
  assert.ok([401,403,404,410].includes(status),'old entry still accessible after release');
  return clock()-start;
}

async function publish(api,v) {
  const path = v===2 ? '/update' : '/rollback/'+(await api('GET',root+'/release')).revision;
  const began=clock(), submitted=Date.now();
  const job=await api('POST',root+path,v===2 ? {force:false,allow_incompatible:false,accept_risk:false} : undefined);
  const task=await waitUntil(async()=>{
    const t=await api('GET','/api/v1/plugins/tasks/'+job.id);
    return ['done','failed','cancelled'].includes(t.status) && t;
  },{intervalMs:10,label:'publication'});
  assert.equal(task.status,'done',task.error);
  assert.equal(task.needs_restart,false);
  assert.ok(task.finished_at_ms && task.started_at_ms);
  return {submitted,commit:task.finished_at_ms,hostTaskMs:task.finished_at_ms-task.started_at_ms,
    queueMs:task.started_at_ms-task.created_at_ms, observedMs:clock()-began};
}

test('one Chrome document releases both generations across signed upgrades and rollbacks',
  {timeout:Math.max(240000,rounds*30000)},async t=>{
    const kit=signedPackages();
    t.after(kit.cleanup);
    const file=join(mkdtempSync(join(tmpdir(),'agistack-soak-')),'measurements.json');
    console.log('Soak measurements',file);
    const staged=join(kit.stage,'notes.agipkg');
    copyFileSync(pack(kit,1),staged);
    const download=await feed(t,pack(kit,2),staged);
    const {host,adminAuth,adminEmail,adminPassword}=await startCloudWithSuperadmin(t,{
      adminPassword:randomSecret()+'!Aa', hostOpts:{env:kit.options.env,extraArgs:['--web-dist',webDist]},
    });
    await kit.install(host,['llm-router','agent-runtime','rightbar'],adminAuth);
    const initial=await installLocalPluginAndWait(host,staged,{auth:adminAuth,acceptRisk:false});
    assert.equal(initial.status,'done',initial.error);
    await host.createSession({session_id:session,title:session},adminAuth);
    const browser=await chromium.launch({headless:true,...(process.env.CHROME_BIN ?
      {executablePath:process.env.CHROME_BIN}:{channel:'chrome'})});
    const page=await browser.newPage({viewport:{width:1440,height:900},locale:'en-US'});
    page.setDefaultTimeout(12000);
    const faults=[];
    page.on('pageerror',e=>faults.push(e.name));
    const probe=await monitor(browser,page,host.child.pid);
    const series={single:[],upgrade:[],rollback:[],dual:[],released:[]};
    const report={rounds,platform:platform(),arch:arch(),chrome:browser.version(),node:process.version,
      start:new Date().toISOString(),sampleIntervalMs:probe.interval,
      profile:'Cloud SQLite, one Chrome document, one loopback publisher',series};
    const save=()=>writeFileSync(file,JSON.stringify({...report,samples:probe.samples},null,2),{mode:0o600});
    try {
      await page.goto(host.url);
      await page.getByTestId('host-login-email').fill(adminEmail);
      await page.getByTestId('host-login-password').fill(adminPassword);
      const login=page.waitForResponse(r=>pathOf(r)==='/api/v1/auth/login');
      await page.getByTestId('host-login-submit').click();
      const auth={bearer:(await (await login).json()).token};
      const api=(method,url,json)=>host.json(method,url,{auth,json});
      await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
      await sessionList(page).getByTestId('session-item-'+session).locator('.session-item-hit').click();
      await chat(page).locator('[data-session-id="'+session+'"]').first().waitFor();
      const artifact={1:(await api('GET',root+'/release')).artifact};
      const verify=async active=>{
        const leases=(await api('GET','/api/v1/ui/leases')).filter(lease=>lease.plugin_id===id);
        assert.equal(leases.length,active.length,'wrong number of live server leases');
        for (const panel of active) {
          const lease=leases.find(l=>l.lease_id===panel.lease && l.generation===panel.generation);
          assert.ok(lease,'wrong lease generation');
          panel.entry=lease.entry;
        }
        assert.deepEqual(faults,[]);
        return probe.snapshot(active);
      };
      const baseline=async round=>{
        const startMs=Date.now();
        const one=await open(page,1);
        await panel(page,1).getByRole('textbox').fill(input);
        const actionMs=await action(page,one);
        const state=await verify([one]);
        if(round) series.single.push({...state,round,startMs,endMs:Date.now(),actionMs,loadMs:one.loadMs,entryMs:one.entryMs});
        return one;
      };
      const warm=await baseline(0);
      await close(page,warm,false);
      report.idleBefore=await verify([]);
      let live;
      for(let round=1;round<=rounds;round++){
        live=await baseline(round);
        if(round<rounds) await close(page,live,false);
      }
      save();
      for(let round=1;round<=rounds;round++){
        for(const version of [2,1]){
          await float(page,live);
          const startMs=Date.now(), began=clock();
          const transfer=version===2 ? await download() : {};
          const {submitted,commit,...metrics}=await publish(api,version);
          const current=await open(page,version);
          assert.notEqual(current.generation,live.generation);
          const readyMs=clock()-began;
          assert.equal(await panel(page,live.version).getByRole('textbox').inputValue(),input);
          await panel(page,version).getByRole('textbox').fill(input);
          const actionMs=await action(page,current);
          const fullMs=clock()-began;
          const release=await api('GET',root+'/release');
          artifact[version] ??=release.artifact;
          assert.equal(release.artifact,artifact[version]);
          assert.equal(release.previous_artifact,artifact[live.version]);
          const oldActionMs=await action(page,live);
          const direction=version===2 ? 'upgrade':'rollback';
          const both=await verify([live,current]);
          series.dual.push({round,direction,...both,actionMs,oldActionMs});
          const closeMs=await close(page,live,true);
          const after=await action(page,current);
          const remaining=await verify([current]);
          series.released.push({round,direction,...remaining,closeMs,actionMs:after});
          const endMs=Date.now();
          const samples=probe.samples.filter(sample=>sample.atMs>=startMs && sample.atMs<=endMs);
          series[direction].push({round,startMs,endMs,submitted,commit,...transfer,...metrics,
            submitToLeaseMs:current.first-submitted,finishedToLeaseMs:current.first-commit,entryMs:current.entryMs,
            loadMs:current.loadMs,readyMs,fullMs,hostPeakKiB:Math.max(...samples.map(row=>row.hostKiB)),
            chromePeakKiB:Math.max(...samples.map(row=>row.chromeTreeKiB))});
          live=current;
        }
        save();
        if(round%5===0) console.log('Completed cycles',round);
      }
      await close(page,live,false);
      report.final=await verify([]);
      report.summary=Object.fromEntries(Object.entries(series).map(([name,rows])=>[name,summarize(rows)]));
      for(const row of [report.idleBefore,...series.single,...series.dual,...series.released,report.final]){
        for(const key of ['panelCookies','reachableSdks','reachableBodies','reachableModels']){
          assert.equal(row[key],row.leases,key+' retention during '+(row.direction ?? 'baseline')+' round '+(row.round ?? 0));
        }
      }
      report.completed=true;
    } finally {
      await probe.stop();
      report.end=new Date().toISOString();
      save();
      await browser.close();
    }
  });
