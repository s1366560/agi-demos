// Optional native acceptance. Build the host, web and desktop first. See docs/bot-routines.md.
// Defaults to isolated Hosts and the scripted SSE service in bot_http.py.
// Opt in to provider charges with node tests/bot_ui.cjs both --deepseek.
const assert = require('node:assert/strict');
const { execFileSync, spawn } = require('node:child_process');
const { randomBytes } = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const readline = require('node:readline');
const { chromium, _electron: electron } = require('playwright');

const root = path.resolve(__dirname, '..');
const dist = path.join(root, 'apps/web/dist');
const desktop = path.join(root, 'apps/desktop');
const hostBin = process.env.AGISTACK_HOST_BIN || path.join(root, 'target/debug/agistack-host');
const output = process.env.BOT_SCREENSHOTS;
const options = process.argv.slice(2);
const live = options.includes('--deepseek');
const mode = options.find(arg => arg !== '--deepseek') || 'both';
const python = process.env.PYTHON || 'python3';
const safeEnv = Object.fromEntries(['HOME','LOGNAME','PATH','LANG','TMPDIR','SHELL','USER','TERM',
  '__CF_USER_TEXT_ENCODING','DISPLAY','XAUTHORITY','XDG_RUNTIME_DIR','WAYLAND_DISPLAY']
  .filter(key => !!process.env[key]).map(key => [key, process.env[key]]));

function ready(child) {
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error('No readiness handshake')), 20000);
    child.once('exit', code => { clearTimeout(timeout); reject(new Error('Child stopped with ' + code)); });
    child.once('error', reject);
    readline.createInterface({input:child.stdout}).on('line', line => {
      try {
        const msg = JSON.parse(line);
        if (msg.ready) { clearTimeout(timeout); resolve(msg); }
      } catch { /* Ignore non-protocol output. */ }
    });
  });
}

async function api(page, route, body) {
  const { status, value } = await page.evaluate(async ({route, body}) => {
    const response = await fetch('/api/v1/' + route, body ? {
      method:'POST', headers:{'Content-Type':'application/json'}, body:JSON.stringify(body),
    } : {});
    return { status:response.status, value:response.ok ? await response.json() : null };
  }, {route, body});
  assert.equal(status, 200, route);
  return value;
}

async function locale(page, lang, theme) {
  await page.evaluate(([lang, theme]) => {
    localStorage.setItem('agistack.locale', lang);
    localStorage.setItem('agistack.theme.preference', theme);
  }, [lang, theme]);
  await page.reload();
  await page.getByTestId('open-bot-workspace').waitFor();
  assert.equal(await page.locator('html').getAttribute('data-theme'), theme);
}

async function screenshot(page, kind, label) {
  if (!output) return;
  fs.mkdirSync(output, {recursive:true});
  await page.screenshot({path: path.join(output, kind+'-'+label+'.png'), animations:'disabled'});
}

// Electron spawns its Host itself. Keep provider credentials out of Electron,
// the renderer, command-line arguments and disk by handing them to the Host
// via a private, one-shot FIFO inside this test's temporary directory.
function electronHost(base) {
  if (!live) return {env:{AGISTACK_HOST_BIN:hostBin}};
  assert(process.platform !== 'win32', 'Live Electron verification requires a Unix FIFO');
  const pipe = path.join(base,'credential.pipe');
  const launcher = path.join(base,'launch-host');
  execFileSync('mkfifo',['-m','600',pipe],{env:safeEnv});
  fs.writeFileSync(launcher, [
    '#!/bin/sh', 'set -eu', 'IFS= read -r DEEPSEEK_API_KEY < "$BOT_TEST_PIPE"',
    'export DEEPSEEK_API_KEY', 'exec "$BOT_TEST_HOST" "$@"', '',
  ].join('\n'), {mode:0o700});
  const fd = fs.openSync(pipe, fs.constants.O_RDWR | fs.constants.O_NONBLOCK);
  try {
    const value = Buffer.from(process.env.DEEPSEEK_API_KEY + '\n');
    assert.equal(fs.writeSync(fd,value), value.length);
  } catch (err) {
    fs.closeSync(fd);
    throw err;
  }
  return {
    env:{AGISTACK_HOST_BIN:launcher, BOT_TEST_PIPE:pipe, BOT_TEST_HOST:hostBin},
    close() {
      fs.closeSync(fd);
      fs.unlinkSync(pipe);
      fs.unlinkSync(launcher);
    },
  };
}

