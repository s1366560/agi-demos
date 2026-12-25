// Serve signed packages from one disposable Desktop profile. Each browser
// document owns its own provider leases. New API calls use the published owner.
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {createServer} from 'node:http';
import {once} from 'node:events';
import {join} from 'node:path';
import test from 'node:test';
import {DatabaseSync} from 'node:sqlite';
import {REPO_ROOT,waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {installLocalPluginAndWait} from './lib/scenario_helpers.mjs';
import { packageVersion, signedPackages } from './lib/signed_packages.mjs';
import {guest} from './lib/plugin_frames.mjs';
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
const lazyPages=new Set(['observability','memory-graph']);
const plugin=name=>'agistack.'+name;
const stamp=name=>'second-release-'+name;
const route=(name,path)=>'/api/v1/p/'+plugin(name)+path;

test('six signed record panels keep their own leases across independent live upgrades',
  {timeout:900000},async t=>{
    const kit=signedPackages();
    // Exercise the indexing failure even when the developer profile has no
    // embedding model. Only the disposable database trigger fails the insert.
    const embeddings=createServer((req,res)=>{
      req.resume();
      res.writeHead(200,{'Content-Type':'application/json'});
      res.end(JSON.stringify({data:[{embedding:[1,0]}]}));
    });
    embeddings.listen(0,'127.0.0.1');
    await once(embeddings,'listening');
    kit.options.env.AGISTACK_EMBED_URL='http://127.0.0.1:'+embeddings.address().port;
    let host,browser;
    t.after(async()=>{
      await browser?.close();
      await host?.stop();
      embeddings.closeAllConnections();
      embeddings.close();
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
      const leases=new Map(),calls=new Map(),failures=[],attempted=new Set();
      page.on('request',request=>{
        const path=new URL(request.url()).pathname;
        if(path==='/api/v1/ui/leases' && request.method()==='POST'){
          attempted.add(request.postDataJSON()?.plugin_id);
        }
        for(const name of lazyPages){
          if(path.startsWith('/api/v1/plugins/'+plugin(name)+'/') && path.endsWith('.mjs')){
            attempted.add(plugin(name));
          }
        }
      });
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
      const initialAssembly=page.waitForResponse(response=>new URL(response.url()).pathname==='/api/v1/ui/assembly');
      await page.goto(host.url);
      const assembly=await (await initialAssembly).json();
      assert.ok(assembly.on_demand_views.includes('agistack.observability:observability'));
      assert.ok(assembly.commands.some(row=>row.plugin_id===plugin('observability') &&
        row.command.id==='open-observability'));
      const eager=expected.filter(name=>!lazyPages.has(name));
      try{
        await waitUntil(()=>eager.every(name=>leases.has(plugin(name))),{label:'signed provider leases',timeoutMs:20000});
      }catch(error){
        assert.fail(error.message+' missing '+eager.filter(name=>!leases.has(plugin(name)))+' '+failures);
      }
      for(const name of lazyPages) assert.equal(attempted.has(plugin(name)),false,'premature load '+name);
      async function navigate(name){
        const [,view]=panels.find(([key])=>key===name);
        if(view){
          const nav=page.getByTestId('nav-view-'+plugin(name)+':'+view);
          await page.getByTestId('host-sidebar').waitFor();
          const toggle=page.locator('.more-views-toggle[aria-expanded=false]');
          if(!await nav.count() && await toggle.count()) await toggle.click();
          await nav.click();
        }
      }
      async function show(name,next){
        const [,,,title]=panels.find(([key])=>key===name);
        await navigate(name);
        const root=guest(page,plugin(name));
        const heading=name==='workflows'
          ? root.locator('.card-title').filter({hasText:title})
          : root.getByText(title,{exact:false});
        await heading.first().waitFor();
        if(lazyPages.has(name)) assert.ok(leases.has(plugin(name)),'first navigation acquires '+name);
        if(name==='workflows') assert.equal(await heading.count(),1,'one workflows panel per page');
        assert.equal(await root.getByText(stamp(name),{exact:false}).count(),Number(next),name);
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
    const reportExecution=async()=>{
      const {plugins}=await host.json('GET','/api/v1/plugins');
      return plugins.find(row=>row.id===plugin('observability')).execution;
    };
    const without=await open(other);
    await without.show('orchestration',false);
    assert.equal(without.leases.has(plugin('workflows')),false);
    assert.equal(await without.page.locator('iframe[data-plugin-frame="agistack.workflows"]').count(),0);
    const scheduling = guest(without.page,plugin('orchestration'));
    await scheduling.getByPlaceholder('Schedule title',{exact:false}).fill('independent schedule');
    await scheduling.getByRole('button',{name:'Create',exact:true}).click();
    await scheduling.getByText('independent schedule',{exact:true}).waitFor();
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
        if(name==='observability') await doc.called(name,'/summary');
        if(name==='memory-graph') await doc.called(name,'/memories');
      }
      doc.calls.delete(route('observability','/summary'));
      await doc.show('observability',next);
      const audit=guest(doc.page,plugin('observability')).getByTestId('audit-binding');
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
    const dormant=await reportExecution();
    assert.equal(dormant.state,'dormant');
    assert.equal(dormant.start_count,0);
    const source=await check(a,false,packageVersion(feeds.get('observability')[0]));
    const running=await reportExecution();
    assert.equal(running.state,'running');
    assert.equal(running.start_count,1);
    assert.equal(running.last_start_reason,'request');
    assert.ok(Number.isSafeInteger(running.last_start_ms));
    const first=new Map(a.leases);
    await publish('workflows',1);
    const mixed=await open();
    await mixed.show('orchestration',false);
    await mixed.show('workflows',true);
    await mixed.called('workflows','/workflows');
    await guest(mixed.page,plugin('orchestration')).getByText('independent schedule',{exact:true}).waitFor();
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
      await guest(a.page,plugin('memory-graph')).getByPlaceholder('Title',{exact:true}).fill('legacy page');
      await guest(a.page,plugin('memory-graph')).getByPlaceholder('Memory content...').fill('single save');
      const confirmed=a.page.waitForResponse(r=>r.request().method()==='POST' &&
        new URL(r.url()).pathname===route('memory-graph','/memories'));
      await guest(a.page,plugin('memory-graph')).getByRole('button',{name:'Save',exact:true}).click();
      const result=await confirmed;
      assert.equal(result.status(),200);
      assert.equal((await result.json()).index_status,'index_failed');
      await guest(a.page,plugin('memory-graph')).getByText('Memory saved. The vector index could not be updated.').waitFor();
      await b.show('memory-graph',true);
      await guest(b.page,plugin('memory-graph')).getByText('[V2] legacy page',{exact:true}).first().waitFor();
      assert.equal(db.prepare('SELECT count(*) AS n FROM memories WHERE content=?').get('single save').n,1);
    }finally{db.close();}
  });
