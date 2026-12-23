// Only the sandboxed main frame sends API requests. The test never reads
// the one-shot IPC secret or installs a request interceptor.
import { chat, sessionList } from './plugin_frames.mjs';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { createRequire } from 'node:module';
import { basename, join } from 'node:path';
import { REPO_ROOT, assertBinaryExists, waitUntil } from './env.mjs';
import { findEventsByType, getEventData } from './scenario_helpers.mjs';
import { publicHost } from './public_upgrade_host.mjs';
import { sha256 } from './public_market.mjs';

const desktop = join(REPO_ROOT, 'apps/desktop');
const { _electron } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');
const session = 'renderer-flow';
const sessions = '/api/v1/p/agistack.agent-runtime/sessions';

export function desktopHostPid(processTable, electronPid) {
  const rows = processTable.trim().split('\n').map(line => line.trim().split(/\s+/))
    .filter(([, parent, ...name]) => Number(parent) === electronPid && basename(name.join(' ')) === 'agistack-host');
  assert.equal(rows.length, 1, 'one Electron child Host');
  return Number(rows[0][0]);
}

function transport(page, app) {
  const child = app.process();
  const pid = () => desktopHostPid(
    execFileSync('ps', ['-axo', 'pid=,ppid=,comm='], { encoding: 'utf8' }), child.pid,
  );
  const initial = pid();
  const request = (method, path, {json} = {}) => page.evaluate(async ({method,path,json}) => {
    if (!path.startsWith('/api/v1/')) throw Error('invalid path');
    const response = await fetch(path, {
      method, body: JSON.stringify(json), credentials:'same-origin', redirect:'error',
      headers:{'Content-Type':'application/json'},
    });
    return { status:response.status, json:await response.json().catch(()=>null) };
  }, {method,path,json});
  const json = async (method,path,opts) => {
    const reply = await request(method,path,opts);
    assert.ok(reply.status >= 200 && reply.status < 300,
      method + ' ' + path + ' HTTP ' + reply.status + ' ' + (reply.json?.failure?.code ?? ''));
    return reply.json;
  };
  return {
    child, request, json, profile:'desktop', alive:()=>assert.equal(pid(), initial, 'same Host PID'),
    createSession: body=>json('POST', sessions, {json:body}),
    pollPluginTask: id=>waitUntil(async()=>{
      const task = await json('GET','/api/v1/plugins/tasks/'+id);
      return ['done','failed','cancelled'].includes(task.status) && task;
    }, {timeoutMs:120000, label:'Desktop plugin task'}),
  };
}

export async function launch(t, kit, web, mock, gates) {
  const {env,workspaceDir,dataDir} = kit.options;
  const {PATH,TMPDIR,LANG,DISPLAY,XAUTHORITY,SystemRoot} = process.env;
  const app = await _electron.launch({
    executablePath:createRequire(join(desktop,'package.json'))('electron'),
    args:[join(desktop,'dist/main.js'),'--user-data-dir='+join(kit.stage,'profile')], cwd:workspaceDir,
    env:{...env,PATH,TMPDIR,LANG,DISPLAY,XAUTHORITY,SystemRoot,ZDOTDIR:kit.stage,
      AGISTACK_WORKSPACE:workspaceDir,AGISTACK_ALLOWED_WORKSPACE_ROOTS:workspaceDir,
      AGISTACK_DATA_DIR:dataDir,AGISTACK_HOST_BIN:assertBinaryExists('host'),
      AGISTACK_WEB_DIST:web,AGISTACK_MODELS_DEV_OFFLINE:'1'},
    timeout:90000,
  });
  try {
    const page = await app.firstWindow({timeout:90000});
    await app.evaluate(({BrowserWindow}) => BrowserWindow.getAllWindows()[0].setContentSize(1640, 1024));
    const {responses, errors, sockets, frames} = observePage(page);
    page.setDefaultTimeout(12000);
    await chat(page).locator('.composer-textarea').waitFor({timeout:90000});
    // The panel fixtures assert English labels. Select the locale in the
    // disposable profile before starting either of the in-flight requests.
    if (await page.locator('html').getAttribute('lang') !== 'en') {
      await page.evaluate(() => localStorage.setItem('agistack.locale','en'));
      await page.reload();
      await page.locator('html[lang=en]').waitFor({timeout:90000});
      await chat(page).locator('html[lang|=en] .composer-textarea').waitFor({timeout:90000});
    }
    const host = transport(page,app);
    const api = publicHost({t,host,profile:'desktop',dataDir});
    await kit.firstInstall?.(api);
    host.alive();
    const {input, check} = await openChat(page, api, errors, host.alive);
    return { ...api, api, host, app, mock, page, workspaceDir, responses, gates, check, frames, sockets, input };
  } catch (error) {
    await app.close();
    throw error;
  }
}

export function observePage(page) {
  const responses = new Map(), errors = [], sockets = [], frames = [];
  page.on('pageerror', e=>errors.push(e.name + ' ' + e.message.slice(0,140)));
  page.on('response', response=>{
    const path = new URL(response.url()).pathname;
    if (path.endsWith('/ui/client.mjs') && response.ok() && ['script','fetch'].includes(response.request().resourceType()))
      responses.set(path,response.body().then(sha256).catch(()=>null));
  });
  page.on('websocket', ws=>{
    if (new URL(ws.url()).pathname!=='/api/v1/ws') return;
    sockets.push(ws);
    ws.on('framereceived', ({payload})=>frames.push(JSON.parse(String(payload))));
  });
  return {responses, errors, sockets, frames};
}

