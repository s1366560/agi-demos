// Signed desktop packages and a real isolated renderer. The model responses
// and OS picker result are scripted. Never copy the IPC header out of Electron.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {existsSync,mkdirSync,realpathSync,writeFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {delimiter,join} from 'node:path';
import { botSurfaces, assertGuestBoundary } from './lib/plugin_frames.mjs';
import test from 'node:test';
import {assertBinaryExists,REPO_ROOT,waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {signedPackages} from './lib/signed_packages.mjs';

const {_electron}=createRequire(join(REPO_ROOT,'apps/web/package.json'))('playwright-core');
const desktop=join(REPO_ROOT,'apps/desktop');
const api='/api/v1/p/agistack.bot';
const shots=process.env.AGISTACK_BOT_SCREENSHOTS;
const decision=args=>({toolCalls:[{id:randomUUID(),name:'bot_decide',arguments:args}]});

test('Electron Bot task center keeps chat drafts, controls only the selected task and returns to its source',
  {timeout:600000},async t=>{
    const kit=signedPackages();
    const mock=await startMockLlm();
    let shell,page;
    async function capture(name) {
      if (!shots || !page) return;
      mkdirSync(shots,{recursive:true});
      await page.screenshot({path:join(shots,'bot-'+name+'.png'),animations:'disabled',scale:'css'});
    }
    t.after(async()=>{
      if (!t.passed) await capture('failure').catch(()=>{});
      await shell?.close();
      await mock.close();
      kit.cleanup();
    });
    const {workspaceDir,dataDir}=kit.options;
    const projects=[realpathSync(workspaceDir),join(realpathSync(kit.stage),'release')];
    mkdirSync(projects[1]);
    const marker=randomUUID()+'-notes.md';
    writeFileSync(join(projects[1],marker),'Scoped project notes');
    const seed=await startHost({...kit.options,skipDefaultPlugins:true,allowedWorkspaceRoots:projects});
    const author='开发助手';
    const reviewer='质量分析';
    const objective='为最新版本生成回归测试报告';
    const review='汇总本周的测试结果';
    const draft='补充检查工作区切换与恢复';
    const answer='本周回归测试汇总已完成。';
    const report='regression-summary.md';
    const newcomer='资料整理';
    const introduction='你好，我可以帮你整理项目资料。';
    const select='请先确认要使用的项目，再检查目录中的资料';
    const confirmed='已检查 release 项目目录，找到了待整理的资料。';
    let requestedList=false, sawFile=false;
    const content='# 回归测试报告\n\n已验证任务取消和草稿恢复。';
    try {
      await kit.install(seed,['llm-router','agent-runtime','dev-workspace','tools-workspace','plan-todo','bot']);
      assert.ok((await seed.configureMockLlm(mock)).ok);
      const registry='/api/v1/p/agistack.dev-workspace/workspace';
      const {revision}=await seed.json('GET',registry);
      await seed.json('POST',registry+'/switch',{json:{revision,path:projects[1]}});
      await seed.json('POST',api+'/bots',{json:{name:author,autonomous:false,workspace:'.',
        approval_mode:'ask_before_action',introduce:false}});
      await seed.json('POST',api+'/bots',{json:{name:reviewer,introduce:false}});
    } finally {
      await seed.stop({keepDirs:true});
    }
    mock.setDefaultTurn(({body})=>{
      const message=body.messages.find(m=>m.role==='user').content;
      const ctx=JSON.parse(Array.isArray(message)?message[0].text:message);
      const response=text=>decision({action:'answer',text,verified:true,verification:'Checked the provided context',
        ...(ctx.tools?.some(t=>t.name==='read')?{work_scope:'other'}:{})});
      if(ctx.introduction) return response(introduction);
      if(ctx.request===review) return response(answer);
      if(ctx.request===select) {
        if(!ctx.workspace) return decision({action:'select_workspace',workspace_id:'ask',text:'使用哪个项目？'});
        if(!requestedList) {
          requestedList=true;
          return decision({action:'tool',work_scope:'other',tool:'list',arguments:{path:'.'},text:'正在检查所选项目的目录。'});
        }
        sawFile=JSON.stringify(body.messages).includes(marker);
        return response(sawFile?confirmed:'所选项目缺少资料。');
      }
      return decision({action:'tool',work_scope:'other',tool:'write',arguments:{path:report,content},text:'准备写入回归报告。'});
    });
    const {PATH,TMPDIR,LANG,DISPLAY,XAUTHORITY,SystemRoot}=process.env;
    shell=await _electron.launch({
      executablePath:createRequire(join(desktop,'package.json'))('electron'),
      args:[join(desktop,'dist/main.js'),'--user-data-dir='+join(kit.stage,'profile')],
      cwd:workspaceDir,
      env:{...kit.options.env,PATH,TMPDIR,LANG,DISPLAY,XAUTHORITY,SystemRoot,ZDOTDIR:kit.stage,
        AGISTACK_WORKSPACE:workspaceDir,AGISTACK_ALLOWED_WORKSPACE_ROOTS:projects.join(delimiter),
        AGISTACK_DATA_DIR:dataDir,AGISTACK_HOST_BIN:assertBinaryExists('host'),
        AGISTACK_WEB_DIST:process.env.AGISTACK_WEB_DIST??join(REPO_ROOT,'apps/web/dist'),
        AGISTACK_MODELS_DEV_OFFLINE:'1'},
    });
    page=await shell.firstWindow();
    page.setDefaultTimeout(20000);
    await botSurfaces(page).header.waitFor();
    await page.evaluate(()=>localStorage.setItem('agistack.locale','zh-CN'));
    await page.reload();
    const streaming = page.waitForRequest(req=>req.method()==='GET' && new URL(req.url()).pathname===api+'/stream');
    await botSurfaces(page).header.click();
    const app=botSurfaces(page).app;
    await assertGuestBoundary(app);
    const rail=app.locator('.bt-sidebar');
    const button=(scope,name)=>scope.getByRole('button',{name,exact:true});
    const composer=app.locator('.bot-composer textarea');
    const panel=app.locator('.bot-inspector');
    const center=app.locator('.bt-inbox');
    const snapshot=()=>page.evaluate(async path=>(await fetch(path)).json(),api+'/snapshot');
    const controls=[];
    page.on('request',req=>{
      if(req.method()==='POST' && new URL(req.url()).pathname===api+'/control') controls.push(req.postDataJSON());
    });
    async function send(text) {
      await composer.fill(text);
      const [ack]=await Promise.all([
        page.waitForResponse(r=>new URL(r.url()).pathname===api+'/messages'),
        composer.press('Enter'),
      ]);
      assert.equal(ack.status(),202);
      return (await ack.json()).task_id;
    }
    await button(rail,reviewer).click();
    const stream = await streaming;
    assert.equal(stream.headers()['last-event-id'],new URL(stream.url()).searchParams.get('after'));
    assert.ok(stream.headers()['x-agistack-ui-lease']);
    const completed=await send(review);
    await app.locator('[role=log]').getByText(answer,{exact:true}).waitFor();
    await composer.fill(draft);
    await button(rail,author).click();
    const pending=await send(objective);
    await waitUntil(async()=>{
      const row=(await snapshot()).tasks.find(item=>item.task_id===pending);
      if(row && ['failed','waiting_input','unknown','completed'].includes(row.state))
        throw new Error('Expected approval, got '+row.state+' '+row.failure?.code+' '+row.result);
      return row?.state==='waiting_approval';
    },{label:'real proposed write',timeoutMs:15000});
    await button(app.locator('[role=log]'),'仅批准本次').waitFor();
    await button(panel,'动态').click();
    await panel.getByText(objective,{exact:true}).waitFor();
    await panel.getByText('写入文件 · '+report,{exact:true}).waitFor();
    assert.equal(await panel.getByText(review,{exact:true}).count(),0);
    const initial=await snapshot();
    const task=initial.tasks.find(item=>item.task_id===pending);
    assert.equal(task.state,'waiting_approval');
    assert.equal(initial.tasks.find(item=>item.task_id===completed).state,'completed');
    assert.ok(initial.activity_reads);
    const notice=panel.locator('.bot-feed').filter({hasText:objective});
    await button(notice,'标为已读').click();
    await notice.getByText('已读',{exact:true}).waitFor();
    assert.equal((await snapshot()).activity_reads[pending],task.revision);
    await capture('sidebar');
    await button(rail,'任务中心').click();
    const inboxItem=center.locator('.bt-inbox-item').filter({hasText:objective});
    await inboxItem.waitFor();
    await button(inboxItem,'仅批准本次').waitFor();
    assert.equal(await composer.count(),0);
    await capture('center');
    await center.locator('.bt-segmented button',{hasText:'全部任务'}).click();
    await center.getByText(objective,{exact:true}).waitFor();
    await center.getByText(review,{exact:true}).waitFor();
    await center.getByText(review,{exact:true}).click();
    await button(center,'查看对话').waitFor();
    await page.keyboard.press('Escape');
    await center.getByText(objective,{exact:true}).waitFor();
    const search=center.getByRole('searchbox');
    await search.fill(reviewer);
    await center.getByText(review,{exact:true}).waitFor();
    assert.equal(await center.getByText(objective,{exact:true}).count(),0);
    await search.clear();
    await center.getByText(objective,{exact:true}).click();
    await button(center,'仅批准本次').waitFor();
    await center.getByText('写入文件 · 默认工作区',{exact:true}).waitFor();
    assert.equal((await center.locator('.bot-write-preview').allTextContents()).join('\n'),content);
    await center.getByRole('list',{name:'最近动态'}).waitFor();
    await capture('detail');
    await button(center,'取消任务').click();
    await waitUntil(async()=>(await snapshot()).tasks.find(item=>item.task_id===pending)?.state==='cancelled',
      {label:'cancel only the selected operation',timeoutMs:15000});
    for (const path of projects) assert.equal(existsSync(join(path,report)),false);
    const cancels=controls.filter(c=>c.action==='cancel');
    assert.equal(cancels.length,1);
    assert.equal(cancels[0].task_id,pending);
    assert.equal(cancels[0].expected_revision,task.revision);
    await button(center,'查看对话').click();
    assert.equal(await button(rail,author).getAttribute('aria-current'),'true');
    await button(rail,reviewer).click();
    assert.equal(await composer.inputValue(),draft);
    await button(panel,'动态').click();
    await panel.getByText(review,{exact:true}).waitFor();
    assert.equal(await panel.getByText(objective,{exact:true}).count(),0);
    assert.equal((await snapshot()).tasks.find(item=>item.task_id===completed).state,'completed');
    await capture('draft');
    await composer.focus();
    await page.keyboard.press(process.platform==='darwin'?'Meta+,':'Control+,');
    const settings=page.getByTestId('settings-modal');
    await settings.waitFor();
    await page.keyboard.press('Escape');
    await settings.waitFor({state:'hidden'});
    assert.equal(await composer.inputValue(),draft);
    await waitUntil(()=>composer.evaluate(el=>el===document.activeElement),{label:'Bot composer focus',timeoutMs:3000});

    // Only the native OS dialog result is substituted. IPC still checks the
    // main renderer and the plugin must resolve the selection with the Host.
    await button(rail,author).click();
    await button(app,'Bot 设置').click();
    const config=app.getByRole('dialog',{name:'Bot 设置'});
    await button(config,'工作区与权限').click();
    await shell.evaluate(({dialog},path)=>{
      const original=dialog.showOpenDialog;
      dialog.showOpenDialog=async (...args)=>{
        dialog.showOpenDialog=original;
        if(!args.at(-1).properties.includes('openDirectory')) throw Error('Unexpected picker');
        return {canceled:false,filePaths:[path]};
      };
    },projects[1]);
    const [resolved]=await Promise.all([
      page.waitForResponse(r=>new URL(r.url()).pathname===api+'/directories' &&
        new URL(r.url()).searchParams.get('resolve')==='1'),
      button(config,'选择目录').click(),
    ]);
    assert.ok(resolved.ok());
    await config.locator('output').filter({hasText:projects[1]}).waitFor();
    await page.keyboard.press('Escape');
    const unsaved=app.getByRole('dialog',{name:'有未保存的更改'});
    await button(unsaved,'返回编辑').click();
    await config.locator('output').filter({hasText:projects[1]}).waitFor();
    await page.keyboard.press('Escape');
    await button(unsaved,'放弃更改').click();
    await config.waitFor({state:'detached'});
    assert.equal((await snapshot()).bots.find(bot=>bot.name===author).workspace,'.');
    await button(rail,reviewer).click();
    assert.equal(await composer.inputValue(),draft);

    await button(rail,'新建 Bot、群组或分组').click();
    await rail.getByRole('menuitem',{name:'新建 Bot',exact:true}).click();
    const create=app.getByRole('dialog',{name:'新建 Bot'});
    await create.getByLabel('名称',{exact:true}).fill(newcomer);
    assert.ok(await create.getByRole('checkbox',{name:'自主执行'}).isChecked());
    await capture('create');
    const resume=Promise.withResolvers();
    await page.route(url=>url.pathname===api+'/bots',async route=>{
      await resume.promise;
      await route.continue();
    },{times:1});
    try {
      await Promise.all([
        page.waitForRequest(req=>req.method()==='POST' && new URL(req.url()).pathname===api+'/bots'),
        button(create,'新建 Bot').click(),
      ]);
      await page.keyboard.press('Escape');
      assert.ok(await create.isVisible());
      assert.ok(await button(create,'新建 Bot').isDisabled());
      assert.equal(await unsaved.count(),0);
    } finally { resume.resolve(); }
    await app.locator('[role=log]').getByText(introduction,{exact:true}).waitFor();
    assert.equal((await snapshot()).bots.find(bot=>bot.name===newcomer).autonomous,true);

    const project=await send(select);
    const waiting=await waitUntil(async()=>{
      const row=(await snapshot()).tasks.find(item=>item.task_id===project);
      return row?.state==='waiting_input' && row.workspace_choices?.length && row;
    },{label:'host-provided workspace choices',timeoutMs:20000});
    assert.ok(waiting.workspace_choices.length>=2);
    const option=waiting.workspace_choices.find(o=>o.label.includes('release'));
    assert.ok(option);
    const choose=button(app.locator('[role=log]'),option.label);
    await choose.waitFor();
    await capture('workspace');
    await choose.click();
    const finished=await waitUntil(async()=>{
      const row=(await snapshot()).tasks.find(item=>item.task_id===project);
      return row?.revision!==waiting.revision && ['waiting_input','waiting_approval','completed','failed','unknown','cancelled'].includes(row?.state) && row;
    },{label:'real workspace listing and terminal task receipt',timeoutMs:25000});
    assert.equal(finished.state,'completed',JSON.stringify(finished.failure));
    assert.equal(finished.workspace,projects[1]);
    assert.ok(sawFile);
    await app.locator('[role=log]').getByText(confirmed,{exact:true}).waitFor();
    assert.deepEqual(controls.filter(c=>c.action==='select_workspace').map(c=>[c.task_id,c.expected_revision,c.text]),
      [[project,waiting.revision,option.id]]);
    await capture('listed');
    await shell.evaluate(({BrowserWindow})=>BrowserWindow.getAllWindows()[0].setContentSize(980,680));
    await page.waitForFunction(()=>window.innerWidth<1050);
    await button(panel,'动态').click();
    await panel.getByText(select,{exact:true}).click();
    await button(panel,'查看对话').waitFor();
    assert.ok(await panel.evaluate(el=>el.scrollWidth<=el.clientWidth));
    await capture('compact');
    const sent=[];
    page.on('request',request=>{
      if(request.method()==='POST' && new URL(request.url()).pathname===api+'/messages') sent.push(request.method());
    });
    await page.reload();
    await botSurfaces(page).header.click();
    await button(rail,reviewer).click();
    await waitUntil(async()=>await composer.inputValue()===draft,{label:'restored desktop draft'});
    await page.locator('dialog.standalone-view .host-panel-tools .host-bell').press('Escape');
    await app.waitFor({state:'detached'});
    await botSurfaces(page).header.click();
    await button(rail,reviewer).click();
    await waitUntil(async()=>await composer.inputValue()===draft,{label:'draft after closing from host toolbar'});
    assert.deepEqual(sent,[],'reopening a draft must not send it');
  });
