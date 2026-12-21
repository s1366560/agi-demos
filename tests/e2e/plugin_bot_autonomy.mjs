// Real signed Bot, Agent bridge and Plan-Todo packages. Only model decisions are scripted.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {existsSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import test from 'node:test';
import {waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {provisionTenantActors, startCloudWithSuperadmin} from './lib/scenario_helpers.mjs';
import {signedPackages} from './lib/signed_packages.mjs';

const bot = '/api/v1/p/agistack.bot';
const client = 'agent:default';
const decide = args => ({toolCalls:[{id:randomUUID(),name:'bot_decide',arguments:args}]});
const answer = text => decide({action:'answer',text,verified:true,verification:'Checked incoming receipts'});
const assignment = (target, objective) => ({target,objective,excerpts:[objective]});
const address = definition => 'bot:'+definition.id;
const request = (definition,text) => ({message_id:randomUUID(),conversation_id:address(definition),text});

test('signed autonomous Bots discover each other and aggregate live private Agent receipts',
  {timeout:600000}, async t => {
    const kit = signedPackages();
    const mock = await startMockLlm();
    let host;
    t.after(async () => {
      await host?.stop({keepDirs:true});
      await mock.close();
      kit.cleanup();
    });
    host = await startHost({...kit.options,skipDefaultPlugins:true});
    await kit.install(host,['llm-router','agent-runtime','plan-todo','tools-workspace','bot','bot-agent-bridge']);
    assert.equal((await host.configureMockLlm(mock)).ok,true);
    const post = (path,json) => host.json('POST',bot+path,{json});
    const snapshot = () => host.json('GET',bot+'/snapshot');
    const first = await post('/bots',{name:'Editor'});
    const second = await post('/bots',{name:'Reviewer'});
    assert.equal(first.autonomous,true);
    assert.equal(second.autonomous,true);
    const plans = new Map();
    const prompts = new Map();
    const reviews = new Map();
    // The marker is present only in the private Agent's write. Verify it at
    // the subsequent read result, never by searching the entire transcript.
    const marker = 'private-'+randomUUID();
    const hiddenFile = 'workspace-'+randomUUID();
    const terminalFile = 'terminal-'+randomUUID();
    writeFileSync(join(kit.options.workspaceDir,hiddenFile),'must stay outside the unbound session');
    const catalog = new Set();
    const agentCalls = [];
    mock.setDefaultTurn(({body}) => {
      const tools = body.tools?.map(t=>t.function?.name) || [];
      if (tools.includes('bot_decide')) {
        const content = body.messages.find(m=>m.role==='user').content;
        const ctx = JSON.parse(typeof content==='string' ? content : content[0].text);
        if (ctx.observe) return decide({action:'wait',text:''});
        if (ctx.request_source==='delegation') return answer(ctx.identity.name+' checked '+ctx.request);
        if (ctx.reviews?.length) {
          reviews.set(ctx.request,ctx.reviews);
          return answer(ctx.reviews.map(r=>r.evidence).join(' and '));
        }
        prompts.set(ctx.request,ctx.targets.map(t=>t.target));
        return decide(plans.get(ctx.request));
      }
      for (const name of tools) catalog.add(name);
      agentCalls.push(body.messages.filter(m=>m.role==='tool'));
      if (agentCalls.length===1) return {toolCalls:[
        {id:'unbound-list',name:'list',arguments:{path:'.'}},
        {id:'unbound-bash',name:'bash',arguments:{command:'touch '+terminalFile}},
      ]};
      if (agentCalls.length===2) return {toolCalls:[{
        id:'write-item',name:'todo_write',arguments:{items:[{id:'one',content:marker,status:'pending'}]},
      }]};
      if (agentCalls.length===3) return {toolCalls:[{id:'read-item',name:'todo_read',arguments:{}}]};
      return {text:'Client checked checklist'};
    });
    const run = async (sender,action,assignments,expected='completed') => {
      const text = assignments.map(a=>a.objective).join(' and ');
      plans.set(text,{action,text:'Requesting review',assignments});
      const message = request(sender,text);
      const receipt = await post('/messages',message);
      const rootId = receipt.task_id;
      const {root,tasks,events} = await waitUntil(async () => {
        const page = await snapshot();
        const tasks = page.tasks.filter(row=>row.root_task_id===rootId);
        const root = tasks.find(row=>row.task_id===rootId);
        if (['completed','failed','cancelled','waiting_input','waiting_approval','unknown'].includes(root?.state))
          return {root,tasks,events:page.messages.filter(row=>row.root_task_id===rootId)};
      },{timeoutMs:30000,label:action+' from '+sender.name});
      assert.equal(root.state,expected,JSON.stringify(tasks.map(r=>[r.target,r.state,r.failure?.code,r.result])));
      assert.deepEqual(await post('/messages',message),receipt);
      const targets = prompts.get(text);
      assert.ok(targets && !targets.includes(address(sender)));
      if (expected==='failed') {
        assert.equal(tasks.length,1);
        assert.ok(!targets.includes(assignments[0].target));
        return;
      }
      assert.equal(tasks.length,assignments.length+1);
      assert.equal(root.required_reviews,assignments.length);
      assert.equal(root.satisfied_reviews,assignments.length);
      for (const {target} of assignments) {
        assert.ok(targets.includes(target));
        const child = tasks.find(r=>r.target===target);
        assert.equal(child?.state,'completed');
        assert.equal(child.parent_task_id,rootId);
        assert.ok(events.some(e=>e.task_id===child.task_id && e.from===address(sender)
          && e.to===target && e.type===(action==='message' ? 'message.send' : 'task.delegate')));
        const received = reviews.get(text).find(row=>row.task_id===child.task_id);
        assert.ok(received?.has_result && received.required);
        assert.equal(received.evidence,child.result);
        assert.ok(root.result.includes(child.result));
      }
    };
    // The older Bot also discovers the newer Bot, without saving either definition again.
    await run(first,'message',[assignment(address(second),'Check wording')]);
    await run(second,'delegate',[
      assignment(address(first),'Check grammar'),assignment(client,'Check checklist'),
    ]);
    assert.ok(catalog.has('todo_write') && catalog.has('todo_read'),JSON.stringify({
      catalog:[...catalog],calls:agentCalls.at(-1)?.map(entry=>entry.tool_call_id),
    }));
    for (const name of ['read','list','glob','grep','write','edit','patch','worktree','bash']) {
      assert.ok(!catalog.has(name),'an unbound Agent cannot use '+name);
    }
    for (const id of ['unbound-list','unbound-bash']) {
      const blocked = agentCalls.at(-1).find(r=>r.tool_call_id===id);
      assert.ok(blocked && !JSON.stringify(blocked.content).includes(hiddenFile));
      assert.match(JSON.stringify(blocked.content),/unknown or undeclared tool|UNKNOWN_TOOL/i);
    }
    assert.ok(!existsSync(join(kit.options.workspaceDir,terminalFile)));
    const read = agentCalls.at(-1).find(r=>r.tool_call_id==='read-item');
    assert.ok(JSON.stringify(read?.content ?? '').includes(marker),'the signed Plan-Todo plugin returned the item');
    assert.ok(!JSON.stringify(await snapshot()).includes(marker),'private Agent transcript stays private');
    // Even the desktop owner cannot retrieve the private session's document
    // over the normal HTTP route with its exact, real session ID.
    const db = new DatabaseSync(join(kit.options.dataDir,'agistack.db'),{readOnly:true});
    try {
      const rows = db.prepare("SELECT session_id FROM session_headers WHERE visibility<>''").all();
      assert.equal(rows.length,1);
      const id = encodeURIComponent(rows[0].session_id);
      const direct = await host.request('GET','/api/v1/p/agistack.plan-todo/sessions/'+id+'/todos');
      assert.equal(direct.status,404);
    } finally {
      db.close();
    }
    await post('/bots',{...second,disabled:true});
    // Even a stale recipient ID supplied by the model cannot create a child.
    await run(first,'message',[assignment(address(second),'Check after revocation')],'failed');

    await t.test('same-tenant accounts cannot address each other’s Bots',async child => {
      const {host:cloud,adminAuth} = await startCloudWithSuperadmin(child,{
        adminPassword:randomUUID()+'!Aa',hostOpts:{env:kit.options.env},
      });
      await kit.install(cloud,['llm-router','bot'],adminAuth);
      const {owner,member} = await provisionTenantActors(cloud,adminAuth,{tenantId:'bot-team',tenantName:'Bot Team'});
      const create = auth => cloud.json('POST',bot+'/bots',{auth,json:{name:'Private'}});
      const a = await create(owner.auth);
      const b = await create(member.auth);
      for (const [auth,mine,other] of [[owner.auth,a,b],[member.auth,b,a]]) {
        const result = await cloud.request('POST',bot+'/messages',{auth,json:request(other,'Foreign bot')});
        assert.ok([400,403,404].includes(result.status),String(result.status));
        const page = await cloud.json('GET',bot+'/snapshot',{auth});
        assert.deepEqual(page.bots.map(row=>row.id),[mine.id]);
        assert.equal(page.tasks.length,0);
        assert.equal(page.messages.length,0);
      }
    });
  });