async function exerciseDeepSeek(page, kind, workspace) {
  const launch = page.getByTestId('open-bot-workspace');
  await launch.waitFor();
  await api(page,'plugins/agistack.agent-runtime/toggle',{enabled:false,cascade:true});
  const active = (await api(page,'ui/assembly')).active_plugins;
  assert(!active.includes('agistack.agent-runtime') && active.includes('agistack.bot'));
  await locale(page,'zh-CN',kind === 'chromium' ? 'light' : 'dark');
  const app = page.locator('.bot-app');
  const dialog = app.locator('dialog.bot-modal[open]');
  const click = (scope, name) => scope.getByRole('button',{name, exact:true}).first().click();
  await launch.click();
  await click(app,'新建 Bot');
  await click(dialog,'模板与高级设置');
  await click(dialog,'模型与上下文');
  const select = dialog.getByRole('combobox',{name:'Bot 模型'});
  const option = select.locator('option').filter({hasText:'deepseek/deepseek-flash'});
  await option.waitFor({state:'attached'});
  await select.selectOption(await option.getAttribute('value'));
  await click(dialog,'基本信息');
  await click(dialog,'数据分析');
  const name = '转化率分析';
  await dialog.getByLabel('名称',{exact:true}).fill(name);
  await screenshot(page,kind,'deepseek-model');
  await click(dialog,'高级');
  await dialog.getByLabel('创建后介绍职责和可用能力').uncheck();
  await click(dialog,'新建 Bot');
  await dialog.waitFor({state:'hidden'});
  await app.locator('.bot-top').getByText(name,{exact:true}).first().waitFor();
  const initial = await api(page,'p/agistack.bot/snapshot');
  assert.equal(initial.bots.length,1);
  const bot = initial.bots[0];
  assert(bot.provider === 'deepseek' && bot.model === 'deepseek-flash');
  assert(!bot.workspace && !bot.tools.length && !bot.targets.length && !bot.allow_network && !bot.allow_public_links);
  assert(!initial.tasks.length && !initial.messages.length);
  const text = '仅用这组虚构数据计算。上周 600 次访问、84 次注册，本周 800 次访问、128 次注册。请用中文简述两周转化率、相差几个百分点和相对增长率，百分比保留两位小数，并写出公式。';
  await app.locator('.bot-composer textarea').fill(text);
  const receipt = page.waitForResponse(r => r.url().endsWith('/agistack.bot/messages'));
  const started = Date.now();
  await click(app,'发送消息');
  const response = await receipt;
  assert.equal(response.status(),202);
  const {task_id} = await response.json();
  const ack = Date.now() - started;
  const {task, snapshot} = await verifyDeepSeekAnswer(page, kind, task_id);
  assert.equal(snapshot.messages.filter(m => m.from === 'user').length,1);
  assert.deepEqual(fs.readdirSync(workspace),[]);
  console.log(kind, 'DeepSeek Flash, Agent disabled, 14%, 16%, +2 pp and +14.29% verified.',
    {ack_ms:ack, elapsed_ms:Date.now()-started, tokens:task.tokens});
}

