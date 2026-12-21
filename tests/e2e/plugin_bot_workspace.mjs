// A real signed desktop runtime with an isolated registry. Only the model is scripted.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {mkdirSync, readFileSync, realpathSync, writeFileSync, existsSync} from 'node:fs';
import {join} from 'node:path';
import test from 'node:test';
import {waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {signedPackages} from './lib/signed_packages.mjs';

const bot = '/api/v1/p/agistack.bot';
const registry = '/api/v1/p/agistack.dev-workspace/workspace';
const decide = args => ({toolCalls:[{id:randomUUID(), name:'bot_decide', arguments:args}]});
const answer = text => decide({action:'answer',text,verified:true,verification:'Verified the result of the last operation'});
const context = body => {
  const content = body.messages.find(m => m.role === 'user').content;
  return JSON.parse(Array.isArray(content) ? content[0].text : content);
};

test('name-only autonomous Bot binds one of two authorized checkouts for list, write and read across a switch and restart',
  {timeout:600000}, async t => {
    const kit = signedPackages();
    const mock = await startMockLlm();
    const first = realpathSync(kit.options.workspaceDir);
    const second = join(realpathSync(kit.stage),'second-project');
    mkdirSync(second);
    const marker = 'second-' + randomUUID();
    const name = 'report.txt';
    writeFileSync(join(first,'probe.txt'),'other project');
    writeFileSync(join(second,'probe.txt'),marker);
    const options = {...kit.options,skipDefaultPlugins:true,allowedWorkspaceRoots:[first,second]};
    let host;
    t.after(async () => {
      await host?.stop({keepDirs:true});
      await mock.close();
      kit.cleanup();
    });
    host = await startHost(options);
    const get = path => host.json('GET',path);
    const post = (path,json) => host.json('POST',path,{json});
    await kit.install(host,['llm-router','agent-runtime','dev-workspace','tools-workspace','plan-todo','bot']);
    assert.ok((await host.configureMockLlm(mock)).ok);
    const current = await get(registry);
    const profile = await post(registry+'/switch',{revision:current.revision,path:second});
    const saved = await post(bot+'/bots',{name:'Release reviewer'});
    assert.equal(saved.autonomous,true);
    const send = text => post(bot+'/messages',{conversation_id:'bot:'+saved.id,message_id:randomUUID(),text});
    const task = async id => (await get(bot+'/snapshot')).tasks.find(t => t.task_id===id);
    const stop = id => waitUntil(async()=>{
      const row = await task(id);
      return row && ['completed','waiting_approval','unknown','failed','waiting_input','cancelled'].includes(row.state) && row;
    },{timeoutMs:25000,label:'autonomous task at a durable boundary'});

    // Select by an opaque model-visible ID. No raw directory or tool grant from the client.
    const calls=[];
    mock.enqueueScript(({body})=>{
      const ctx=context(body);
      calls.push(ctx.workspaces?.map(entry=>entry.label));
      const entry = ctx.workspaces?.find(w=>w.label.includes('second-project'));
      return decide({action:'select_workspace',workspace_id:entry?.id??'ask',text:'Use the requested project'});
    });
    mock.enqueueScript(async ({body})=>{
      calls.push(context(body).tools.map(t => t.name));
      await post(registry+'/switch',{revision:profile.revision,path:first});
      return decide({action:'tool',work_scope:'other',tool:'list',arguments:{path:'.'},text:'Checking files'});
    });
    mock.enqueueScript(({body})=>{
      calls.push(JSON.stringify(body.messages).includes('probe.txt'));
      return decide({action:'tool',tool:'read',arguments:{path:'probe.txt'},text:'Reading the selected project'});
    });
    mock.enqueueScript(({body})=>{
      calls.push(JSON.stringify(body.messages).includes(marker));
      return decide({action:'tool',tool:'write',arguments:{path:name,content:'verified'},text:'Writing report'});
    });
    // macOS desktop uses the client's Seatbelt sandbox even without a Docker daemon.
    const terminal = process.platform === 'darwin';
    if (terminal) mock.enqueueTurn(decide({action:'tool',tool:'bash',
      arguments:{command:'cat probe.txt > terminal-proof.txt'},text:'Verifying the terminal workspace'}));
    // Verification needs the directory and read results together, even after
    // a subsequent write. With just the latest receipt the model can keep
    // requesting earlier evidence and never see both returns in one turn.
    let compared = false;
    mock.enqueueScript(({body})=>{
      const rows = context(body).updates.filter(v=>v.source==='tool');
      compared = rows.some(v=>v.tool==='list' && v.text?.includes('probe.txt'))
        && rows.some(v=>v.tool==='read' && v.text?.includes(marker))
        && rows.some(v=>v.tool==='write' && v.text && !v.truncated);
      return answer('Verified the report');
    });
    const receipt=await send('Read probe.txt in second-project and write report.txt');
    const result=await stop(receipt.task_id);
    assert.equal(result.state,'completed',JSON.stringify({calls,problem:result.failure,reason:result.result}));
    assert.ok(calls[0].length>=2 && ['list','read','write'].every(t=>calls[1].includes(t)));
    assert.deepEqual(calls.slice(2),[true,true]);
    assert.ok(compared,'the same verification turn received list, read and write results');
    assert.equal(result.workspace,second);
    assert.equal(readFileSync(join(second,name),'utf8'),'verified');
    assert.equal(existsSync(join(first,name)),false);
    if (terminal) {
      assert.ok(calls[1].includes('bash'));
      assert.equal(readFileSync(join(second,'terminal-proof.txt'),'utf8'),marker);
      assert.equal(existsSync(join(first,'terminal-proof.txt')),false);
    }
    assert.equal((await get(registry)).current_root,first);

    mock.enqueueTurn(decide({action:'select_workspace',workspace_id:'ask',text:'Which project?'}));
    const pending=await send('Read the report in my project');
    const waiting=await stop(pending.task_id);
    assert.equal(waiting.state,'waiting_input');
    const selected=waiting.workspace_choices.find(w=>w.label.includes('second-project'));
    assert.ok(selected);
    await host.stop({keepDirs:true});
    host=await startHost(options);
    assert.ok((await host.configureMockLlm(mock)).ok);
    assert.equal((await task(receipt.task_id)).workspace,second);
    mock.enqueueTurn(decide({action:'tool',work_scope:'other',tool:'read',arguments:{path:name},text:'Reading report'}));
    let readBack=false;
    mock.enqueueScript(({body})=>{
      readBack=JSON.stringify(body.messages).includes('verified');
      return answer('Report checked');
    });
    const control={action:'select_workspace',task_id:pending.task_id,text:selected.id,
      expected_revision:waiting.revision,operation_id:randomUUID()};
    await post(bot+'/control',control);
    const finished=await stop(pending.task_id);
    assert.equal(finished.state,'completed',JSON.stringify(finished.failure));
    assert.ok(readBack);
    assert.equal(finished.workspace,second);
  });
