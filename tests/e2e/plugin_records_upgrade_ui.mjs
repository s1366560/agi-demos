// Serve signed packages from one disposable Desktop profile. Each browser
// document owns its own provider leases. New API calls use the published owner.
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {join} from 'node:path';
import test from 'node:test';
import {DatabaseSync} from 'node:sqlite';
import {REPO_ROOT,waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {installLocalPluginAndWait} from './lib/scenario_helpers.mjs';
import { packageVersion, signedPackages } from './lib/signed_packages.mjs';
import {release} from './lib/stream_upgrade.mjs';

const {chromium}=createRequire(join(REPO_ROOT,'apps/web/package.json'))('playwright-core');
const web=process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT,'apps/web/dist');
const panels=[
  ['orchestration','schedules','SchedulesPanel','New Civil-Time Schedule','orchestration.newSchedule'],
  ['workflows',null,'WorkflowPanel','Declarative Workflows','workflows.title'],
  ['observability','observability','ObservabilityPanel','Agent-First Audit Ledger','obs.title'],
  ['memory-graph','memory','MemoryGraphPanel','Save Memory (Hybrid Vector + FTS5)','memory.saveCardTitle'],
  ['subagent-team','team','TeamBoardPanel','No Team DAG tasks in this session yet.','team.empty'],
  ['deliverables','changes','ChangesDeliverablesPanel','Workspace Git Changes','deliverables.title'],
];
const names=panels.map(([name])=>name);
const plugin=name=>'agistack.'+name;
const stamp=name=>'second-release-'+name;
const route=(name,path)=>'/api/v1/p/'+plugin(name)+path;