export async function openChat(page, api, errors, alive) {
  await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
  await sessionList(page).getByTestId('session-item-'+session).locator('.session-item-hit, .ws-session-main').first().click();
  await chat(page).locator('[data-session-id="'+session+'"]').first().waitFor();
  const input = chat(page).locator('.composer-textarea');
  await input.fill('never sent');
  const document = await page.evaluateHandle(()=>window.document);
  const draft = await input.elementHandle();
  let navigations = 0;
  page.on('framenavigated', frame=>{if(frame===page.mainFrame()) navigations++;});
  const check = async () => {
    api.running();
    alive();
    assert.equal(navigations,0);
    assert.deepEqual(errors,[]);
    assert.ok(await document.evaluate(d=>d===window.document));
    assert.ok(await draft.evaluate(el=>el.isConnected && el.value==='never sent'));
  };
  await check();
  return {input, check};
}

export async function liveTurn({page,api,sockets,mock,frames,gates,input}, id) {
  const gate = Promise.withResolvers();
  gates.push(gate);
  const key = id.slice(9)+'-'+randomUUID().slice(0,8);
  const start = 'pending-'+key, finish = 'finished-'+key, prompt = 'hold-'+key;
  const route = sessions+'/'+session+'/events';
  const count = rows=>findEventsByType(rows,'turn_end').length;
  const before = count(await api.get(route));
  const from = frames.length;
  const deltas = ()=>frames.slice(from).filter(row=>row.wire==='stream_frame' &&
    row.session_id===session && row.frame.frame==='text_delta').map(row=>row.frame.text).join('');
  let request;
  mock.enqueueScript(req=>{
    request=req.body;
    return {text:[start,' '+finish], beforeChunk:i=>i===1?gate.promise:undefined};
  });
  await input.fill(prompt);
  await input.press('Enter');
  const timeline = chat(page).getByTestId('agent-timeline');
  await timeline.getByText(start,{exact:false}).first().waitFor();
  assert.equal(request?.stream, true);
  // The agent can append user-role context after the submitted message.
  // The unique prompt must occur in a user message in this streaming request.
  assert.ok(request.messages.some(m=>m.role==='user' && JSON.stringify(m.content).includes(prompt)),
    'The active request must include the submitted prompt');
  await input.fill('never sent');
  const ws = sockets.at(-1);
  const fixed = ()=>{
    assert.ok(ws && !ws.isClosed() && ws===sockets.at(-1),'same live socket');
    assert.ok(!frames.slice(from).some(row=>row.wire==='error'),'no terminal WS errors');
  };
  const pending = async ()=>{
    fixed();
    assert.equal(deltas(),start);
    assert.equal(count(await api.get(route)),before);
    assert.ok(await chat(page).locator('.composer-stop-btn').isVisible());
  };
  await pending();
  return {pending,async finish(){
    gate.resolve();
    await timeline.getByText(finish,{exact:false}).first().waitFor();
    await chat(page).locator('.composer-stop-btn').waitFor({state:'hidden'});
    const rows = await api.get(route);
    assert.equal(count(rows),before+1);
    assert.equal(getEventData(findEventsByType(rows,'turn_end').at(-1)).reason,'completed');
    assert.equal(deltas(),start+' '+finish);
    assert.equal(new Set(rows.map(e=>e.seq)).size,rows.length);
    fixed();
  }};
}

// Start a second request while B is the default. It has its own session and
// remains at the upstream peer until both panels have survived the rollback.
export async function duringUpdate({mock, gates, host, get, post}, id) {
  const sessionId = 'in-flight-' + id.slice(9);
  const path = sessions+'/'+sessionId;
  await host.createSession({session_id:sessionId,title:sessionId});
  const gate = Promise.withResolvers();
  gates.push(gate);
  let waiting = false, settled = false;
  mock.enqueueTurn({
    text:[sessionId,' complete'],
    beforeChunk:index=>{
      if (index !== 1) return;
      waiting = true;
      return gate.promise;
    },
  });
  const turn = post(path+'/messages',{message:sessionId});
  turn.then(()=>{ settled=true; },()=>{ settled=true; });
  await waitUntil(()=>waiting || settled,{timeoutMs:15000,label:'stream during '+id+' update'});
  assert.ok(waiting && !settled);
  return async () => {
    assert.ok(!settled, 'request ended before rollback');
    gate.resolve();
    const result = await turn;
    assert.equal(result.reason,'completed');
    assert.equal(result.final_text,sessionId+' complete');
    const rows = await get(path+'/events');
    const messages = findEventsByType(rows,'user_message').map(getEventData);
    assert.equal(messages[0]?.source.kind, 'user');
    assert.ok(JSON.stringify(messages[0].content).includes(sessionId));
    const injected = new Set(['skill-catalog','runtime_reminder']);
    for (const message of messages.slice(1)) {
      assert.equal(message.source.kind, 'injected');
      assert.ok(injected.delete(message.source.producer),'Unexpected or repeated injected message');
    }
    for (const type of ['assistant_message','turn_end']) {
      assert.equal(findEventsByType(rows,type).length,1,type);
    }
  };
}
