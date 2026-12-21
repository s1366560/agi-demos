// Test the installed packages and child processes through the public Desktop API.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {copyFileSync, cpSync, existsSync, mkdirSync, readFileSync, realpathSync, renameSync, truncateSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
import test from 'node:test';
import {randomSecret, waitUntil} from './lib/env.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockBrowserBridgeServer, writeMockAnnotatedMcpServer} from './lib/mcp_stdio.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {extractToolResultText, findToolResults, installLocalPluginAndWait} from './lib/scenario_helpers.mjs';
import {signedPackages} from './lib/signed_packages.mjs';
import {connectRawWs} from './lib/ws_client.mjs';

const api = '/api/v1/p/agistack.';
const workspace = api + 'dev-workspace';
const servers = api + 'mcp/servers';
const memories = api + 'memory-graph/memories';
const graph = api + 'memory-graph/graph';
const distill = api + 'memory-graph/distill/';

test('signed LSP replacements preserve disable, active connections and rollback', async t => {
  const kit = signedPackages();
  const options = {...kit.options, skipDefaultPlugins:true};
  const clangd = process.env.AGISTACK_TEST_CLANGD || '/usr/bin/clangd';
  project(options.workspaceDir,'upgrade');
  Object.assign(options.env,{
    AGISTACK_LSP_COMMAND: existsSync(clangd) ? clangd : undefined,
    AGISTACK_LSP_LANGUAGE:'c', AGISTACK_LSP_ARGS:undefined,
  });
  const id = 'agistack.lsp';
  const control = '/api/v1/plugins/' + id;
  const feed = join(kit.stage,'current.agipkg');
  let host;
  t.after(async () => { await host?.stop(); kit.cleanup(); });
  function publish(version, extra = '') {
    const source = join(kit.stage, version);
    cpSync(join('plugins', id), source, {recursive:true});
    const path = join(source, 'agistack-plugin.toml');
    const text = readFileSync(path,'utf8').replace(/^version = ".*"$/m, 'version = "'+version+'"');
    writeFileSync(path,text.replace('transport = "stdio"', 'transport = "stdio"\n'+extra));
    return kit.pack('lsp',source);
  }
  const first = publish('1.0.0');
  const next = publish('1.1.0');
  // Changing language is legal. Attempt to bypass the leased root instead.
  const incompatible = publish('1.2.0','args = ["--workspace", "/"]');
  host = await startHost(options);
  await kit.install(host,['dev-workspace','mcp']);
  copyFileSync(first,feed);
  const installed = await installLocalPluginAndWait(host,feed,{acceptRisk:false});
  assert.equal(installed.status,'done',installed.error);
  async function update(archive, flags = {}, expected = 'done') {
    copyFileSync(archive,feed);
    const job = await host.json('POST',control+'/update',{json:flags});
    const result = await host.pollPluginTask(job.id);
    assert.equal(result.status,expected,result.error);
    return result;
  }
  const toggle = enabled => host.json('POST',control+'/toggle',{json:{enabled,cascade:false}});
  async function check(version,enabled) {
    const item = (await host.json('GET','/api/v1/plugins')).plugins.find(p=>p.id===id);
    assert.equal(item.version,version);
    assert.equal(item.enabled,enabled);
    const res = await host.request('GET',api+'lsp/status');
    assert.equal(res.status,enabled ? 200 : 503);
    if (enabled) assert.equal(res.json.connected,true,JSON.stringify(res.json));
    const live = (await host.json('GET',servers)).filter(s=>s.name==='agistack_lsp');
    assert.equal(live.length,enabled ? 1 : 0);
  }
  await check('1.0.0',true);
  await toggle(false);
  await check('1.0.0',false);
  await update(next);
  await check('1.1.0',false);
  await update(next,{force:true});
  await check('1.1.0',false);
  await update(first,{allow_downgrade:true});
  await check('1.0.0',false);
  await host.stop({keepDirs:true});
  host = await startHost(options);
  await check('1.0.0',false);
  await toggle(true);
  await check('1.0.0',true);
  await update(next);
  await check('1.1.0',true);
  const failed = await update(incompatible,{},'failed');
  assert.match(failed.error,/rolled back/);
  await check('1.1.0',true);
  if (existsSync(clangd)) {
    const mock = await startMockLlm();
    t.after(()=>mock.close());
    await kit.install(host,['llm-router','agent-runtime']);
    await host.configureMockLlm(mock);
    const {session_id} = await host.createSession({title:'LSP after rollback'});
    const session = api+'agent-runtime/sessions/'+session_id;
    mock.enqueueTurns([{toolCalls:[{id:'lookup', name:'mcp__agistack_lsp__lsp',
      arguments:{operation:'goToDefinition',file_path:'main.c',line:2,character:23},
    }]},{text:'done'}]);
    await host.json('POST',session+'/messages',{json:{message:'Find definition'}});
    const events = await host.json('GET',session+'/events');
    const [found] = findToolResults(events,'lookup');
    assert.equal(found?.is_error,false,JSON.stringify(found));
    assert.match(extractToolResultText(found),/\/workspace\/main\.c/);
  } else t.diagnostic('No clangd available for a definition lookup');
});

