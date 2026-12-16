// Optional end-to-end test. Requires a built Host, Web, Electron, Playwright,
// and a local Docker daemon with python:3.12-alpine. Uses synthetic data only.
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { randomBytes } = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const readline = require('node:readline');
const { chromium, _electron: electron } = require('playwright');
const { waitForTask } = require('./bot_permissions.cjs');

const root = path.resolve(__dirname, '..');
const web = process.env.AGISTACK_WEB_DIST || path.join(root, 'apps/web/dist');
const desktop = path.join(root, 'apps/desktop');
const binary = process.env.AGISTACK_HOST_BIN || path.join(root, 'target/debug/agistack-host');
const safe = Object.fromEntries(['HOME','PATH','USER','LANG','TMPDIR','LOGNAME','DISPLAY','XAUTHORITY',
  'XDG_RUNTIME_DIR','WAYLAND_DISPLAY','__CF_USER_TEXT_ENCODING'].filter(k => process.env[k]).map(k => [k, process.env[k]]));
// Optional networking acceptance checks only the container's local routing
// table. The fixture never opens a socket or sends an external prompt.
const testBridge = process.env.BOT_ACP_TEST_BRIDGE === '1';
const peer = fs.readFileSync(path.join(__dirname,'bot_acp_fixture.py'),'utf8')
  .replace('        update("second")', `
        import os
        assert os.getuid() == 65532 and os.getcwd() == "/workspace"
        routed = len(pathlib.Path("/proc/net/route").read_text().splitlines()) > 1
        assert routed == (${testBridge ? 'True' : 'False'} and request == "conflict")
        if request.startswith("selected"):
            assert sorted(os.listdir(".")) == ["document", "source.rs"]
            assert pathlib.Path("source.rs").read_text() == "selected source"
        else:
            assert os.listdir(".") == ["document"]
        assert pathlib.Path("document").read_text() == "original"
        pathlib.Path("document").write_text("updated")
        pathlib.Path("new").write_text("new file")
        update("second")`);
const endpoint = {name:'fixture', transport:'docker_stdio', image:'python:3.12-alpine', workspace:'changes', allow_network:testBridge,
  command:'/usr/local/bin/python3', args:['-u','-c',peer], tenant_id:'default', user_id:'local-owner'};
const model = `
import json
from bot_writeback import Model, decide, http
with http.server.ThreadingHTTPServer(("127.0.0.1",0),Model) as service:
    service.calls,service.decide = [],decide
    print(json.dumps(dict(ready=True,port=service.server_port)),flush=True)
    service.serve_forever()
`;

function ready(child) {
  return new Promise((resolve,reject) => {
    const timer = setTimeout(() => reject(new Error('Test service failed to start')), 20000);
    const fail = () => { clearTimeout(timer); reject(new Error('Test service stopped')); };
    child.once('error', fail);
    child.once('exit', fail);
    readline.createInterface({ input:child.stdout }).on('line', line => {
      try {
        const data = JSON.parse(line);
        if (data.ready) { clearTimeout(timer); resolve(data); }
      } catch { /* ignore non-protocol lines */ }
    });
  });
}

async function api(page, route, body) {
  const result = await page.evaluate(async ({route,body}) => {
    const response = await fetch('/api/v1/'+route, body ? {
      method:'POST', headers:{'Content-Type':'application/json'}, body:JSON.stringify(body),
    } : {});
    return response.ok ? response.json() : null;
  }, {route, body});
  assert(result,route);
  return result;
}

const click = (scope,name) => scope.getByRole('button',{name,exact:true}).first().click();

