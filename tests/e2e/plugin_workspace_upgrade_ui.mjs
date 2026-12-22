// Load the three independent providers in a real authenticated document.
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {join} from 'node:path';
import test from 'node:test';
import {REPO_ROOT,waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {installLocalPluginAndWait} from './lib/scenario_helpers.mjs';
import {signedPackages} from './lib/signed_packages.mjs';
import {release} from './lib/stream_upgrade.mjs';

const {chromium}=createRequire(join(REPO_ROOT,'apps/web/package.json'))('playwright-core');
const web=process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT,'apps/web/dist');

test('Chrome workspace, skills and MCP pages keep their own signed UI and route leases',{timeout:600000},async t=>{
  const kit=signedPackages();
  t.after(()=>kit.cleanup());
  const files=[
    ['dev-workspace','TerminalWorkspacesPanel',"{t('rightbar.tab.terminal')}"],
    ['mcp','McpSettingsPanel',"{tr('mcp.title')}"],
    ['skills-rules','locale.ts','Progressive Skills (SKILL.md)'],
  ];
  const feeds=files.map(([name,file,before])=>({
    id:'agistack.'+name,
    packages:release(kit,name,[['ui/src/'+(file.includes('.') ? file : file+'.tsx'),before,before+' generation-two-'+name],
      ...(name==='dev-workspace' ? [['backend/src/policy.rs','DEFAULT_COLS: u16 = 100','DEFAULT_COLS: u16 = 132']] : [])]),
  }));
  const host=await startHost({...kit.options,extraArgs:['--web-dist',web]});
  t.after(()=>host.stop());
  kit.trust(host.dataDir,host.profile);
  async function publish(i){
    for(const {id,packages} of feeds){
      const task=await installLocalPluginAndWait(host,packages[i],{acceptRisk:false});
      assert.equal(task.status,'done',id+' '+task.error);
      assert.equal(task.needs_restart,false);
    }
  }
  await publish(0);
  const browser=await chromium.launch({headless:true,...(process.env.CHROME_BIN ?
    {executablePath:process.env.CHROME_BIN}:{channel:'chrome'})});
  try{
    // The signed generation marker above is in the English Skills dictionary.
    const context=await browser.newContext({viewport:{width:1540,height:1000},locale:'en-US'});
    // Restrict the disposable Desktop credential to the host's loopback origin.
    const origin=new URL(host.url).origin;
    await context.route('**/*',route=>{
      const req=route.request();
      return new URL(req.url()).origin===origin
        ?route.continue({headers:{...req.headers(),...host.authHeaders()}}):route.abort();
    });
    async function open(){
      const page=await context.newPage();
      const tickets=new Map(),calls=new Set();
      page.setDefaultTimeout(15000);
      page.on('response',async response=>{
        const path=new URL(response.url()).pathname;
        if(!response.ok()) return;
        if(path==='/api/v1/ui/leases'){
          const value=await response.json().catch(()=>null);
          if(value) tickets.set(value.plugin_id,value.lease_id);
        }
        if(path.startsWith('/api/v1/p/')){
          const headers=response.request().headers();
          if(headers['x-agistack-plugin-generation']) calls.add(headers['x-agistack-ui-lease']);
        }
      });
      await page.goto(host.url);
      await waitUntil(()=>feeds.every(f=>tickets.has(f.id)),{label:'all three workspace leases',timeoutMs:15000});
      return {page,tickets,calls};
    }
    async function verify({page,tickets,calls},v2,cols){
      await page.getByTestId('nav-view-agistack.dev-workspace:terminal').click();
      await page.getByTestId('rightbar-terminal-tab').first().waitFor();
      assert.equal(await page.getByText('generation-two-dev-workspace',{exact:false}).count(),Number(v2));
      const created=page.waitForResponse(r=>r.request().method()==='POST' &&
        new URL(r.url()).pathname==='/api/v1/p/agistack.dev-workspace/terminals');
      await page.getByTestId('terminal-create').first().click();
      const terminal=await created;
      assert.equal(terminal.status(),200);
      assert.equal((await terminal.json()).cols,cols);
      await page.getByTestId('nav-view-agistack.mcp:mcp').click();
      const headings=page.getByText('Progressive Skills',{exact:false});
      await headings.first().waitFor();
      assert.equal(await headings.count(),1,'one skills panel on the MCP page');
      for(const name of ['skills-rules','mcp']){
        assert.equal(await page.getByText('generation-two-'+name,{exact:false}).count(),Number(v2));
      }
      await waitUntil(()=>feeds.every(f=>calls.has(tickets.get(f.id))),{label:'requests from each leased provider',timeoutMs:5000});

      // Settings and the MCP resource slot must share the same signed page.
      const skills='agistack.skills-rules';
      const lease=tickets.get(skills);
      await page.getByTestId('nav-host:settings').click();
      const request=page.waitForResponse(r=>new URL(r.url()).pathname==='/api/v1/p/'+skills+'/skills' && r.ok());
      await page.getByTestId('settings-cat-section:'+skills).click();
      const dialog=page.getByTestId('settings-modal');
      await dialog.getByText('Progressive Skills',{exact:false}).waitFor();
      assert.equal(await dialog.getByText('generation-two-skills-rules',{exact:false}).count(),Number(v2));
      assert.equal((await request).request().headers()['x-agistack-ui-lease'],lease);
      assert.equal(tickets.get(skills),lease);
      await page.getByTestId('settings-close-btn').click();
    }
    const a=await open();
    await verify(a,false,100);
    const original=new Map(a.tickets);
    await publish(1);
    const b=await open();
    await verify(b,true,132);
    a.calls.clear();
    // A page lease retains the UI. Each new PTY is a new execution.
    await verify(a,false,132);
    for(const {id} of feeds){
      assert.equal(a.tickets.get(id),original.get(id));
      assert.notEqual(b.tickets.get(id),original.get(id));
    }
    await b.page.getByTestId('nav-host:settings').click();
    await b.page.getByTestId('settings-locale-select').selectOption('zh-CN');
    await b.page.getByTestId('settings-close-btn').click();
    await b.page.getByText('渐进式技能 (SKILL.md)',{exact:true}).waitFor();
  }finally{await browser.close();}
});