async function unavailableDistillation(host, sessionId) {
  const result = await host.request('POST',distill+sessionId,{json:{}});
  assert.equal(result.status,503,result.text);
  assert.equal(result.json.code,'agent_unavailable');
  assert.equal(result.json.capability,'agent.session.distill');
  assert.match(result.json.error,/Agent Runtime/);
}

async function distillSession(host, mock) {
  const {session_id} = await host.createSession({title:'memory distillation'});
  const content = 'Alpha uses clangd.';
  mock.enqueueTurns([
    {text:'Acknowledged'},
    {toolCalls:[
      {id:'distill-memory',name:'memory_save',arguments:{title:'Alpha',content}},
      {id:'distill-edge',name:'graph_upsert',arguments:{source:'Alpha',relation:'uses',target:'clangd',fact:content}},
    ]},
    {toolCalls:[{id:'distill-skip',name:'skip_distillation',arguments:{rationale:'Already saved'}}]},
  ]);
  await host.json('POST',api+'agent-runtime/sessions/'+session_id+'/messages',{json:{message:content}});
  const outcome = await host.json('POST',distill+session_id,{json:{}});
  assert.equal(outcome.session_id,session_id);
  assert.equal(outcome.memories_saved,1,JSON.stringify(outcome));
  assert.equal(outcome.graph_edges_upserted,1,JSON.stringify(outcome));
  assert.equal(outcome.skipped,false);
  assert.ok(outcome.rationale);
  assert.ok(Number.isInteger(outcome.latency_ms) && outcome.latency_ms >= 0);
  const items = await host.json('GET',memories);
  assert.ok(items.some(item => item.content === content));
  const slice = await host.json('GET',graph);
  assert.ok(slice.nodes.some(node => node.name === 'Alpha'));
  assert.ok(slice.edges.some(edge => edge.fact === content));
  const skipped = await host.json('POST',distill+session_id,{json:{}});
  assert.equal(skipped.skipped,true);
  assert.equal(skipped.rationale,'Already saved');
  assert.equal(skipped.memories_saved,0);
  assert.equal(skipped.graph_edges_upserted,0);
  assert.equal((await host.json('GET',memories)).length,items.length);
  return {session_id,slice};
}

function project(root, name) {
  const skill = join(root,'.agents','skills',name);
  mkdirSync(skill,{recursive:true});
  writeFileSync(join(skill,'SKILL.md'), '# '+name+'\n');
  writeFileSync(join(root,'AGENTS.md'), 'Project '+name+'\n');
  writeFileSync(join(root,'main.c'), 'int answer = 42;\nint main() { return answer; }\n');
  writeFileSync(join(root,'probe.txt'), name+'-result\n');
}