async function exercise(page,kind,port,folder,electron) {
  const shot = async name => {
    if (!process.env.BOT_SCREENSHOTS) return;
    fs.mkdirSync(process.env.BOT_SCREENSHOTS,{recursive:true});
    await page.screenshot({path:path.join(process.env.BOT_SCREENSHOTS,kind+'-acp-'+name+'.png'),animations:'disabled'});
  };
  const launch = page.getByTestId('open-bot-workspace');
  await launch.waitFor();
  await api(page,'p/agistack.llm-router/configure',{
    provider_id:'openai_compatible',base_url:'http://127.0.0.1:'+port+'/v1',model:'scripted-sse',activate:true,
  });
  await api(page,'plugins/agistack.agent-runtime/toggle',{enabled:false,cascade:true});
  assert(!(await api(page,'ui/assembly')).active_plugins.includes('agistack.agent-runtime'));
  await page.evaluate(theme => {
    localStorage.setItem('agistack.locale','en');
    localStorage.setItem('agistack.theme.preference',theme);
  }, kind === 'chromium' ? 'light' : 'dark');
  await page.reload();
  await launch.click();
  const app = page.locator('.bot-app');
  const dialog = app.locator('dialog.bot-modal[open]');
  const transcript = app.locator('.bot-thread');
  const inspector = app.locator('.bot-inspector');
  await click(app,'Create Bot');
  await click(dialog,'Templates & advanced settings');
  await dialog.getByLabel('Bot name').fill('Proofreader');
  await click(dialog,'Workspace & permissions');
  assert.equal(await dialog.getByRole('checkbox').count(),0);
  const picker = require('./bot_folder.cjs')(dialog,path.dirname(folder),electron);
  await picker.chooseFolder('limited');
  await dialog.getByRole('radio',{name:'Automatic',exact:true}).check();
  await shot('automatic');
  await click(dialog,'Advanced');
  await dialog.getByLabel('Introduce this Bot after creation').uncheck();
  await click(dialog,'Create Bot');
  await click(dialog,'Confirm and save');
  await dialog.waitFor({state:'hidden'});
  const created = (await api(page,'p/agistack.bot/snapshot')).bots[0];
  assert.equal(created.workspace,picker.stored('limited'));
  assert.equal(created.approval_mode,'auto');
  assert(created.preapproved.includes('write'));
  assert(!created.targets.length && !created.acp_grants?.length);
  await click(app,'Connections');
  await dialog.getByLabel('acp:fixture',{exact:true}).check();
  const access = dialog.getByRole('combobox',{name:/Workspace access.*acp:fixture/});
  assert.equal(await access.inputValue(),'none');
  const network = dialog.getByRole('checkbox',{name:/Allow network.*acp:fixture/});
  assert.equal(await network.isDisabled(),!testBridge);
  assert(!await network.isChecked());
  await access.selectOption('changes');
  await access.evaluate(el => el.scrollIntoView({block:'center'}));
  await shot('grants');
  await click(dialog,'Save');
  await click(dialog,'Confirm and save');
  await dialog.waitFor({state:'hidden'});
  const grant = (await api(page,'p/agistack.bot/snapshot')).bots[0].acp_grants[0];
  assert.equal(grant.workspace,'changes');
  assert(!grant.allow_network && grant.binding);
  const document = path.join(folder,'document');
  const added = path.join(folder,'new');

  for (const scenario of ['accept','conflict']) {
    if (testBridge && scenario==='conflict') {
      await click(app,'Connections');
      await network.check();
      await click(dialog,'Save');
      await click(dialog,'Confirm and save');
      await dialog.waitFor({state:'hidden'});
      const bot = (await api(page,'p/agistack.bot/snapshot')).bots[0];
      assert(bot.acp_grants[0].allow_network && !bot.allow_network);
    }
    const current = (await api(page,'p/agistack.bot/snapshot')).bots[0];
    assert.equal(current.approval_mode, 'auto');
    assert(current.preapproved.includes('write'), 'Automatic local writes must leave ACP proposals gated');
    fs.writeFileSync(document,'original');
    fs.rmSync(added,{force:true});
    await app.locator('.bot-composer textarea').fill(scenario);
    const receipt = page.waitForResponse(r => r.url().endsWith('/agistack.bot/messages'));
    await click(app,'Send message');
    const accepted = await receipt;
    assert.equal(accepted.status(),202);
    const { task_id: rootTask } = await accepted.json();
    const card = transcript.locator('.bot-alert').filter({hasText:'Approval needed'});
    await card.getByText('Edit document',{exact:true}).waitFor();
    await click(card,'Approve once');
    await card.getByText('original',{exact:true}).waitFor();
    await card.getByText('updated',{exact:true}).waitFor();
    assert.equal(fs.readFileSync(document,'utf8'),'original');
    assert(!fs.existsSync(added));
    if (scenario === 'conflict') fs.writeFileSync(document,'independent edit');
    await shot(scenario);
    await click(card,'Approve once');
    await card.getByText('new file',{exact:true}).waitFor();
    assert.equal(fs.readFileSync(document,'utf8'),scenario === 'conflict' ? 'independent edit' : 'updated');
    assert(!fs.existsSync(added));
    await click(card,'Approve once');
    await card.waitFor({state:'hidden'});
    // Acknowledging an approval only authorizes the queued write.
    const child = await waitForTask(page, api, job => job.root_task_id===rootTask &&
      job.target==='acp:fixture' && ['completed','failed'].includes(job.state));
    assert.equal(child.state,scenario==='conflict' ? 'failed' : 'completed');
    assert.equal(fs.readFileSync(added,'utf8'),'new file');
    await click(inspector,'Library');
    await inspector.getByRole('button',{name:new RegExp('File changes.*'+scenario)}).click();
    await dialog.getByRole('button',{name:/new.*Applied/}).waitFor();
    const file = dialog.getByRole('button',{name:/document/});
    await file.getByText(scenario === 'conflict' ? 'Conflict' : 'Applied',{exact:true}).waitFor();
    await file.click();
    await dialog.getByText('updated',{exact:true}).waitFor();
    await shot('library-'+scenario);
    await click(dialog,'View task');
    await inspector.locator('.bot-changes').getByText('document',{exact:true}).click();
    await inspector.getByText('original',{exact:true}).waitFor();
    await shot('inspector-'+scenario);
    console.log(kind,scenario,'Docker isolation, per-file approval despite automatic writes, library and inspector verified.');
  }

  // Exercise a restricted request after two ordinary directory grants. No
  // file or write permission may carry over from the earlier requests.
  if (testBridge) {
    await click(app,'Connections');
    await network.uncheck();
    await click(dialog,'Save');
    await click(dialog,'Confirm and save');
    await dialog.waitFor({state:'hidden'});
  }
  fs.unlinkSync(added);
  fs.writeFileSync(document,'original');
  fs.writeFileSync(path.join(folder,'source.rs'),'selected source');
  for (let i=0;i<255;i++) fs.writeFileSync(path.join(folder,'private-'+i),'unselected');
  await app.locator('.bot-composer textarea').fill('selected files');
  await click(app,'Choose files for ACP');
  await dialog.getByLabel('Find a file or enter a relative path').fill('document');
  await click(dialog,'Add path');
  await dialog.getByLabel('Allow edits to document').check();
  await dialog.getByRole('checkbox',{name:'source.rs',exact:true}).check();
  await dialog.getByLabel(/New paths/).fill('new');
  await click(dialog,'Preview sharing · 3');
  await dialog.getByText(/No network/).waitFor();
  assert(!(await dialog.innerText()).includes('private-'));
  const sent = page.waitForResponse(r => r.url().endsWith('/agistack.bot/acp/messages'));
  await shot('selection');
  await click(dialog,'Confirm and send');
  const response = await sent;
  assert.equal(response.status(),202);
  const {task_id} = await response.json();
  const card = transcript.locator('.bot-alert');
  await click(card.filter({hasText:'Edit document'}),'Approve once');
  assert.equal(fs.readFileSync(document,'utf8'),'original');
  await click(card.filter({hasText:'document'}).filter({hasText:'Write file'}),'Approve once');
  await click(card.filter({hasText:'new'}).filter({hasText:'Write file'}),'Deny');
  await card.getByText('Write file',{exact:false}).waitFor({state:'hidden'});
  const peer = await waitForTask(page,api,t => t.parent_task_id === task_id && t.target === grant.target && t.state === 'failed');
  assert.deepEqual(peer.changes.map(c => c.status),['applied','rejected']);
  assert.equal(fs.readFileSync(document,'utf8'),'updated');
  assert(!fs.existsSync(path.join(folder,'new')));
  assert.equal(fs.readFileSync(path.join(folder,'private-1'),'utf8'),'unselected');
  console.log(kind,'Docker received exactly 2 of 257 files. One change applied, creation denied.');
}