async function verifyDeepSeekAnswer(page, kind, task_id) {
  // The chat row has no status badge. Match the persisted result to its
  // rendered message so a progress update cannot satisfy this check.
  const deadline = Date.now() + 125000;
  let snapshot, task;
  do {
    snapshot = await api(page,'p/agistack.bot/snapshot');
    task = snapshot.tasks.find(t => t.task_id === task_id);
    if (task && ['completed','failed','cancelled','unknown','waiting_input','waiting_approval'].includes(task.state)) break;
    await new Promise(resolve => setTimeout(resolve, 500));
  } while (Date.now() < deadline);
  assert(task?.state === 'completed', 'DeepSeek task did not complete');
  const results = snapshot.messages.filter(m => m.type === 'task.result' && m.task_id === task_id);
  assert.equal(results.length,1);
  assert.equal(snapshot.messages.filter(m => m.from === 'user' && m.task_id === task_id).length,1);
  const reply = page.locator('.bot-thread [data-message-id="' + results[0].message_id + '"] .bot-response .message-body');
  await reply.waitFor({state:'visible'});
  // The renderer loads on demand. Check the actual typeset output before
  // reading numbers so a raw TeX fallback cannot pass as a rendered result.
  const formulas = task.result.match(/\\\(.*?\\\)/g) ?? [];
  if (formulas.length) {
    await reply.locator('.katex-html').nth(formulas.length - 1).waitFor({state:'visible'});
    await page.evaluate(() => document.fonts.ready.then(() => true));
    assert.equal(await reply.locator('.md-formula').evaluateAll(items =>
      items.filter(item => item.scrollHeight > item.clientHeight).length), 0, 'Clipped formula');
  }
  const visible = (await reply.innerText()).normalize('NFKC').replace(/\s/g,'')
    .replace(/\\%/g,'%').replace(/\\[()]/g,'');
  await screenshot(page,kind,'deepseek-answer');
  for (const field of [/(?<![\d.])14(?:\.0+)?%/, /(?<![\d.])16(?:\.0+)?%/, /(?<![\d.])2(?:\.0+)?个百分点/, /(?<![\d.])14\.29%/]) {
    assert(field.test(visible), 'Unexpected conversion result, inspect the answer screenshot');
  }
  return {task, snapshot};
}