async function catalogCapacity(host, root, revision) {
  const base = api+'skills-rules/';
  const existingSkills = (await host.json('GET', base + 'skills')).length;
  assert.ok(existingSkills >= 1);
  const skillRoot = join(root,'.agents/skills');
  const rules = join(root,'.agistack/rules');
  mkdirSync(rules,{recursive:true});
  for (let i=0;i<130;i++) {
    const dir = join(skillRoot,'sample-'+i);
    mkdirSync(dir);
    writeFileSync(join(dir,'SKILL.md'),'Example '+i);
  }
  for (let i=0;i<505;i++) writeFileSync(join(rules,i+'.md'),'Rule '+i);
  mkdirSync(join(skillRoot,'too-big'));
  const big = join(skillRoot,'too-big','SKILL.md');
  writeFileSync(big,'oversized');
  truncateSync(big,16*1024*1024);
  writeFileSync(join(rules,'broken.md'),Buffer.from([255]));
  writeFileSync(join(rules,'long.md'),'中'.repeat(12000));
  await host.json('POST',base+'reload',{json:{}});
  async function pages(endpoint,total,scan) {
    const names = new Set();
    let cursor, firstCursor;
    do {
      const page = await host.json('GET',base+endpoint,{query:{limit:50,cursor}});
      assert.equal(page.revision,revision);
      assert.equal(page.total,total);
      assert.deepEqual(page.scan,scan);
      assert.ok(page.items.length > 0 && page.items.length <= 50);
      for (const item of page.items) {
        assert.equal(names.has(item.name),false);
        names.add(item.name);
      }
      cursor = page.next_cursor;
      firstCursor ??= cursor;
    } while (cursor);
    assert.equal(names.size,total);
    return firstCursor;
  }
  await pages('rules',507,{oversized:0,read_errors:1,truncated:1});
  return pages('skills',existingSkills+130,{oversized:1,read_errors:0,truncated:0});
}

async function terminal(host, revision) {
  const outside = await host.request('POST',workspace+'/terminals',{json:{revision,cwd:'..'}});
  assert.ok([400,403].includes(outside.status));
  const term = await host.json('POST',workspace+'/terminals',{json:{revision}});
  const url = host.wsUrl+workspace+'/ws/terminals/'+term.terminal_id;
  const socket = await connectRawWs(url,{headers:host.authHeaders()});
  try {
    socket.sendJson({type:'resize', cols:80, rows:24});
    // The host has both credentials. Check presence without reading either value.
    const clean = 'test -z "${AGISTACK_IPC_SECRET+x}${AGISTACK_BROWSER_BRIDGE_TOKEN+x}"';
    socket.sendJson({type:'input', data:`sh -c '${clean} && cat probe.txt'\r`});
    await socket.waitForJson(frame => frame.type === 'output' && frame.data.includes('alpha-result'), 12000);
  } finally {
    await socket.close();
    await host.json('DELETE',workspace+'/terminals/'+term.terminal_id);
  }
}

async function sessionTerminals(host) {
  const {session_id} = await host.createSession({title:'terminal A'});
  const other = (await host.createSession({title:'terminal B'})).session_id;
  const base = workspace+'/terminals';
  const query = sid => '?session_id='+encodeURIComponent(sid);
  const scope = query(session_id);
  const term = await host.json('POST',base,{json:{session_id}});
  const path = base+'/'+term.terminal_id;
  const url = host.wsUrl+workspace+'/ws/terminals/'+term.terminal_id;
  const connect = suffix => connectRawWs(url+suffix,{headers:host.authHeaders()});
  try {
    assert.equal(term.session_id,session_id);
    const socket = await connect(scope);
    try {
      socket.sendJson({type:'resize',cols:91,rows:29});
      socket.sendJson({type:'input',data:'cat probe.txt\r'});
      await socket.waitForJson(frame => frame.type === 'output' && frame.data.includes('alpha-result'),12000);
    } finally { await socket.close(); }
    for (const mismatch of ['',query(other)]) {
      assert.deepEqual(await host.json('GET',base+mismatch),[]);
      assert.equal((await host.request('DELETE',path+mismatch)).status,404);
      const denied = await connect(mismatch);
      try {
        await waitUntil(() => denied.isClosed(),{timeoutMs:5000});
        assert.equal(denied.textFrames.length,0,'a denied socket must not replay scrollback');
      } finally { await denied.close(); }
    }
    const [existing] = await host.json('GET',base+scope);
    assert.equal(existing.terminal_id,term.terminal_id);
    assert.deepEqual([existing.cols,existing.rows],[91,29]);
    const restored = await connect(scope);
    try {
      await restored.waitForJson(frame => frame.type === 'output' && frame.data.includes('alpha-result'),5000);
      const deleted = await host.json('DELETE',api+'agent-runtime/sessions/'+session_id);
      assert.equal(deleted.deleted,true);
      await waitUntil(() => restored.isClosed(),{timeoutMs:3000,label:'deleted session PTY disconnect'});
      await host.createSession({session_id,title:'reused terminal session id'});
      assert.deepEqual(await host.json('GET',base+scope),[]);
    } finally { await restored.close(); }
    assert.equal((await host.request('POST',base,{json:{session_id:'unknown-terminal-session'}})).status,404);
  } finally { await host.request('DELETE',path+scope); }
}