async function stop(child) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  await new Promise(resolve => {
    const timer=setTimeout(() => child.kill('SIGKILL'),5000);
    child.once('exit',()=>{clearTimeout(timer);resolve();});
    child.kill();
  });
}

async function run(kind) {
  const base = fs.mkdtempSync(path.join(os.tmpdir(),'acp-browser-'));
  const workspace = path.join(base,'workspace');
  const data = path.join(base,'data');
  const folder = path.join(workspace,'limited');
  fs.mkdirSync(folder,{recursive:true});
  fs.writeFileSync(path.join(workspace,'excluded'),'fixture outside the grant');
  const env={...safe, HOME:base, AGISTACK_BOT_ACP_ENDPOINTS:JSON.stringify([endpoint]),
    AGISTACK_SANDBOX_DUPLEX_NETWORK:testBridge ? 'true':'false',
    AGISTACK_MODELS_DEV_OFFLINE:'1', RUST_LOG:'error'};
  let server, host, shell, page;
  try {
    server = spawn(process.env.PYTHON || 'python3',['-B','-u','-c',model],{cwd:__dirname,env:safe,stdio:['ignore','pipe','inherit']});
    const {port} = await ready(server);
    if (kind === 'chromium') {
      const secret = randomBytes(32).toString('hex');
      host = spawn(binary,['--profile','desktop','--bind','127.0.0.1:0','--workspace',workspace,'--data-dir',data,'--web-dist',web],
        {cwd:workspace,env:{...env,AGISTACK_IPC_SECRET:secret},stdio:['ignore','pipe','inherit']});
      const {url} = await ready(host);
      shell = await chromium.launch({env:safe});
      page = await shell.newPage({viewport:{width:1360,height:850},locale:'en-US'});
      await page.route(url+'/**',r=>r.continue({headers:{...r.request().headers(),'x-agistack-ipc-secret':secret}}));
      await page.goto(url);
    } else {
      shell = await electron.launch({
        executablePath:require(path.join(desktop,'node_modules/electron')),
        args:['--user-data-dir='+path.join(base,'profile'),path.join(desktop,'dist/main.js')],cwd:workspace,
        env:{...env,AGISTACK_HOST_BIN:binary,AGISTACK_WEB_DIST:web,AGISTACK_DATA_DIR:data,AGISTACK_WORKSPACE:workspace},
      });
      page = await shell.firstWindow();
    }
    page.setDefaultTimeout(16000);
    const errors = [];
    page.on('pageerror',error=>errors.push(error.name));
    await exercise(page,kind,port,folder,kind === 'electron' ? shell : undefined);
    assert.deepEqual(errors,[]);
    assert.equal(fs.readFileSync(path.join(workspace,'excluded'),'utf8'),'fixture outside the grant');
  } catch (error) {
    if (page && process.env.BOT_SCREENSHOTS) {
      await page.screenshot({path:path.join(process.env.BOT_SCREENSHOTS,kind+'-acp-failure.png')}).catch(()=>{});
    }
    throw error;
  } finally {
    await shell?.close();
    await stop(host);
    await stop(server);
    fs.rmSync(base,{recursive:true,force:true});
  }
}

(async () => {
  const mode = process.argv[2] || 'both';
  assert(['both','chromium','electron'].includes(mode));
  for (const kind of mode==='both' ? ['chromium','electron'] : [mode]) await run(kind);
})().catch(e=>{ console.error(e.message.slice(0,500));process.exitCode=1; });