async function exercise(page, kind, model, workspace, shell) {
  const shot = label => screenshot(page, kind, label);
  const app = page.locator('.bot-app');
  const dialog = app.locator('dialog.bot-modal[open]');
  const inspector = app.locator('.bot-inspector');
  const transcript = app.locator('.bot-thread');
  const input = app.locator('.bot-composer textarea');
  const click = (scope, name) => scope.getByRole('button',{name, exact:true}).first().click();
  const shown = (scope, text) => scope.getByText(text, {exact:true}).first().waitFor();
  const open = page.getByTestId('open-bot-workspace');
  const closeModal = async () => {
    await page.keyboard.press('Escape');
    await dialog.waitFor({state:'hidden'});
    assert(await app.isVisible());
  };
  const reply = async text => {
    await input.fill(text);
    const receipt = page.waitForResponse(r => r.url().endsWith('/agistack.bot/messages'));
    await click(app,'Send message');
    const response = await receipt;
    assert.equal(response.status(),202);
    const sent = await response.json();
    assert(sent.message_id && sent.request_id && sent.task_id);
    await shown(transcript,text);
    return sent.task_id;
  };
  const permissions = require('./bot_permissions.cjs')(page, workspace, api, shot, reply, model.python,
    kind === 'electron' ? shell : undefined);
  const createBot = async (name, selected) => {
    await click(app,'Create Bot');
    await click(dialog,'Templates & advanced settings');
    await click(dialog,'Data analyst');
    await dialog.getByLabel('Bot name').fill(name);
    await click(dialog,'Suggest setup');
    await shown(dialog,'Apply suggestions');
    if (selected) await shot('create');
    await click(dialog,'Apply suggestions');
    assert.equal(await dialog.getByLabel('Role',{exact:true}).inputValue(),'Analyst');
    await click(dialog,'Workspace & permissions');
    await permissions.expectDefaults();
    if (selected) {
      await permissions.chooseFolder('review-alpha');
      await shot('permissions-ask');
    }
    await click(dialog,'Advanced');
    assert(await dialog.getByLabel('Introduce this Bot after creation').isChecked());
    await click(dialog,'Create Bot');
    if (selected) await click(dialog,'Confirm and save');
    await dialog.waitFor({state:'hidden'});
    await shown(app.locator('.bot-top'),name);
    await shown(transcript,'I can check conversion rates. Send visits and registrations to begin.');
    await permissions.checkCreated(name,selected);
  };

  await open.waitFor();
  await locale(page,'en','dark');
  const config = await api(page,'p/agistack.llm-router/configure',{
    provider_id:'openai_compatible', base_url:'http://127.0.0.1:'+model.port+'/v1',
    model:'scripted-sse', activate:true,
  });
  assert(config.ok);
  const newSession = async () => {
    if (kind === 'electron') {
      await shell.evaluate(({ Menu }) => {
        const items = Menu.getApplicationMenu().items.flatMap(m => m.submenu?.items ?? []);
        const item = items.find(i => i.accelerator === 'CmdOrCtrl+N');
        if (!item) throw new Error('Native session command missing');
        item.click();
      });
    } else {
      await page.keyboard.press('Control+n');
    }
  };
  await require('./bot_workspace.cjs')(page, kind, workspace, api, shot, newSession);
  const original = page.locator('.composer-textarea').first();
  const originalVisible = await original.isVisible();
  if (originalVisible) await original.fill('Draft left on the workbench');
  await open.click();
  await shown(app,'Create your first Bot');
  await createBot('Reviewer',false);
  await createBot('Coordinator',true);
  await permissions.connect();
  await permissions.testModes();
  console.log(kind, 'private Bots created with opt-in access and introductions');

  await reply('multi');
  const approve = transcript.getByRole('button',{name:'Approve once'});
  await approve.waitFor();
  await reply('parallel');
  await shown(transcript,'independent result');
  assert(await approve.isEnabled());
  await shot('approval');
  await approve.click();
  await shown(transcript,'combined output');
  const cancelId = await reply('cancel');
  await approve.waitFor();
  await inspector.getByRole('button',{name:/^Tasks/}).click();
  await inspector.locator('.bot-tree > .bot-entry').filter({hasText:'cancel'}).first().click();
  await click(inspector,'Cancel task');
  await transcript.locator('.bot-transfer').filter({hasText:'Cancelled'}).first().waitFor();
  const tasks = (await api(page,'p/agistack.bot/snapshot')).tasks;
  assert(tasks.filter(t => t.root_task_id === cancelId).every(t => t.state === 'cancelled'));
  assert(fs.existsSync(path.join(workspace,'cancel-observed')));
  console.log(kind, 'parallel answer, internal and ACP work, one-time approval and confirmed cancellation');

  // Only discard the JS acknowledgement. The real Host has already committed
  // the request and Electron's own network layer still authenticates it.
  await page.evaluate(() => {
    const original = window.fetch.bind(window);
    const ids = [];
    window.submittedIds = ids;
    window.fetch = async (url, init) => {
      if (init?.method !== 'POST' || !String(url).endsWith('/agistack.bot/messages')) {
        return original(url, init);
      }
      ids.push(JSON.parse(init.body).message_id);
      const response = await original(url, init);
      if (response.status === 202 && ids.length === 1) {
        await response.json();
        throw new TypeError('Synthetic lost acknowledgement');
      }
      return response;
    };
  });
  await input.fill('standalone');
  await click(app, 'Send message');
  const echoes = transcript.getByText('standalone', {exact:true});
  const responses = transcript.getByText('independent result', {exact:true});
  await responses.nth(1).waitFor();
  await reply('standalone');
  await responses.nth(2).waitFor();
  const submitted = await page.evaluate(() => window.submittedIds);
  assert.equal(submitted.length, 2);
  assert.notEqual(submitted[0], submitted[1]);
  const history = await api(page, 'p/agistack.bot/snapshot');
  assert.equal(history.messages.filter(m => submitted.includes(m.message_id)).length, 2);
  assert.equal(await echoes.count(), 2);
  await input.fill('Unsent Bot draft');
  await click(app,'Back to workbench');
  await app.waitFor({state:'hidden'});
  if (originalVisible) assert.equal(await original.inputValue(),'Draft left on the workbench');
  await api(page,'plugins/agistack.agent-runtime/toggle',{enabled:false,cascade:true});
  const active = (await api(page,'ui/assembly')).active_plugins;
  assert(!active.includes('agistack.agent-runtime') && active.includes('agistack.bot'));
  await page.reload();
  await open.click();
  await click(app,'Coordinator');
  await page.waitForFunction(() => document.querySelector('.bot-composer textarea')?.value === 'Unsent Bot draft');
  await input.fill('');
  assert.equal(await echoes.count(), 2);
  console.log(kind, 'lost receipt, two identical messages with unique IDs and draft after reload passed');
  await click(inspector,'Library');
  await click(inspector,'Add material');
  await click(dialog,'Public link');
  assert(await dialog.getByRole('button',{name:'Save'}).isDisabled());
  await click(dialog,'File');
  await dialog.getByLabel('Choose file').setInputFiles({name:'sample.md',mimeType:'text/markdown',
    buffer:Buffer.from('Synthetic registrations: 84 / 600 and 128 / 800.')});
  await click(dialog,'Save');
  await dialog.waitFor({state:'hidden'});
  await inspector.getByText('sample.md',{exact:true}).first().click();
  await dialog.getByText(/Synthetic registrations/).first().waitFor();
  await shot('material');
  await closeModal();

  await click(app,'Manage Bots and groups');
  await click(dialog,'New group');
  await dialog.getByLabel('Group name').fill('Conversion review');
  await dialog.getByLabel('Coordinating Bot').selectOption({label:'Coordinator'});
  // The initial coordinator follows server ordering, which can put the
  // freshly duplicated Bot first. Keep exactly one eligible reviewer.
  await dialog.getByLabel('Copy',{exact:true}).uncheck();
  await dialog.getByLabel('Reviewer',{exact:true}).check();
  await click(dialog,'Save group');
  await dialog.waitFor({state:'hidden'});
  await shown(app.locator('.bot-top'),'Conversion review');
  await reply('review tables');
  const verified='Verified 84/600 = 14%, 128/800 = 16%. Up 2 percentage points.';
  await shown(transcript, verified);
  await shot('group');
  const sentCard = transcript.getByRole('button',{name:/View exchange.*Reviewer/}).first();
  const exchange = app.getByRole('region',{name:'Collaboration transcript'});
  await input.fill('Unsent follow-up');
  await sentCard.click();
  await shown(exchange,'Read-only');
  await shown(exchange,'14% to 16%');
  assert.equal(await exchange.locator('textarea,input').count(),0);
  assert(await exchange.locator('article[aria-current=location]').first().isVisible());
  await shot('exchange');
  await click(exchange,'Back to conversation');
  assert.equal(await input.inputValue(),'Unsent follow-up');
  const receipt = transcript.getByRole('button',{name:/Result from Reviewer/}).first();
  await receipt.click();
  await shown(exchange.locator('article[aria-current=location]'),'14% to 16%');
  await page.keyboard.press('Escape');
  await exchange.waitFor({state:'hidden'});
  assert(await receipt.evaluate(el => document.activeElement === el));
  await input.fill('');
  console.log(kind, 'Agent disabled, scoped file preview, group delegation and read-only exchange');

  await inspector.locator('.bot-routine-preview').click();
  await click(dialog,'New report');
  await dialog.getByLabel('Name',{exact:true}).fill('Weekly conversion review');
  await dialog.getByLabel('Frequency').selectOption('weekly');
  await dialog.getByLabel('Time zone').fill('Asia/Shanghai');
  assert(!(await dialog.getByLabel('Enable on save').isChecked()));
  await shot('weekly');
  await click(dialog,'Save');
  await click(dialog,'Resume');
  await click(dialog,'Pause');
  await shown(dialog,'Resume');
  await click(dialog,'Run now');
  const archivePage = page.waitForResponse(r => r.url().includes('/agistack.bot/runs?routine_id='));
  await dialog.locator('summary').filter({hasText:'Run history'}).click();
  assert.equal((await archivePage).status(), 200);
  await shown(dialog,'Completed');
  await shot('history');
  await closeModal();
  await shown(transcript,'independent result');
  await click(inspector,'Library');
  await shown(inspector,'review tables');
  await shot('library');
  await permissions.checkLegacy();

  // Quick creation and single-request access must leave the Bot unbound.
  await click(app,'Create Bot');
  await dialog.getByLabel('Bot name').fill('Quick review');
  assert.equal(await dialog.getByLabel('Bot model').count(),0);
  await shot('quick-create');
  await click(dialog,'Create Bot');
  await dialog.waitFor({state:'hidden'});
  await shown(transcript,'I can check conversion rates. Send visits and registrations to begin.');
  const packageRequest = await reply('Compare packages');
  await shown(transcript,'Compare both packages or only the first?');
  await reply('How many days in a week?');
  await shown(transcript,'Seven days.');
  assert.equal(await app.locator('.bot-queue').count(),0);
  assert.equal(await app.locator('.bot-main').getByText(/^(Needs input|Completed|Add details|Delivered)$/).count(),0);
  assert.equal(await app.getByText('Needs input',{exact:true}).count(),0);
  await shown(inspector,'Compare both packages or only the first?');
  await shot('question');
  const packageReply = await reply('Both packages');
  await shown(transcript,'Both packages checked.');
  const packagesDone = await api(page,'p/agistack.bot/snapshot');
  assert.equal(packagesDone.tasks.find(t => t.task_id === packageRequest).state,'completed');
  assert.equal(packagesDone.tasks.find(t => t.task_id === packageReply).related_task_id,packageRequest);
  assert.equal(await transcript.getByText('Scope confirmed').count(),0);
  assert.equal(await app.locator('.bot-main').getByText(/^(Needs input|Completed|Add details|Delivered)$/).count(),0);
  await shot('continued');
  console.log(kind,'plain response continued the right task after an independent question, no status badges or duplicate answer');
  fs.writeFileSync(path.join(workspace,'review-alpha','one-time.txt'),'first\nevidence-line\nlast\n');
  await input.fill('one-time read');
  await click(app,'Mention or reply');
  await click(app,'Choose workspace');
  await permissions.chooseFolder('review-alpha');
  await click(dialog,'Read only for this request');
  await dialog.waitFor({state:'hidden'});
  assert.equal(await input.inputValue(),'one-time read');
  const pending = await api(page,'p/agistack.bot/snapshot');
  assert(!pending.tasks.some(t => t.objective === 'one-time read'));
  await shot('one-time');
  const reading = await reply('one-time read');
  await shown(transcript,'Read the selected line.');
  const after = await api(page,'p/agistack.bot/snapshot');
  const readTask = after.tasks.find(t => t.task_id === reading);
  assert.equal(readTask.once_workspace,true);
  const proof = readTask.read_receipts[0];
  assert.equal(proof.path,'one-time.txt');
  assert.deepEqual(proof.model_ranges,[[2,2]]);
  assert.equal(proof.returned_lines,1);
  const quick = after.bots.find(b => b.name === 'Quick review');
  assert(!quick.workspace && !quick.model && !quick.tools.length && !quick.targets.length);
  await reply('check one-time access');
  await shown(transcript,'No workspace assigned.');
  console.log(kind,'quick creation, one-time read, original draft and next-request isolation verified');
  if (kind === 'electron') {
    if (await inspector.isVisible()) await click(inspector,'Close');
    const zoom = value => shell.evaluate(({ BrowserWindow }, factor) => {
      BrowserWindow.getAllWindows().find(w => w.isVisible()).webContents.setZoomFactor(factor);
    }, value);
    await input.fill('Keep text while zooming');
    const width = await page.evaluate(() => window.innerWidth);
    try {
      await zoom(2);
      await page.waitForFunction(w => innerWidth <= w / 2 + 1, width);
      await input.focus();
      assert(await input.isVisible());
      assert.deepEqual(await app.locator('.bot-main,.bot-dock,.bot-top,.bot-thread,.bot-scroll').evaluateAll(nodes =>
        nodes.filter(node => node.scrollWidth > node.clientWidth + 1).map(node => node.className)), []);
      await shot('zoom');
    } finally { await zoom(1); }
    await page.waitForFunction(w => innerWidth >= w - 1, width);
    assert.equal(await input.inputValue(),'Keep text while zooming');
    await input.fill('');
    console.log(kind,'200% renderer zoom, text entry and horizontal overflow verified');
  }
  await click(app,'Back to workbench');
  await locale(page,'zh-CN','light');
  await open.click();
  await click(app,'Conversion review');
  await shown(transcript,verified);
  await shot('zh-light');
  if (kind === 'chromium') {
    await page.setViewportSize({width:390,height:800});
    await click(inspector,'资料库');
    await shown(inspector,'review tables');
    await shot('zh-narrow-library');
    await click(inspector,'关闭');
    await shot('zh-narrow-chat');
  } else {
    // Exercise the real desktop minimum without disabling the window's bounds.
    await shell.evaluate(({BrowserWindow}) => {
      const win = BrowserWindow.getAllWindows()[0];
      win.setSize(...win.getMinimumSize());
    });
    await page.waitForFunction(() => window.innerWidth <= 960);
  }
  await permissions.checkChinese();
  await click(app,'返回工作台');
  await app.waitFor({state:'hidden'});
  console.log(kind, 'routine history and delivery, persisted results, locale and theme passed');
}