test('signed workspace tools, PTY, MCP sidecars, nested PTC and memory', async t => {
  const kit = signedPackages();
  const expectedToken = randomSecret(16);
  const bridge = await startMockBrowserBridgeServer({expectedToken, tabs:[{
    tabId:7, windowId:1, title:'workspace-tab', url:'http://127.0.0.1/', active:true,
  }]});
  const mock = await startMockLlm();
  let host;
  t.after(async () => {
    await host?.stop();
    await mock.close();
    await bridge.close();
    kit.cleanup();
  });
  const {workspaceDir,env} = kit.options;
  const other = join(kit.stage,'second');
  project(workspaceDir,'alpha');
  project(other,'beta');
  const clangd = process.env.AGISTACK_TEST_CLANGD || '/usr/bin/clangd';
  Object.assign(env, {
    AGISTACK_BROWSER_BRIDGE_URL: bridge.wsUrl,
    AGISTACK_BROWSER_BRIDGE_TOKEN: expectedToken,
    AGISTACK_CUA_HELPER_BIN: join(kit.stage,'missing-helper'),
    AGISTACK_LSP_COMMAND: existsSync(clangd) ? clangd : undefined,
    AGISTACK_LSP_LANGUAGE: 'c', AGISTACK_LSP_ARGS: undefined,
  });
  // The first attempt is intentionally unavailable. Use a private, missing
  // binary so a developer's running browser bridge is never contacted.
  kit.trust(kit.options.dataDir,'desktop');
  writeFileSync(join(kit.options.dataDir,'profiles/desktop/profile.patch.yaml'),JSON.stringify({
    version:2, revision:0, rows:{'agistack.browser':{config:{
      bridge_url:bridge.wsUrl, sidecar_bin:join(kit.stage,'missing-browser-mcp'),
    }}},
  }),{flag:'wx'});
  host = await startHost(kit.options);
  await kit.install(host,['dev-workspace','tools-workspace','skills-rules','ptc-wasm','memory-graph','mcp','cua','lsp','browser']);
  const get = path => host.json('GET',path);
  const post = (path,json) => host.json('POST',path,{json});
  const toggle = (id,enabled) => post('/api/v1/plugins/agistack.'+id+'/toggle',{enabled});
  const status = id => get(api+id+'/status');
  const current = await get(workspace+'/workspace');
  assert.equal(current.current_root,realpathSync(workspaceDir));
  assert.equal((await get(workspace+'/files/content?path=probe.txt')).content,'alpha-result\n');
  assert.ok((await status('tools-workspace')).tools.includes('worktree'));
  assert.equal((await status('ptc-wasm')).ready,true);
  assert.ok((await get(api+'skills-rules/skills')).some(skill => skill.name === 'alpha'));
  assert.ok((await get(api+'skills-rules/rules')).length);
  const saved = await post(memories,{title:'known',content:'workspace-memory'});
  assert.ok((await get(memories)).some(item => item.id === saved.id));
  assert.deepEqual(await get(graph),{project_id:'default',nodes:[],edges:[]});
  await unavailableDistillation(host,'missing');

  const failed = await status('browser');
  assert.equal(failed.connected,false);
  assert.equal(failed.servers[0].retryable,true);
  assert.equal(bridge.upgrades.length,0);
  await host.json('PUT','/api/v1/plugins/agistack.browser/config',{json:{config:{bridge_url:bridge.wsUrl,sidecar_bin:''}}});
  await toggle('browser',false);
  await toggle('browser',true);
  for (const id of ['browser','lsp']) {
    const live = await status(id);
    assert.equal(live.connected,true,JSON.stringify(live));
  }
  const cuaStatus = await status('cua');
  assert.equal(cuaStatus.mounted,true,JSON.stringify(cuaStatus));
  assert.equal(cuaStatus.mode,'dsh_wasm_service',JSON.stringify(cuaStatus));
  assert.equal((await get(api+'cua/access/system-input')).blocked,true);
  assert.equal(bridge.upgrades.length,1);
  const probe = await writeMockAnnotatedMcpServer(kit.stage);
  const source = readFileSync(probe.scriptPath,'utf8');
  writeFileSync(probe.scriptPath,`if (process.env.AGISTACK_IPC_SECRET || process.env.AGISTACK_BROWSER_BRIDGE_TOKEN) process.exit(1);\n`+source);
  assert.equal((await post(servers,{name:'probe',command:probe.command,args:probe.args})).tool_count,2);
  assert.equal((await post(servers+'/probe/reload',{})).tool_count,2);
  assert.equal((await get(servers)).length,3);
  await terminal(host,current.revision);
  await kit.install(host,['llm-router','agent-runtime']);
  assert.equal((await host.configureMockLlm(mock)).ok,true);
  await sessionTerminals(host);
  const {session_id: browse} = await host.createSession({title:'Browse workspace'});
  assert.equal((await host.request('GET',workspace+'/fs/list?session_id='+browse)).status,200);
  assert.equal((await host.request('GET',workspace+'/fs/list?session_id=missing-browser-session')).status,404);
  const distilled = await distillSession(host,mock);

  async function turn(title,calls,workspace_root) {
    mock.clearQueue();
    const {session_id} = await host.createSession({title,workspace_root});
    const session = api+'agent-runtime/sessions/'+session_id;
    mock.enqueueTurns([{toolCalls:calls.map(([name,args],i)=>({id:title+i,name,arguments:args}))},{text:'done'}]);
    await post(session+'/messages',{message:'Run the local checks for '+title});
    const events = await get(session+'/events');
    for (const [i,[name,,expected,failed=false]] of calls.entries()) {
      const result = findToolResults(events,title+i)[0];
      assert.equal(result?.is_error,failed,name+' '+JSON.stringify(result));
      assert.match(extractToolResultText(result),expected);
    }
  }
  const lspCall = name => existsSync(clangd) ? [['mcp__agistack_lsp__lsp',{
    operation:'goToDefinition',file_path:'main.c',line:2,character:23,
  },new RegExp('/'+name+'/main.c')]] : [];
  await turn('alpha',[
    ['read',{path:'probe.txt'},/alpha-result/],
    ['mcp__probe__probe_read',{key:'e2e-probe'},/e2e-probe/],
    ['mcp__agistack_browser__browser_list_tabs',{backend:'chrome'},/workspace-tab/],
    ...lspCall('workspace'),
    ['run_code',{source:'return 21 + 21;'},/42/],
    ['run_code',{source:'return await tools.read({path:"probe.txt"});',allowed_tools:['read']},/alpha-result/],
  ]);
  await turn('pinned',[
    ['read',{path:'probe.txt'},/beta-result/],
    ...lspCall('second').map(([name,args])=>[name,args,/workspace changed/i,true]),
  ],other);
  const cursor = await catalogCapacity(host, workspaceDir, current.revision);
  const selected = await post(workspace+'/workspace/switch',{revision:current.revision,path:other});
  assert.equal(selected.current_root,realpathSync(other));
  await waitUntil(async () => (await status('lsp')).servers[0].workspace_revision === selected.revision,
    {label:'LSP refreshed on workspace switch'});
  assert.equal((await host.request('GET',api+'skills-rules/skills',{query:{cursor}})).status,409);
  const skills = await get(api+'skills-rules/skills');
  assert.ok(skills.some(s => s.name==='beta') && !skills.some(s => s.name==='alpha'));
  assert.equal((await host.request('POST',workspace+'/workspace/switch',{
    json:{revision:current.revision,path:workspaceDir},
  })).status,409);
  await turn('beta',[['read',{path:'probe.txt'},/beta-result/],...lspCall('second')]);
  // Isolate a deliberately failed call from other tool batches. Recovery
  // can pause an entire batch when a helper's outcome is uncertain.
  await turn('unavailable',[
    ['cua',{method:'listApps',params:{}},/helper|unavailable|No such file/i,true],
  ]);
  const revoke = await host.request('PUT','/api/v1/plugins/agistack.browser/permissions',{
    json:{granted_permissions:['route:register:/status','event:request:mcp.server.status','event:request:mcp.server.disconnect']},
  });
  assert.equal(revoke.status,200,revoke.text);
  assert.equal((await status('browser')).connected,false);
  assert.ok(!(await get(servers)).some(s=>s.name==='agistack_browser'));
  assert.equal((await post(api+'cua/reset',{})).reset,true);
  for (const id of ['browser','cua','lsp']) await toggle(id,false);
  assert.deepEqual((await get(servers)).map(s=>s.name),['probe']);
  await toggle('agent-runtime',false);
  await unavailableDistillation(host,distilled.session_id);
  assert.deepEqual(await get(graph),distilled.slice);
  await host.stop();
  // A cold restore verifies all installed packages, including the target
  // programs of disabled sidecars. Measure it separately from empty boot.
  const restoreStarted = performance.now();
  host = await startHost({...kit.options,bootTimeoutMs:60000});
  t.diagnostic('Cold restore with 11 signed plugins took '+Math.round(performance.now()-restoreStarted)+' ms');
  assert.deepEqual((await get(servers)).map(s=>s.name),['probe']);
  assert.ok((await get(memories)).some(item => item.id === saved.id && item.content === 'workspace-memory'));
});

