// Real PTYs, signed independent releases, model-driven calls and nested QuickJS.
import assert from 'node:assert/strict';
import {mkdirSync,readFileSync,realpathSync,writeFileSync} from 'node:fs';
import {join} from 'node:path';
import test from 'node:test';
import {waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {extractToolResultText,findToolResults,installLocalPluginAndWait,waitForPendingApproval} from './lib/scenario_helpers.mjs';
import {signedPackages} from './lib/signed_packages.mjs';
import {release} from './lib/stream_upgrade.mjs';
import {connectRawWs} from './lib/ws_client.mjs';

const api='/api/v1/p/agistack.';
const workspace=api+'dev-workspace';
const terminals=workspace+'/terminals';
const session=id=>api+'agent-runtime/sessions/'+id;
const policy='backend/src/policy.rs';

test('signed workspace upgrades keep the original PTY, mounted assets and nested tool grants',{timeout:900000},async t=>{
  const kit=signedPackages();
  const mock=await startMockLlm();
  let host;
  const sockets=[];
  t.after(async()=>{
    for (const socket of sockets) await socket.close();
    await host?.stop();
    await mock.close();
    kit.cleanup();
  });
  const publisher=(id,source,target)=>release(kit,id,[[policy,source,target]],id==='skills-rules');
  const ptc=publisher('ptc-wasm','OUTPUT_PREFIX: &str = ""','OUTPUT_PREFIX: &str = "ptc2-"');
  const skills=publisher('skills-rules','SKILL_PREFIX: &str = ""','SKILL_PREFIX: &str = "skills2-"');
  const dev=publisher('dev-workspace','DEFAULT_COLS: u16 = 100','DEFAULT_COLS: u16 = 132');
  const tools=publisher('tools-workspace','READ_PREFIX: &str = ""','READ_PREFIX: &str = "[V2] "');
  kit.pack('llm-router');
  kit.pack('agent-runtime');

  const assets=version=>{
    const dir=join(kit.stage,'asset-'+version);
    for(const part of ['locale','skills/coexist','rules']) mkdirSync(join(dir,part),{recursive:true});
    for(const language of ['en','zh-CN']) writeFileSync(join(dir,'locale',language+'.json'),
      JSON.stringify({meta:{title:'Coexist',description:'Task-specific materials'},ui:{}}));
    writeFileSync(join(dir,'skills/coexist/SKILL.md'),'---\nname: coexist\ndescription: mounted '+version+'\n---\nasset-'+version);
    writeFileSync(join(dir,'rules/team.md'),'rule-'+version);
    writeFileSync(join(dir,'agistack-plugin.toml'),`
schema_version = "2.1"
id = "test.materials"
name = "Coexist"
version = "1.0.${version}"
[runtime]
kind = "declarative"
parallel = true
[permissions]
required = ["event:request:skills.*","event:request:rules.*"]
[assets]
skills_dir = "skills"
rules_dir = "rules"
`);
    return kit.pack('materials',dir,{cacheKey:'materials-'+version});
  };
  const packages=[assets(1),assets(2)];
  const root=kit.options.workspaceDir;
  const other=join(kit.stage,'second');
  mkdirSync(other);
  for(const [dir,version] of [[root,'alpha'],[other,'beta']]){
    writeFileSync(join(dir,'probe.txt'),version+'-content\n');
    writeFileSync(join(dir,'target.txt'),version+'-original\n');
  }
  const disabled=join(root,'.agents/skills/disabled');
  mkdirSync(disabled,{recursive:true});
  writeFileSync(join(disabled,'SKILL.md'),'---\nname: disabled\ndescription: disabled-probe\n---\noptional');
  host=await startHost(kit.options);
  const pid=host.child.pid;
  kit.trust(host.dataDir,host.profile);
  const get=url=>host.json('GET',url);
  const post=(url,json)=>host.json('POST',url,{json});
  const publish=async pkg=>{
    const task=await installLocalPluginAndWait(host,pkg,{acceptRisk:false});
    assert.equal(task.status,'done',pkg+' '+task.error);
    assert.equal(task.needs_restart,false);
    assert.equal(host.child.pid,pid);
  };
  const rollback=async id=>{
    const url='/api/v1/plugins/'+id;
    const {revision}=await get(url+'/release');
    const {id:job}=await post(url+'/rollback/'+revision);
    const task=await host.pollPluginTask(job);
    assert.equal(task.status,'done',task.error);
    assert.equal(task.needs_restart,false);
    assert.equal(host.child.pid,pid);
  };
  for(const pkg of [dev[0],tools[0],skills[2],ptc[0]]) await publish(pkg);
  await publish(packages[0]);
  await kit.install(host,['llm-router','agent-runtime']);
  assert.equal((await host.configureMockLlm(mock)).ok,true);
  const resources=api+'skills-rules';
  await host.json('PUT',resources+'/skills/disabled',{json:{enabled:false}});
  const preset=preset=>host.json('PUT',api+'agent-runtime/permissions',{json:{preset}});
  const program={source:`const doc=await tools.load_skill({name:"coexist"});
    const data=await tools.read({path:"probe.txt"});
    return JSON.stringify([doc,data]);`,allowed_tools:['load_skill','read']};
  const start=async(id,name,args,wait=false)=>{
    await host.createSession({session_id:id,title:id});
    mock.enqueueTurn({toolCalls:[{id,name,arguments:args}]});
    if (!wait) mock.enqueueTurn({text:id+' done'});
    const pending=host.request('POST',session(id)+'/messages',{json:{message:'run '+id},timeoutMs:90000});
    if (wait) {
      const [item]=await waitForPendingApproval(host,id,{timeoutMs:10000});
      assert.equal(item.call_id,id);
    }
    return async()=>{
      if(wait){
        mock.enqueueTurn({text:id+' done'});
        await post(session(id)+'/approvals/'+id,{decision:'approve_once'});
      }
      const response=await pending;
      assert.equal(response.status,200);
      const rows=await get(session(id)+'/events');
      const results=findToolResults(rows,id);
      assert.equal(results.length,1,id+' duplicate or missing');
      assert.equal(results[0].is_error,false,JSON.stringify(results[0]).slice(0,500));
      return extractToolResultText(results[0]);
    };
  };
  await preset('workspace_write');
  const beforeMigration=await start('before-migration','run_code',program,true);
  const denied=await installLocalPluginAndWait(host,skills[0],{acceptRisk:false});
  assert.equal(denied.status,'failed');
  assert.match(denied.error,/additional permissions/);
  const review=await post('/api/v1/plugins/inspect',{spec:skills[0]});
  assert.match(review.ui_module_migration,/^[0-9a-f]{64}$/);
  const approve=async key=>{
    const job=await post('/api/v1/plugins/install',{spec:skills[0],expected_sha256:review.package_sha256,
      ui_module_migration:key});
    return host.pollPluginTask(job.id);
  };
  assert.equal((await approve('0'.repeat(64))).status,'failed');
  const migration=await approve(review.ui_module_migration);
  assert.equal(migration.status,'done',migration.error);
  assert.equal(migration.needs_restart,false);
  const legacyOutput=await beforeMigration();
  assert.match(legacyOutput,/asset-1/);
  assert.match(legacyOutput,/alpha-content/);
  await preset('full_access');
  const checkCatalog=async version=>{
    const list=await get(api+'skills-rules/skills');
    assert.deepEqual(list.filter(s=>s.name==='coexist').map(s=>s.description),['mounted '+version]);
    assert.equal(list.find(s=>s.name==='disabled')?.enabled,false,'disabled skill stayed disabled');
    const rules=await get(resources+'/rules');
    assert.ok(rules.some(r=>r.path.includes('team.md')));
    const counts=await post(resources+'/reload',{});
    assert.equal(counts.skills_count,list.length);
    assert.equal(counts.rules_count,rules.length);
  };
  await checkCatalog(1);
  const open=async(id,cols)=>{
    await host.createSession({session_id:id,title:id});
    const term=await post(terminals,{session_id:id});
    assert.equal(term.cols,cols);
    const connect=async()=>{
      const socket=await connectRawWs(host.wsUrl+workspace+'/ws/terminals/'+term.terminal_id+'?session_id='+id,
        {headers:host.authHeaders()});
      sockets.push(socket);
      return socket;
    };
    return {term,connect,socket:await connect()};
  };
  const send=async(socket,cmd,expected)=>{
    socket.sendJson({type:'input',data:cmd+'\r'});
    await socket.waitForJson(f=>f.type==='output' && f.data.includes(expected),10000);
  };
  const a=await open('shell-a',100);
  await send(a.socket,'export SAVED=outer; echo "$SAVED-1"','outer-1');
  await publish(dev[1]);
  await send(a.socket,'echo "$SAVED-2"','outer-2');
  await a.socket.close();
  const restored=await a.connect();
  await send(restored,'echo "$SAVED-3"','outer-3');
  const b=await open('shell-b',132);
  await send(b.socket,'stty size',' 132');
  await rollback('agistack.dev-workspace');
  const c=await open('shell-c',100);
  await send(c.socket,'stty size',' 100');
  await send(b.socket,'stty size',' 132');
  assert.equal((await host.request('DELETE',terminals+'/'+a.term.terminal_id+'?session_id=shell-b')).status,404);
  assert.equal((await host.json('DELETE',session('shell-a'))).deleted,true);
  await waitUntil(()=>restored.isClosed(),{timeoutMs:5000,label:'deleted PTY'});
  await send(b.socket,'echo "still-$((3+4))"','still-7');

  const verify=async(id,{read=false,code=false,skill=false,asset=1}={},wait=false)=>{
    const output=await (await start(id,'run_code',program,wait))();
    const prompt=JSON.stringify(mock.requests.filter(r=>r.body?.messages).at(-1).body.messages);
    assert.doesNotMatch(prompt,/disabled-probe/);
    assert.ok(prompt.includes('rule-'+asset),id);
    assert.ok(!prompt.includes('rule-'+(3-asset)),id);
    assert.ok(output.includes('asset-'+asset),id);
    assert.match(output,/alpha-content/);
    assert.equal(output.includes('ptc2-'),code,id);
    assert.equal(output.includes('skills2-asset-'+asset),skill,id);
    assert.equal(/\[V2\] (?:1: )?alpha-content/.test(output),read,id);
  };
  await verify('baseline');
  await preset('workspace_write');
  const waiting=await start('waiting','run_code',program,true);
  const write=await start('writing','bash',{command:'printf approved > target.txt'},true);
  // Change only one policy between executions of this identical nested call.
  await publish(tools[1]);
  await verify('new-read',{read:true},true);
  await publish(ptc[1]);
  await verify('new-code',{read:true,code:true},true);
  const policies={read:true,code:true,skill:true};
  await publish(skills[1]);
  await verify('new-skill',policies,true);
  await publish(packages[1]);
  await checkCatalog(2);
  // The original approvals still own V1. A V2 program must already see
  // its own policy, resources and callback result under the same principal.
  await verify('concurrent',{...policies,asset:2},true);
  const old=await waiting();
  assert.match(old,/asset-1/);
  assert.match(old,/alpha-content/);
  assert.doesNotMatch(old,/ptc2-|skills2-|asset-2|\[V2\]/);
  const current=await get(workspace+'/workspace');
  const switched=await post(workspace+'/workspace/switch',{revision:current.revision,path:other});
  assert.equal(switched.current_root,realpathSync(other));
  await write();
  assert.equal(readFileSync(join(root,'target.txt'),'utf8'),'approved');
  assert.equal(readFileSync(join(other,'target.txt'),'utf8'),'beta-original\n');
  await preset('full_access');
  await post(workspace+'/workspace/switch',{revision:switched.revision,path:root});
  await verify('after-retirement',{...policies,asset:2});
  await checkCatalog(2);
  await rollback('test.materials');
  await checkCatalog(1);
  await verify('restored-assets',policies);
  await rollback('agistack.skills-rules');
  await checkCatalog(1);
  await verify('restored-skill',{read:true,code:true});
  await rollback('agistack.ptc-wasm');
  await verify('restored-code',{read:true});
  await rollback('agistack.tools-workspace');
  await verify('restored-read');
  assert.equal(readFileSync(join(root,'target.txt'),'utf8'),'approved');
  assert.equal(host.child.pid,pid);
});
