// Complete publisher-to-runtime exercise, using a new keyring and no registry.
import assert from 'node:assert/strict';
import test from 'node:test';
import {basename, join} from 'node:path';
import {copyFileSync, existsSync, mkdirSync, readdirSync, writeFileSync} from 'node:fs';
import {signedPackages} from './lib/signed_packages.mjs';
import {assertBinaryExists, DEFAULT_TIMEOUT_MS} from './lib/env.mjs';
import {verifyPublication} from '../../scripts/check-market-publication.mjs';
import {startHost} from './lib/host_process.mjs';
import {startMockLlm} from './lib/mock_llm.mjs';
import {extractToolResultText, findToolResults, startCloudWithSuperadmin} from './lib/scenario_helpers.mjs';

test('6. signed offline market, DSH previews and full package restart', async t => {
  const kit = signedPackages();
  const {stage,cli} = kit;
  let host;
  const model = await startMockLlm();
  t.after(async () => {
    await host?.stop();
    await model.close();
    kit.cleanup();
  });
  const preview = data => {
    const file = join(stage,'preview.json');
    writeFileSync(file, JSON.stringify(data));
    return JSON.parse(cli('preview',file,'--base-url','https://market.example/index.json'));
  };
  const sources = [{type:'npm'},{type:'git',url:'https://git.example/p',commit:'a'.repeat(40)}];
  const dsh = preview({format:1,title:'M',plugins:[{name:'p',icon:'p.svg',versions:sources.map((source,i) =>
    ({version:'1.0.'+i,publishTimestamp:1,source,download_url:'https://untrusted.example/artifact'}))}]});
  assert.equal(dsh.kind,'dsh');
  assert.equal(dsh.items[0].install_spec,'');
  assert.equal(dsh.items[0].icon_url,'https://market.example/p.svg');
  assert.equal(dsh.items[0].versions[0].version,'1.0.1');
  assert.ok(dsh.items[0].versions.every(v => !v.download_url));
  const bundle = preview({name:'example', version:'1.0.0', dsh:{bundle:{patch:['./first.yml','./more/next.yml']}}});
  assert.deepEqual(bundle.patches,['first.yml','more/next.yml']);
  assert.equal(bundle.installable,false);

  const packages = join(stage,'packages');
  mkdirSync(packages);
  const ids = readdirSync('plugins').filter(dir => dir.startsWith('agistack.') && existsSync(join('plugins',dir,'agistack-plugin.toml')));
  assert.ok(ids.length >= 22);
  const files = new Map();
  const signedPaths = await kit.packAll(ids.map(id => id.slice('agistack.'.length)));
  for (let i = 0; i < ids.length; i += 1) {
    const id = ids[i];
    const target = join(packages, basename(signedPaths[i]));
    copyFileSync(signedPaths[i], target);
    files.set(id, target);
  }
  const [first,second] = files.values();
  const compare = file => cli('verify',first,'--trusted-keys',join(stage,'trusted.json'),'--same-payload-as',file);
  compare(first);
  assert.throws(() => compare(second),/payload|different|mismatch|changed/i);
  const input = join(stage,'sources.yaml');
  const index = join(stage,'index.json');
  writeFileSync(input,'trusted_keys: trusted.json\nsources:\n  - kind: directory\n    path: packages\n    base_url: https://cdn.example.org/packages\n');
  cli('index-gen','--input',input,'--output',index,'--sign-key',join(stage,'publisher.key'));
  verifyPublication({host:assertBinaryExists('host'),index,keys:join(stage,'trusted.json'),plugins:'plugins'});
  const parsed = JSON.parse(cli('preview',index,'--base-url','https://market.example/index.json'));
  assert.equal(parsed.kind,'agistack');
  assert.deepEqual(parsed.items.map(p=>p.id).sort(),ids.sort());
  assert.ok(parsed.items.every(p=>p.install_spec===p.id && p.versions[0].signer_key_id));

  // Exercise every published pack and include any independent packages.
  kit.trust(kit.options.dataDir,kit.options.profile);
  host = await startHost({...kit.options,skipDefaultPlugins:true,extraArgs:['--seed-plugins-dir',packages]});
  const packs = () => host.json('GET','/api/v1/plugins/market/packs');
  const initial = await packs();
  assert.equal(initial.length,4);
  assert.ok(initial.every(p=>p.installed_count===0));
  assert.ok(initial.find(p=>p.id==='developer-workstation')?.plugin_ids.includes('agistack.rightbar'));
  const grouped = new Set(initial.flatMap(p=>p.plugin_ids));
  const specs = [...initial.map(p=>'pack:'+p.id), ...ids.filter(id=>!grouped.has(id))];
  // Full-catalog inspection and confirmation each validate every guest sequentially.
  const catalogTimeout = Math.max(DEFAULT_TIMEOUT_MS,ids.length * 12000);
  const plan = await host.json('POST','/api/v1/plugins/market/plan',{json:{specs},timeoutMs:catalogTimeout});
  assert.deepEqual(plan.unresolved,[]);
  assert.equal(plan.to_install_count,ids.length);
  assert.deepEqual(plan.steps.map(s=>s.plugin_id).sort(),ids);
  const order = plan.steps.map(s=>s.plugin_id);
  assert.ok(order.indexOf('agistack.mcp') < order.indexOf('agistack.lsp'));
  const batch = await host.json('POST','/api/v1/plugins/install/batch',{json:{specs,plan_sha256:plan.plan_sha256},timeoutMs:catalogTimeout});
  assert.equal(batch.enqueued_tasks.length,ids.length);
  for (const entry of batch.enqueued_tasks) {
    const task=await host.pollPluginTask(entry.id,{timeoutMs:Math.max(60000,DEFAULT_TIMEOUT_MS)});
    assert.equal(task.status,'done',entry.plugin_id+' '+(task.error||task.status));
  }
  assert.ok((await packs()).every(p=>p.installed_count===p.total_count));
  const assertStates = async state => {
    const {plugins:rows} = await host.json('GET','/api/v1/plugins');
    assert.deepEqual(rows.filter(r=>r.state===state).map(r=>r.id).sort(),ids);
  };
  await assertStates('active');
  const {slots} = await host.json('GET','/api/v1/ui/assembly');
  const tabs = slots.filter(s=>s.slot==='rightbar.tab.body' && s.tab && s.module_url);
  for (const pair of ['agistack.dev-workspace:files','agistack.dev-workspace:terminal',
    'agistack.deliverables:changes','agistack.plan-todo:plan']) {
    assert.ok(tabs.some(s=>s.plugin_id+':'+s.id===pair), 'missing signed panel '+pair);
  }
  t.diagnostic(ids.length+' signed packages active');
  const api='/api/v1/p/agistack.';
  const get = path => host.json('GET',api+path);
  const {session_id} = await host.createSession({title:'delivery'});
  const session='agent-runtime/sessions/'+session_id;
  const workflows=api+'workflows/workflows';
  await host.json('POST',workflows,{json:{id:'json-output',name:'Structured output',steps:[
    {kind:'ptc_script',id:'object',source:'return {ok:true};'},
    {kind:'ptc_script',id:'array',source:'return [42,false,null];'},
    {kind:'ptc_script',id:'last',source:'return "done";'},
  ]}});
  const run=await host.json('POST',workflows+'/json-output/run',{json:{session_id}});
  assert.equal(run.status,'completed',JSON.stringify(run.steps));
  assert.deepEqual(run.steps.map(step=>step.output),['{"ok":true}','[42,false,null]','done']);
  await host.configureMockLlm(model);
  model.enqueueTurns([{toolCalls:[
    {id:'present',name:'present_deliverable',arguments:{kind:'report',title:'Report',content:'Package result'}},
    {id:'inspect',name:'runtime_inspect',arguments:{scope:'services'}},
    {id:'deny-install',name:'plugin_manager',arguments:{action:'disable',plugin_id:'agistack.observability'}},
  ]},{text:'Done'}]);
  await host.json('POST',api+session+'/messages',{json:{message:'Show report'}});
  const events=await get(session+'/events');
  for(const call of ['present','inspect']) {
    const [result]=findToolResults(events,call);
    assert.equal(result?.is_error,false, result ? extractToolResultText(result).slice(0,120):call);
  }
  assert.equal(findToolResults(events,'deny-install')[0]?.is_error,true);
  const items=()=>get('deliverables/sessions/'+session_id+'/deliverables');
  assert.equal((await items())[0].content,'Package result');
  const firstPage = await get('deliverables/sessions/'+session_id+'/deliverables?limit=1');
  assert.equal(firstPage.items[0].id,'call-present');
  assert.equal(firstPage.next_cursor,null);
  assert.ok((await get('observability/summary')).total_turns>0);
  await host.stop();
  // Safe mode still reads and verifies the installed catalog on disk.
  host=await startHost({...kit.options,disableExternalPlugins:true,bootTimeoutMs:catalogTimeout});
  await assertStates('disposed');
  await host.stop();
  host=await startHost({...kit.options,bootTimeoutMs:catalogTimeout});
  await assertStates('active');
  assert.equal((await items())[0].content,'Package result');
  assert.ok((await get('subagent-team/status')).active);
});

