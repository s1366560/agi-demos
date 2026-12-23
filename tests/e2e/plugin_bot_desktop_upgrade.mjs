// The desktop shell authorizes only the main renderer. Exercise it through
// the real IPC header hook, without exporting its credentials to the test.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {createRequire} from 'node:module';
import {join} from 'node:path';
import { botSurfaces, assertGuestBoundary } from './lib/plugin_frames.mjs';
import test from 'node:test';
import {assertBinaryExists,REPO_ROOT,waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {installLocalPluginAndWait} from './lib/scenario_helpers.mjs';
import {signedPackages} from './lib/signed_packages.mjs';
import {release} from './lib/stream_upgrade.mjs';

const {_electron}=createRequire(join(REPO_ROOT,'apps/web/package.json'))('playwright-core');
const desktop=join(REPO_ROOT,'apps/desktop');
const api='/api/v1/p/agistack.bot';
const admin='/api/v1/plugins';

test('Electron retains the Bot draft and running call while new submissions switch releases',
  {timeout:600000},async t=>{
    const kit=signedPackages();
    const mock=await startMockLlm();
    const held=Promise.withResolvers();
    let shell;
    t.after(async()=>{
      held.resolve();
      await shell?.close();
      await mock.close();
      kit.cleanup();
    });
    const [v1,v2]=release(kit,'bot',[
      ['ui/src/BotWorkspace.tsx',"<div className={'bot-app'",'<div data-upgraded="yes" className={\'bot-app\''],
      ['backend/src/policy.rs','let system = instruction(observe, direct || report);','$& let system = format!("[desktop-v2] {system}");'],
    ],false);
    const seed=await startHost({...kit.options,skipDefaultPlugins:true});
    try {
      await kit.install(seed,['llm-router']);
      const task=await installLocalPluginAndWait(seed,v1,{acceptRisk:false});
      assert.equal(task.status,'done',task.error);
      assert.ok((await seed.configureMockLlm(mock)).ok);
      await seed.json('POST',api+'/bots',{json:{name:'Desktop review',concurrency:4}});
    } finally {
      await seed.stop({keepDirs:true});
    }
    const calls=[];
    mock.setDefaultTurn(({body})=>{
      const index=calls.length;
      const current=body.messages.some(m=>m.role==='system' && JSON.stringify(m.content).includes('[desktop-v2] '));
      const text='Desktop result '+index;
      calls.push({current,text});
      return {
        beforeChunk:index===0?()=>held.promise:undefined,
        toolCalls:[{id:randomUUID(),name:'bot_decide',arguments:{
          action:'answer',text,verified:true,verification:'Checked desktop reply',
        }}],
      };
    });
    const {workspaceDir,dataDir}=kit.options;
    const {PATH,TMPDIR,LANG,DISPLAY,XAUTHORITY,SystemRoot}=process.env;
    shell=await _electron.launch({
      executablePath:createRequire(join(desktop,'package.json'))('electron'),
      args:[join(desktop,'dist/main.js'),'--user-data-dir='+join(kit.stage,'profile')],
      cwd:workspaceDir,
      env:{...kit.options.env,PATH,TMPDIR,LANG,DISPLAY,XAUTHORITY,SystemRoot,ZDOTDIR:kit.stage,
        AGISTACK_WORKSPACE:workspaceDir,AGISTACK_ALLOWED_WORKSPACE_ROOTS:workspaceDir,
        AGISTACK_DATA_DIR:dataDir,AGISTACK_HOST_BIN:assertBinaryExists('host'),
        AGISTACK_WEB_DIST:process.env.AGISTACK_WEB_DIST??join(REPO_ROOT,'apps/web/dist'),
        AGISTACK_MODELS_DEV_OFFLINE:'1'},
    });
    const page=await shell.firstWindow();
    page.setDefaultTimeout(20000);
    const request=(path,body)=>page.evaluate(async({path,body})=>{
      const reply=await fetch(path,body===undefined?{}:{
        method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body),
      });
      if (!reply.ok) throw new Error(path+' HTTP '+reply.status);
      return reply.json();
    },{path,body});
    const change=async(path,body)=>{
      const queued=await request(admin+path,body);
      const task=await waitUntil(async()=>{
        const item=await request(admin+'/tasks/'+queued.id);
        return ['done','failed','cancelled'].includes(item.status) && item;
      },{timeoutMs:90000,label:'desktop package change'});
      assert.equal(task.status,'done',task.error);
      assert.equal(task.needs_restart,false);
      return request(admin+'/agistack.bot/release');
    };
    const workspace=botSurfaces(page).app;
    const composer=botSurfaces(page).app.locator('.bot-composer textarea');
    const open=async upgraded=>{
      await botSurfaces(page).header.click();
      await workspace.locator('.bt-island').getByText('Desktop review',{exact:true}).first().waitFor();
      await assertGuestBoundary(workspace);
      assert.equal(await workspace.getAttribute('data-upgraded'),upgraded?'yes':null);
    };
    const send=async current=>{
      const index=calls.length;
      await composer.fill('Desktop message '+index);
      const [ack]=await Promise.all([
        page.waitForResponse(r=>new URL(r.url()).pathname===api+'/messages'),
        composer.press('Enter'),
      ]);
      assert.equal(ack.status(),202);
      const call=await waitUntil(()=>calls[index],{timeoutMs:20000,label:'desktop model call'});
      assert.equal(call.current,current);
      return ()=>workspace.getByText(call.text,{exact:true}).first().waitFor();
    };

    await open(false);
    const finished=await send(false);
    await composer.fill('Unsent desktop draft');
    const draft=await composer.elementHandle();
    const next=await change('/install',{spec:v2,allow_incompatible:false,accept_risk:false});
    assert.ok(await draft.evaluate(el=>el.isConnected && el.value==='Unsent desktop draft'));
    held.resolve();
    await finished();
    await (await send(true))();
    // Only now open a new document to observe the signed V2 renderer.
    await page.reload();
    await open(true);
    const back=await change('/agistack.bot/rollback/'+next.revision,{});
    assert.equal(back.artifact,next.previous_artifact);
    assert.equal(await workspace.getAttribute('data-upgraded'),'yes');
    await (await send(false))();
    assert.equal(calls.length,3);
  });