test('six signed record panels keep their own leases across independent live upgrades',
  {timeout:900000},async t=>{
    const kit=signedPackages();
    let host,browser;
    t.after(async()=>{
      await browser?.close();
      await host?.stop();
      kit.cleanup();
    });
    const feeds=new Map();
    for(const [name,,file,,key] of [...panels].reverse()){
      // Stamp the rendered component, not the shared translation dictionary.
      const heading="{tr('"+key+"')}";
      const edits=[['ui/src/'+file+'.tsx',heading,heading+' '+stamp(name)]];
      if(name==='memory-graph') edits.push(['backend/src/policy.rs',
        'const TITLE_PREFIX: &str = "";','const TITLE_PREFIX: &str = "[V2] ";']);
      feeds.set(name,release(kit,name,edits));
    }
    host=await startHost({...kit.options,extraArgs:['--web-dist',web]});
    const pid=host.child.pid;
    await kit.install(host,['agent-runtime']);
    async function publish(name,version){
      const task=await installLocalPluginAndWait(host,feeds.get(name)[version],{acceptRisk:false});
      assert.equal(task.status,'done',name+' '+task.error);
      assert.equal(task.needs_restart,false);
    }
    const other=names.filter(name=>name!=='workflows');
    for(const name of other) await publish(name,0);
    browser=await chromium.launch({headless:true,...(process.env.CHROME_BIN ?
      {executablePath:process.env.CHROME_BIN}:{channel:'chrome'})});
    // The assertions below use the English titles on every release.
    const context=await browser.newContext({viewport:{width:1540,height:1000},locale:'en-US'});
    const origin=new URL(host.url).origin;
    await context.route('**/*',route=>{
      const request=route.request();
      return new URL(request.url()).origin===origin
        ?route.continue({headers:{...request.headers(),...host.authHeaders()}}):route.abort();
    });
    async function open(expected=names){
      const page=await context.newPage();
      page.setDefaultTimeout(15000);
      const leases=new Map(),calls=new Map(),failures=[];
      page.on('response',async response=>{
        const path=new URL(response.url()).pathname;
        const request=response.request();
        if(path==='/api/v1/ui/leases'){
          const data=await response.json().catch(()=>null);
          if(response.ok() && data) leases.set(data.plugin_id,data);
          else if(!response.ok()) failures.push('lease '+request.postDataJSON()?.plugin_id+' '+response.status());
          return;
        }
        if(path.startsWith('/api/v1/p/')){
          const headers=request.headers();
          const key=headers['x-agistack-ui-lease'];
          if(!key) return;
          if(!response.ok()) failures.push(path+' '+response.status());
          else calls.set(path,{key,generation:headers['x-agistack-plugin-generation'],response});
        }
      });
      await page.goto(host.url);
      const navigate=(name,view)=>page.getByTestId('nav-view-'+plugin(name)+':'+view).click();
      // Page-only leases are acquired when their views are first selected.
      for(const [name,view] of panels){
        if(!['memory-graph','observability'].includes(name)) continue;
        await navigate(name,view);
        await waitUntil(()=>leases.has(plugin(name)),{label:name+' page lease'});
      }
      try{
        await waitUntil(()=>expected.every(name=>leases.has(plugin(name))),{label:'signed record leases',timeoutMs:20000});
      }catch(error){
        assert.fail(error.message+' missing '+expected.filter(name=>!leases.has(plugin(name)))+' '+failures);
      }
      async function show(name,next){
        const [,view,,title]=panels.find(([key])=>key===name);
        if(view) await navigate(name,view);
        const heading=name==='workflows'
          ? page.locator('[data-slot="orchestration.workflows"] .card-title').filter({hasText:title})
          : page.getByText(title,{exact:false});
        await heading.first().waitFor();
        if(name==='workflows') assert.equal(await heading.count(),1,'one workflows panel per page');
        assert.equal(await page.getByText(stamp(name),{exact:false}).count(),Number(next),name);
      }
      async function called(name,suffix){
        const path=route(name,suffix);
        await waitUntil(()=>calls.has(path),{label:'leased '+path,timeoutMs:8000});
        const call=calls.get(path),lease=leases.get(plugin(name));
        assert.equal(call.key,lease.lease_id,path);
        assert.equal(call.generation,lease.generation,path);
        return call.response;
      }
      return {page,leases,calls,show,called,failures};
    }
    const without=await open(other);
    await without.show('orchestration',false);
    assert.equal(without.leases.has(plugin('workflows')),false);
    assert.equal(await without.page.getByLabel('Workflow id').count(),0);
    await without.page.getByPlaceholder('Schedule title',{exact:false}).fill('independent schedule');
    await without.page.getByRole('button',{name:'Create',exact:true}).click();
    await without.page.getByText('independent schedule',{exact:true}).waitFor();
    await without.called('orchestration','/schedules');
    await without.page.close();

    async function check(doc,next,version){
      doc.calls.clear();
      // Leaving a panel cancels its pending reads. Verify the lease while
      // the panel that issued the request is still mounted.
      for(const [name] of panels){
        await doc.show(name,next);
        if(name==='orchestration') await doc.called(name,'/schedules');
        if(name==='workflows') await doc.called(name,'/workflows');
        if(name==='memory-graph') await doc.called(name,'/memories');
      }
      await doc.show('observability',next);
      const audit=doc.page.getByTestId('audit-binding');
      await audit.waitFor();
      const summary=await (await doc.called('observability','/summary')).json();
      assert.equal(summary.failed_stage,null);
      assert.match(summary.source_instance,/^[1-9][0-9]*$/);
      assert.equal(summary.version,version);
      assert.equal(await audit.innerText(),'v'+version+' · Agent #'+summary.source_instance);
      return summary.source_instance;
    }
    await publish('workflows',0);
    const a=await open();
    const source=await check(a,false,packageVersion(feeds.get('observability')[0]));
    const first=new Map(a.leases);
    await publish('workflows',1);
    const mixed=await open();
    await mixed.show('orchestration',false);
    await mixed.show('workflows',true);
    await mixed.called('workflows','/workflows');
    await mixed.page.getByText('independent schedule',{exact:true}).waitFor();
    await mixed.page.close();
    for(const name of other) await publish(name,1);
    const b=await open();
    assert.equal(await check(b,true,packageVersion(feeds.get('observability')[1])),source);
    // The old UI remains mounted, even when a fresh refresh reads V2 data.
    assert.equal(await check(a,false,packageVersion(feeds.get('observability')[1])),source);
    for(const name of names){
      const key=plugin(name);
      const rev=row=>row.graph.plugins.find(p=>p.plugin_id===key).rev;
      assert.equal(a.leases.get(key).lease_id,first.get(key).lease_id,key);
      assert.notEqual(b.leases.get(key).lease_id,first.get(key).lease_id,key);
      assert.notEqual(rev(b.leases.get(key)),rev(first.get(key)),key);
    }
    assert.equal(host.child.pid,pid);

    // Simulate a failed secondary index in the disposable DB. Saving from the
    // old page must report partial success and must never repeat the write.
    const db=new DatabaseSync(join(host.dataDir,'agistack.db'));
    try{
      db.exec("CREATE TRIGGER fail_record_vector BEFORE INSERT ON memory_vectors BEGIN SELECT RAISE(ABORT,'index unavailable'); END");
      await a.show('memory-graph',false);
      await a.page.getByPlaceholder('Title',{exact:true}).fill('legacy page');
      await a.page.getByPlaceholder('Memory content...').fill('single save');
      await a.page.getByRole('button',{name:'Save',exact:true}).click();
      await a.page.getByText('Memory saved. The vector index could not be updated.').waitFor();
      await b.show('memory-graph',true);
      await b.page.getByText('[V2] legacy page',{exact:true}).first().waitFor();
      assert.equal(db.prepare('SELECT count(*) AS n FROM memories WHERE content=?').get('single save').n,1);
    }finally{db.close();}
  });