test('Cloud keeps development market DNS separate from persistent per-purpose rules', async t => {
  const path = '/api/v1/security/network-policy';
  const {host, adminAuth: auth} = await startCloudWithSuperadmin(t, {
    hostOpts: {extraArgs: ['--dev-market-fake-dns']},
  });
  const get = () => host.json('GET', path, {auth});
  const original = await get();
  assert.equal(original.dev_market_fake_dns, true);
  assert.equal(original.policy.mode, 'strict');
  assert.equal(original.policy.allow_synthetic_dns, false);
  assert.equal(original.policy.synthetic_dns_grants, undefined);
  const save = (revision, policy) => host.request('PUT', path, {auth, json:{revision, policy}});
  const base = {...original.policy, mode:'custom', blocked_hosts:['s1366560.github.io']};
  const rules = {market:['GitHub.COM'], web_fetch:['docs.example.org'], mcp:['tools.example.org']};
  const invalid = await save(original.revision, {...base, synthetic_dns_grants:{market:['*.example.org']}});
  assert.equal(invalid.status, 400);
  assert.equal((await get()).revision, original.revision);
  const updated = await save(original.revision, {...base, synthetic_dns_grants:rules});
  assert.equal(updated.status, 200);
  assert.deepEqual(updated.json.policy.synthetic_dns_grants, {...rules,market:['github.com']});
  assert.equal((await save(original.revision, original.policy)).status,409);

  // No DNS or external server is required. The explicit block beats the dev overlay.
  const probe = (purpose,url) => host.request('POST',path+'/test',{auth,json:{purpose,url}});
  const denied = await probe('market','https://s1366560.github.io/');
  assert.equal(denied.json.allowed,false);
  assert.match(denied.json.reason,/blocklist/);
  assert.equal((await probe('other','https://s1366560.github.io/')).status,400);
  for (const purpose of ['general','market','web_fetch','mcp']) {
    assert.equal((await probe(purpose,'https://198.18.0.1')).json.allowed,false);
  }
  const inspect = await host.request('POST','/api/v1/plugins/inspect',{
    auth,json:{spec:'agistack.cloud-edge@0.2.8'},
  });
  assert.equal(inspect.status,400);
  assert.match(inspect.json.error,/MARKET_NETWORK_DENIED.*s1366560\.github\.io/);
  assert.doesNotMatch(inspect.json.error,/package path not found/);

  await host.stop({keepDirs:true});
  let restarted;
  t.after(async () => {
    await restarted?.host.stop();
    await host.cleanupDirs();
  });
  restarted = await startCloudWithSuperadmin(t, {
    hostOpts: {dataDir:host.dataDir,workspaceDir:host.workspaceDir},
  });
  const active = await restarted.host.json('GET', path, {auth:restarted.adminAuth});
  assert.ok(!active.dev_market_fake_dns);
  assert.deepEqual(active.policy,updated.json.policy);
  const reset = await restarted.host.json('PUT', path, {
    auth:restarted.adminAuth,json:{revision:active.revision,policy:original.policy},
  });
  assert.deepEqual(reset.policy,original.policy);
});
