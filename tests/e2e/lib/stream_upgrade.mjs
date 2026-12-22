// Change signed package sources only. Both versions use the same host,
// transport, browser, model endpoint and principal.
import { chat, sessionList } from './plugin_frames.mjs';
import assert from 'node:assert/strict';
import {cpSync, existsSync, mkdirSync, readFileSync, symlinkSync, writeFileSync} from 'node:fs';
import {join,resolve} from 'node:path';
import {REPO_ROOT} from './env.mjs';

// Reproduce two real, independent history reads straddling the first turn.
// The snapshot is already back when we send. Let the page request reach the
// server only once the live stream is on screen, without editing any replies.
export async function sendDuringHistoryLoad(page,id,send) {
  const session='/api/v1/p/agistack.agent-runtime/sessions/'+encodeURIComponent(id);
  const history=url=>url.pathname===session+'/events' && url.searchParams.has('limit');
  const release=Promise.withResolvers();
  const hold=async route=>{await release.promise; await route.continue();};
  await page.route(history,hold);
  try {
    const [snapshot]=await Promise.all([
      page.waitForResponse(r=>r.request().method()==='GET' && new URL(r.url()).pathname===session),
      page.waitForRequest(r=>history(new URL(r.url()))),
      sessionList(page).getByTestId('session-item-'+id).locator('.session-item-hit').click(),
    ]);
    assert.equal((await snapshot.json()).current_turn,0);
    const live=await send();
    const response=page.waitForResponse(r=>history(new URL(r.url())));
    release.resolve();
    const events=await (await response).json();
    assert.ok(events.some(row=>row.event_type==='turn_start'),'history must contain the live turn');
    return live;
  } finally {
    release.resolve();
    await page.unroute(history,hold);
  }
}

export async function cancelLiveStream({page,sockets,wires},id) {
  const frame=wires.findLast(f=>f.session_id===id && f.wire==='stream_frame');
  assert.ok(frame,'expected a live stream before cancellation');
  const [sent]=await Promise.all([
    sockets[0].waitForEvent('framesent',{predicate:({payload})=>JSON.parse(String(payload)).type==='cancel'}),
    chat(page).locator('.composer-stop-btn').click(),
  ]);
  const command=JSON.parse(String(sent.payload));
  assert.equal(command.session_id,id);
  assert.equal(command.expected_turn,frame.frame.turn,'cancel must target the displayed stream');
}

// Reproduce pre-slot backend-only packages without inheriting the current
// UI's optional notification grant or its sandbox declaration.
export function withoutUi(manifest) {
  return manifest.replace(/^    "ui:.+",$\n/gm,'')
    .replace(/^optional = \["ui:notify"\]\n/m,'')
    .replace(/^\[ui\]\n[\s\S]*$/m,'[assets]\n');
}

export function release(kit,id,edits,legacy) {
  const source=join(REPO_ROOT,'plugins','agistack.'+id);
  const dir=join(kit.stage,'release-'+id);
  const backend=join(dir,'backend');
  for(const part of ['locale','ui/src','backend/src']) {
    if (!existsSync(join(source,part))) continue;
    mkdirSync(join(dir,part),{recursive:true});
    cpSync(join(source,part),join(dir,part),{recursive:true});
  }
  if (existsSync(join(dir,'ui'))) symlinkSync(join(source,'ui/node_modules'),join(dir,'ui/node_modules'),'dir');
  const read=file=>readFileSync(join(source,file),'utf8');
  const cargo=read('backend/Cargo.toml').replace(/path\s*=\s*"(\.\.[^"]+)"/g,(_,path)=>
    'path = '+JSON.stringify(resolve(source,'backend',path)));
  writeFileSync(join(backend,'Cargo.toml'),cargo+'\n[workspace]\n');
  cpSync(join(REPO_ROOT,'Cargo.lock'),join(backend,'Cargo.lock'));
  const manifest='agistack-plugin.toml';
  writeFileSync(join(dir,manifest),read(manifest));
  const pack=version=>kit.pack(id,dir,{cacheKey:id+'-'+version});
  const one=pack(1);
  const version=read(manifest).replace(/^(version = "\d+\.\d+\.)(\d+)"/m,
    (_,base,n)=>base+(Number(n)+1)+'"');
  assert.notEqual(version,read(manifest));
  writeFileSync(join(dir,manifest),version);
  for (const [file,before,after] of edits) {
    const updated=read(file).replace(before,after);
    assert.notEqual(updated,read(file),'Missing test variant in '+file);
    writeFileSync(join(dir,file),updated);
  }
  const two=pack(2);
  if(!legacy) return [one,two];
  // Reproduce the pre-stream delegation ABI with the current SDK.
  for (const [file] of edits) writeFileSync(join(dir,file),read(file));
  const [name,old]={
    'agent-runtime':['AgentRuntimeGuest','0.2.6'],
    'llm-router':['LlmRouterGuest','0.2.4'],
    'skills-rules':['SkillsRulesGuest','0.2.3'],
    'bot':['BotGuest','0.2.3'],
    'bot-agent-bridge':['AgentBridgeGuest','0.2.2'],
    'bot-acp':['AcpBridgeGuest','0.2.2'],
  }[id];
  let previous=read(manifest).replace('parallel = true\n','').replace(/^version = ".+"$/m,'version = "'+old+'"');
  if (id==='agent-runtime') {
    // The 0.2.6 signer never granted a dedicated continuation route.
    assert.doesNotMatch(previous, /\/operations\/\{id\}\/resume/);
  }
  if (id==='skills-rules') previous=withoutUi(previous);
  writeFileSync(join(dir,manifest),previous);
  writeFileSync(join(backend,'src/guest.rs'),
    'agistack_plugin_sdk::delegate_service!('+name+', '+name+'Factory, "'+id+'");\n');
  return [one,two,pack('legacy')];
}

export async function streamPackages(kit,{legacy=false}={}) {
  const [model1,model2,oldModel]=release(kit,'llm-router',[
    ['backend/src/protocol.rs',/body\["stream_options"\]\s*=\s*json!\(\{"include_usage":\s*true\}\);/,
      '$&\n        body["store"] = json!(false);'],
    ['ui/src/composer/ModelSelector.tsx','<Icon size={13}','<Icon size={18}'],
  ],legacy);
  const [agent1,agent2,oldAgent]=release(kit,'agent-runtime',[
    ['backend/src/policy.rs','const USER_MESSAGE_PREFIX: &str = "";','const USER_MESSAGE_PREFIX: &str = "[V2] ";'],
    ['ui/src/ChatWorkbench.tsx','<div className="chat-topbar-right">',
      '<div className="chat-topbar-right" style={{flexDirection:"row-reverse"}}>'],
  ],legacy);
  return {model1,model2,agent1,agent2,oldModel,oldAgent};
}