test('signed multi-repo workspace keeps the session worktree across workspace switches', async t => {
  const kit = signedPackages();
  let host;
  t.after(async () => { await host?.stop(); kit.cleanup(); });
  const root = realpathSync(kit.stage);
  const first = realpathSync(kit.options.workspaceDir);
  const second = join(root, 'second repo');
  const docs = join(root, 'docs');
  const other = join(root, 'unrelated');
  for (const dir of [second, docs, other]) mkdirSync(dir);
  const probe = 'common.txt';
  const git = (cwd, ...args) => execFileSync('git', ['-c', 'core.hooksPath=/dev/null', ...args], {
    cwd, encoding: 'utf8', env: {HOME: root, PATH: process.env.PATH, GIT_CONFIG_NOSYSTEM: '1'},
  }).trim();
  for (const dir of [first, second, other]) {
    git(dir, 'init', '-q', '-b', 'main');
    writeFileSync(join(dir, probe), 'initial\n');
    git(dir, 'add', probe);
    git(dir, '-c', 'user.name=Test', '-c', 'user.email=test@example.com', 'commit', '-qm', 'initial');
  }
  writeFileSync(join(second, probe), 'original checkout edits\n');
  writeFileSync(join(docs, probe), 'notes\n');
  host = await startHost(kit.options);
  await kit.install(host, ['dev-workspace', 'tools-workspace', 'llm-router', 'agent-runtime', 'deliverables']);
  const current = await host.json('GET', workspace + '/workspace');
  const profile = await host.json('PUT', workspace + '/workspace/folders', {
    json: {revision: current.revision, folders: [first, second, docs], name: 'Client and server'},
  });
  assert.equal(profile.workspaces[0].name, 'Client and server');
  const {workspace_id, revision} = profile;
  const target = {workspace_id, revision, folder_root: second};
  const options = await host.json('GET', workspace + '/worktrees', {query: {...target, view: 'options'}});
  assert.deepEqual(options.branches, ['main']);
  assert.equal(options.worktrees[0].path, second);
  const tree = await host.json('POST', workspace + '/worktrees', {
    json: {...target, mode: 'new', branch: 'topic/feature', base_ref: 'refs/heads/main'},
  });
  assert.equal(tree.branch, 'topic/feature');
  assert.equal(tree.head, options.worktrees[0].head);
  assert.notEqual(tree.path, second);
  assert.equal(git(second, 'branch', '--show-current'), 'main');
  assert.equal(git(tree.path, 'branch', '--show-current'), tree.branch);
  const binding = {workspace_id, revision, folders: [
    {source_root: second, path: tree.path, branch: tree.branch, head: tree.head},
    {source_root: first, path: first, branch: 'main', head: null},
    {source_root: docs, path: docs, branch: null, head: null},
  ]};
  const matches = await host.json('GET', workspace + '/files', {
    query: {selection: JSON.stringify(binding), q: probe},
  });
  assert.deepEqual(matches.map(f => f.folder_root).sort(), [tree.path, first, docs].sort());
  const {session_id} = await host.createSession({title: 'Checkout', workspace_binding: binding});
  const parallel = await host.createSession({title: 'Original', workspace_binding: {
    workspace_id, revision, folders: [{source_root:second, path:second, branch:'main', head:null}],
  }});
  const original = {session_id:parallel.session_id, folder_root:second};
  const changed = await host.json('PUT', workspace + '/workspace/folders', {
    json:{revision, workspace_root:first, folders:[docs,first]},
  });
  assert.equal(changed.workspace_id, workspace_id);
  await host.json('POST', workspace + '/workspace/switch', {json: {revision:changed.revision, path: other}});
  const stale = await host.request('POST', api + 'agent-runtime/sessions', {json: {workspace_binding: binding}});
  assert.equal(stale.status, 409, stale.text);
  const query = {session_id, folder_root: tree.path};
  const list = await host.json('GET', workspace + '/fs/list', {query});
  assert.ok(list.entries.some(f => f.path === probe && f.folder_root === tree.path));
  for (const folder_root of [second, other]) {
    const denied = await host.request('GET', workspace + '/fs/list', {query: {session_id, folder_root}});
    assert.equal(denied.status, 403, denied.text);
  }
  writeFileSync(join(other, probe), 'global checkout edits\n');
  writeFileSync(join(tree.path, probe), 'session edits\n');
  const [changes, originalChanges, denied] = await Promise.all([
    host.json('GET', api + 'deliverables/changes', {query:{session_id}}),
    host.json('GET', api + 'deliverables/changes', {query:{session_id:parallel.session_id}}),
    host.request('GET', workspace + '/fs/list', {query:{...original,folder_root:tree.path}}),
  ]);
  assert.equal(denied.status, 403);
  assert.deepEqual(originalChanges.map(c=>c.folder_root), [second]);
  assert.equal(changes.length, 1);
  const {folder_root, path, revision: version, file_version} = changes[0];
  assert.equal(folder_root, tree.path);
  assert.equal(path, probe);
  const revert = (revision, file_version) => host.request('POST', api + 'deliverables/revert', {
    query:{session_id}, json:{folder_root,path,revision,file_version},
  });
  assert.equal((await revert(version+1,file_version)).status,409);
  assert.equal(readFileSync(join(tree.path,probe),'utf8'),'session edits\n');
  writeFileSync(join(tree.path,probe),'edited after review\n');
  assert.equal((await revert(version,file_version)).status,409);
  assert.equal(readFileSync(join(tree.path,probe),'utf8'),'edited after review\n');
  const [latest] = await host.json('GET',api + 'deliverables/changes',{query:{session_id}});
  assert.notEqual(latest.file_version,file_version);
  const reverted = await host.json('POST', api + 'deliverables/revert', {
    query: {session_id}, json: {folder_root, path, revision:latest.revision, file_version:latest.file_version},
  });
  assert.equal(reverted.reverted, true);
  assert.equal(readFileSync(join(tree.path, probe), 'utf8'), 'initial\n');
  assert.equal(readFileSync(join(second, probe), 'utf8'), 'original checkout edits\n');
  assert.equal(readFileSync(join(other, probe), 'utf8'), 'global checkout edits\n');

  await host.stop();
  host = await startHost(kit.options);
  const restored = await host.json('GET', workspace + '/workspace');
  assert.equal(restored.current_root, other);
  assert.equal(restored.workspaces.find(p => p.workspace_id === workspace_id)?.name, 'Client and server');
  const file = await host.json('GET', workspace + '/files/content', {query: {...query, path: probe}});
  assert.equal(file.content, 'initial\n');
  renameSync(docs,join(root,'moved-notes'));
  const missing = await host.request('GET', workspace + '/files/content', {query:{...query,path:probe}});
  assert.equal(missing.status, 403);
  const independent = await host.json('GET', workspace + '/files/content', {query:{...original,path:probe}});
  assert.equal(independent.content, 'original checkout edits\n');
});