async function run(kind) {
  const base = fs.mkdtempSync(path.join(os.tmpdir(),'agi-bot-accept-'));
  const workspace = path.join(base,'workspace');
  const data = path.join(base,'data');
  fs.mkdirSync(workspace);
  const modelProc = live ? undefined : spawn(python, ['-B','-u','-c', [
    'from bot_http import Model, http, json, sys, decide, answer',
    's = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)',
    's.calls = []',
    require('./bot_permissions.cjs').mcpDecisions,
    'print(json.dumps(dict(ready=True, port=s.server_port, python=sys.executable)))',
    's.serve_forever()',
  ].join('\n')], {cwd:__dirname,env:safeEnv,stdio:['ignore','pipe','inherit']});
  let shell, host, page, launcher;
  const errors = [];
  try {
    const model = modelProc && await ready(modelProc);
    const identity = {cwd:workspace,tenant_id:'default',user_id:'local-owner'};
    const peers = !model ? [] : [
      {...identity,name:'fixture',command:model.python,args:['-B','-u',path.join(__dirname,'bot_acp_fixture.py')]},
      {...identity,name:'host',command:hostBin,args:['--profile','acp','--data-dir',path.join(base,'acp')]},
    ];
    const env = {...safeEnv, AGISTACK_BOT_ACP_ENDPOINTS:JSON.stringify(peers), AGISTACK_MODELS_DEV_OFFLINE:'1', RUST_LOG:'error'};
    if (live) Object.assign(env,{HOME:base, LLM_PROVIDER:'deepseek', LLM_MODEL:'deepseek-flash'});
    if (live && process.env.AGISTACK_LLM_FAKE_DNS_HOST === 'api.deepseek.com') {
      env.AGISTACK_LLM_FAKE_DNS_HOST = 'api.deepseek.com';
    }
    if (kind === 'chromium') {
      const secret = randomBytes(32).toString('hex');
      const credentials = live ? {DEEPSEEK_API_KEY:process.env.DEEPSEEK_API_KEY} : {};
      host = spawn(hostBin, ['--profile','desktop','--bind','127.0.0.1:0','--workspace',workspace,'--data-dir',data,'--web-dist',dist],
        {cwd:workspace,env:{...env,...credentials,AGISTACK_IPC_SECRET:secret},stdio:['ignore','pipe',live?'ignore':'inherit']});
      const {url} = await ready(host);
      shell = await chromium.launch({env:safeEnv});
      page = await shell.newPage({viewport:{width:1360,height:850},locale:'en-US'});
      await page.route(url+'/**', route => route.continue({
        headers:{...route.request().headers(),'x-agistack-ipc-secret':secret},
      }));
      await page.goto(url);
    } else {
      launcher = electronHost(base);
      shell = await electron.launch({
        executablePath:require(path.join(desktop,'node_modules/electron')),
        args:['--user-data-dir='+path.join(base,'profile'), path.join(desktop,'dist/main.js')],
        cwd:workspace,
        env:{...env,...launcher.env,AGISTACK_WEB_DIST:dist,AGISTACK_DATA_DIR:data,AGISTACK_WORKSPACE:workspace},
      });
      page = await shell.firstWindow();
    }
    page.setDefaultTimeout(16000);
    page.on('pageerror', e => errors.push(e.message.slice(0,160)));
    page.on('response', response => {
      if (response.url().includes('/p/agistack.bot/') && !response.ok()) {
        errors.push(new URL(response.url()).pathname+' HTTP '+response.status());
      }
    });
    if (live) await exerciseDeepSeek(page,kind,workspace);
    else await exercise(page,kind,model,workspace,shell);
    assert.deepEqual(errors,[]);
  } catch (err) {
    if (page) await screenshot(page,kind,'failure').catch(() => {});
    if (errors.length && !live) console.error(errors);
    throw err;
  } finally {
    launcher?.close?.();
    await shell?.close();
    host?.kill();
    modelProc?.kill();
  }
}

(async () => {
  assert(['both','chromium','electron'].includes(mode) && options.every(arg => arg === mode || arg === '--deepseek'));
  if (live) assert(/^[^\s]{1,512}$/.test(process.env.DEEPSEEK_API_KEY || ''), 'Expected DEEPSEEK_API_KEY for live test');
  for (const kind of mode === 'both' ? ['chromium','electron'] : [mode]) await run(kind);
})().catch(e => {
  // Never print spawn options or provider errors containing live credentials.
  const key = live && process.env.DEEPSEEK_API_KEY;
  const message = key ? e.message.replaceAll(key,'[hidden]') : e.message;
  console.error(message.slice(0,650));
  process.exitCode=1;
});
