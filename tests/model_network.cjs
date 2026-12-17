// Optional live test. Build Host, Web and Electron and provide Playwright as in docs/bot-routines.md.
// Only run on a trusted synthetic DNS proxy. --deepseek authorizes billable requests using
// DEEPSEEK_API_KEY and a temporary exception for https://api.deepseek.com:443.
// NODE_PATH="$pw/node_modules" node tests/model_network.cjs both --deepseek
// Replace both with chromium (Cloud) or electron (Desktop) to test one profile.
'use strict';

const assert = require('node:assert/strict');
const { execFileSync, spawn } = require('node:child_process');
const { randomBytes, randomUUID } = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const readline = require('node:readline');
const { setTimeout: delay } = require('node:timers/promises');

const root = path.resolve(__dirname, '..');
const desktop = path.join(root, 'apps/desktop');
const web = path.resolve(process.env.AGISTACK_WEB_DIST || path.join(root, 'apps/web/dist'));
const hostBin = path.resolve(process.env.AGISTACK_HOST_BIN || path.join(root, 'target/debug/agistack-host'));
const editor = '.chat-workbench textarea.composer-textarea';
const turns = '[data-testid="agent-timeline"] [data-testid^="timeline-turn-"]';
const challenge = '请心算 47 加 38，只回复结果的两位阿拉伯数字。不要使用工具或读取文件。';
const draft = 'Unsent recovery draft';
const model = 'deepseek-flash';
const email = 'admin@example.test';
let stage = 'setup';

function environment(base) {
  const safe = ['PATH', 'LANG', 'USER', 'LOGNAME', 'SHELL', 'DISPLAY', 'XAUTHORITY',
    'XDG_RUNTIME_DIR', 'WAYLAND_DISPLAY', '__CF_USER_TEXT_ENCODING'];
  return {
    ...Object.fromEntries(safe.filter(k => process.env[k]).map(k => [k, process.env[k]])),
    HOME: path.join(base, 'home'), TMPDIR: base,
    AGISTACK_WORKSPACE: path.join(base, 'work'), AGISTACK_DATA_DIR: path.join(base, 'data'),
    AGISTACK_WEB_DIST: web, AGISTACK_MODELS_DEV_OFFLINE: '1',
    LLM_PROVIDER: 'deepseek', LLM_MODEL: model, RUST_LOG: 'error',
  };
}

function ready(host) {
  return new Promise((resolve, reject) => {
    const fail = () => { clearTimeout(timer); reject(new Error('Host startup failed')); };
    const timer = setTimeout(fail, 30000);
    host.once('exit', fail);
    host.once('error', fail);
    readline.createInterface({ input: host.stdout }).on('line', line => {
      let message;
      try { message = JSON.parse(line); } catch { return; }
      if (!message?.ready) return;
      clearTimeout(timer);
      if (message.profile !== 'cloud' || message.url !== 'http://127.0.0.1:' + message.port) return fail();
      resolve(message.url);
    });
  });
}

// Pass the provider secret once to the Host, never to Electron, Chromium, arguments or disk.
function desktopLauncher(base, env, key) {
  const pipe = path.join(base, 'key.fifo');
  const launcher = path.join(base, 'launch-host');
  execFileSync('mkfifo', ['-m', '600', pipe], { env });
  fs.writeFileSync(launcher, [
    '#!/bin/sh', 'set -eu', 'IFS= read -r DEEPSEEK_API_KEY < "$TEST_FIFO"',
    'rm -f "$TEST_FIFO"', 'export DEEPSEEK_API_KEY', 'echo $$ > "$TEST_PID"',
    'exec "$TEST_HOST" "$@"', '',
  ].join('\n'), { mode: 0o700 });
  const fd = fs.openSync(pipe, fs.constants.O_RDWR | fs.constants.O_NONBLOCK);
  try {
    const value = Buffer.from(key + '\n');
    assert.equal(fs.writeSync(fd, value), value.length);
  } catch (err) {
    fs.closeSync(fd);
    throw err;
  }
  Object.assign(env, { AGISTACK_HOST_BIN: launcher, TEST_HOST: hostBin, TEST_FIFO: pipe,
    TEST_PID: path.join(base, 'host.pid') });
  return fd;
}

async function login(page, password) {
  await page.getByTestId('host-login-email').fill(email);
  await page.getByTestId('host-login-password').fill(password);
  const [response] = await Promise.all([
    page.waitForResponse(r => r.url().endsWith('/auth/login')),
    page.getByTestId('host-login-submit').click(),
  ]);
  assert(response.ok());
  const auth = await response.json();
  assert(auth.role === 'superadmin' && auth.token);
  return auth.token;
}

function pluginApi(page, token) {
  return async (route, body) => {
    const { status, data } = await page.evaluate(async ({ route, body, token }) => {
      const res = await fetch('/api/v1/p/agistack.' + route, {
        method: body ? 'POST' : 'GET',
        headers: {
          ...(token ? { Authorization: 'Bearer ' + token } : {}),
          ...(body ? { 'Content-Type': 'application/json' } : {}),
        },
        body: body ? JSON.stringify(body) : undefined,
      });
      return { status: res.status, data: res.ok ? await res.json() : null };
    }, { route, body, token });
    assert.equal(status, route === 'bot/messages' ? 202 : 200);
    return data;
  };
}

async function inspect(api, profile, enabled) {
  const current = await api('llm-router/status');
  const policy = await api('llm-router/network-policy');
  const target = policy.endpoints.find(item => item.active);
  assert(current.provider === 'deepseek' && current.model === model);
  assert(policy.profile === profile && policy.can_manage && !policy.managed);
  assert(target?.available && target.provider === 'deepseek' && target.host === 'api.deepseek.com');
  assert(target.scheme === 'https' && target.port === 443 && target.enabled === enabled);
  assert.equal(target.source, enabled ? 'settings' : 'default');
  return { id: target.id, revision: policy.revision };
}

async function askBot(api, id, allowed) {
  stage = allowed ? 'Bot answer' : 'Bot denial';
  const start = Date.now();
  const receipt = await api('bot/messages', {
    message_id: 'test-' + randomUUID(), conversation_id: 'bot:' + id,
    text: allowed ? '仅心算 24 加 39，直接回答阿拉伯数字，不使用工具。' : '心算 13 加 9，不使用工具。',
  });
  const ack = Date.now() - start;
  while (Date.now() - start < 120000) {
    const snap = await api('bot/snapshot');
    const task = snap.tasks.find(t => t.task_id === receipt.task_id);
    if (task && ['completed', 'failed', 'cancelled', 'unknown', 'waiting_input'].includes(task.state)) {
      if (allowed) assert(task.state === 'completed' && /\b63\b/.test(task.result) && task.tokens > 0);
      else assert(task.state === 'failed' && /SSRF_DENIED|synthetic/.test(JSON.stringify(task)));
      console.log(stage, { ack_ms: ack, elapsed_ms: Date.now() - start, tokens: task.tokens });
      return;
    }
    await delay(600);
  }
  throw new Error('Bot timeout');
}

async function askAgent(page) {
  stage = 'Agent denial';
  const create = page.getByTestId('workspace-tree-sidebar').getByTestId('ws-new-session');
  const sidebar = page.getByRole('button', { name: /^(Open sidebar|展开左侧边栏)$/i });
  if (!await create.isVisible() && await sidebar.isVisible()) await sidebar.click();
  await create.click();
  await page.getByTestId('workspace-environment').waitFor();
  await page.locator(editor).waitFor();
  await page.waitForFunction(() => /deepseek.*flash/i.test(
    document.querySelector('[data-testid="composer-model-selector"]')?.title || '',
  ));
  assert.equal(await page.locator(turns).count(), 0);
  assert(!await page.locator(editor).inputValue());
  await page.locator(editor).fill(challenge);
  const [response] = await Promise.all([
    page.waitForResponse(r => r.request().method() === 'POST' && r.url().endsWith('/agistack.agent-runtime/sessions')),
    page.locator('.chat-workbench .composer-send-btn').click(),
  ]);
  assert(response.ok());
  const { session_id } = await response.json();
  await page.waitForFunction(id =>
    document.querySelector('.chat-workbench .session-title-chip')?.dataset.sessionId === id, session_id);
  const turn = page.locator(turns).first();
  const diagnostic = await turn.locator('[data-testid^="turn-network-error-"] code').textContent({ timeout: 90000 });
  assert(/^NET-[0-9A-F]{16}$/.test(diagnostic));
  await page.locator('.pill.err').filter({ hasText: diagnostic }).waitFor({ state: 'hidden' });
  return diagnostic;
}

async function retryAgent(page) {
  stage = 'manual retry';
  await page.getByTestId('llm-network-back').click();
  await page.getByTestId('settings-close-btn').waitFor({ state: 'hidden' });
  assert.equal(await page.locator(turns).count(), 1);
  assert(await page.locator(editor).inputValue() === draft);
  await page.locator(turns).first().locator('.turn-retry-inline-btn').click();
  const reply = page.locator(turns).nth(1).locator('[data-testid^="assistant-reply-"]').last();
  await reply.waitFor({ timeout: 100000 });
  await page.getByTestId('running-status').waitFor({ state: 'hidden', timeout: 100000 });
  assert(/\b85\b/.test(await reply.innerText()));
  assert.equal(await page.locator(turns).count(), 2);
  assert(await page.locator(editor).inputValue() === draft);
  await page.locator(editor).fill('');
  console.log('Agent manual retry returned 85 and preserved the draft');
}

async function change(page, grant) {
  stage = grant ? 'enable exception' : 'revoke exception';
  const test = id => page.getByTestId('llm-network-' + id);
  const check = kind => page.waitForResponse(r =>
    r.url().endsWith('/network-policy/check') && r.request().method() === 'POST' &&
    r.request().postDataJSON().kind === kind, { timeout: 26000 });
  await test('result').waitFor();
  assert((await test('provider').locator('option:checked').innerText()).includes('api.deepseek.com'));
  await page.locator('.llm-net-toggle').click();
  if (grant) await test('ack').check();
  const [saved, dns] = await Promise.all([
    page.waitForResponse(r => r.url().endsWith('/network-policy') && r.request().method() === 'PUT'),
    check('dns'), test('save').click(),
  ]);
  assert(saved.ok() && dns.ok());
  assert.equal((await dns.json()).status, grant ? 'synthetic_allowed' : 'synthetic_blocked');
  if (grant) {
    stage = 'authenticated probe';
    const [probe] = await Promise.all([check('probe'), test('probe').click()]);
    assert(probe.ok() && (await probe.json()).status === 'connected');
  }
}

async function exercise(page, api, profile, checkPid) {
  stage = 'DNS preflight';
  await page.getByTestId('open-bot-workspace').waitFor();
  const initial = await inspect(api, profile, false);
  const dns = await api('llm-router/network-policy/check', { endpoint_id: initial.id, kind: 'dns' });
  if (dns.status !== 'synthetic_blocked') {
    console.log('SKIP', profile, 'requires a trusted synthetic DNS proxy for api.deepseek.com');
    return;
  }
  const bot = await api('bot/bots', {
    name: 'Network QA', provider: 'deepseek', model, approval_mode: 'ask_before_action', introduce: false,
  });
  assert(bot.id && !bot.workspace && !bot.tools.length && !bot.allow_network && !bot.targets.length);
  await askBot(api, bot.id, false);
  const diagnostic = await askAgent(page);
  await page.locator(editor).fill(draft);
  await page.getByTestId('open-network-settings').click();
  await page.getByTestId('llm-network-panel').getByText(diagnostic, { exact: true }).waitFor();
  await change(page, true);
  assert.deepEqual(await inspect(api, profile, true), { ...initial, revision: initial.revision + 1 });
  checkPid();
  await retryAgent(page);
  await askBot(api, bot.id, true);

  stage = 'reopen settings';
  await page.getByTestId('nav-host:settings').click();
  await page.getByTestId('settings-cat-models').click();
  await page.getByTestId('llm-advanced').click();
  await page.getByTestId('llm-tab-network').click();
  await change(page, false);
  await page.getByTestId('settings-close-btn').click();
  await askBot(api, bot.id, false);
  await askAgent(page);
  assert.deepEqual(await inspect(api, profile, false), { ...initial, revision: initial.revision + 2 });
  checkPid();
  console.log('PASS', profile, 'Agent and Bot denied, allowed, then denied again on one Host');
}

async function run(profile, playwright, key) {
  stage = 'launch ' + profile;
  const base = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'agistack-network-')));
  const env = environment(base);
  let shell, page, host, token, fd;
  try {
    for (const dir of ['home', 'work', 'data', 'profile']) fs.mkdirSync(path.join(base, dir));
    if (profile === 'cloud') {
      const password = randomBytes(32).toString('base64url');
      host = spawn(hostBin, ['--profile', profile, '--bind', '127.0.0.1:0',
        '--workspace', env.AGISTACK_WORKSPACE, '--data-dir', env.AGISTACK_DATA_DIR, '--web-dist', web], {
        cwd: env.AGISTACK_WORKSPACE, stdio: ['ignore', 'pipe', 'ignore'],
        env: { ...env, AGISTACK_STORAGE_BACKEND: 'sqlite', SECRET_KEY: randomBytes(40).toString('hex'),
          AGISTACK_BOOTSTRAP_ADMIN_EMAIL: email, AGISTACK_BOOTSTRAP_ADMIN_PASSWORD: password,
          DEEPSEEK_API_KEY: key },
      });
      const url = await ready(host);
      shell = await playwright.chromium.launch({ env });
      page = await shell.newPage({ viewport: { width: 1430, height: 920 }, locale: 'zh-CN' });
      await page.goto(url);
      stage = 'Cloud login';
      token = await login(page, password);
    } else {
      fd = desktopLauncher(base, env, key);
      shell = await playwright._electron.launch({
        executablePath: require(path.join(desktop, 'node_modules/electron')),
        args: ['--user-data-dir=' + path.join(base, 'profile'), path.join(desktop, 'dist/main.js')],
        cwd: env.AGISTACK_WORKSPACE, env,
      });
      page = await shell.firstWindow();
    }
    page.setDefaultTimeout(20000);
    const pid = () => host ? host.pid : Number(fs.readFileSync(env.TEST_PID, 'utf8'));
    const firstPid = pid();
    assert(Number.isSafeInteger(firstPid) && firstPid > 0);
    await exercise(page, pluginApi(page, token), profile, () => {
      assert.equal(pid(), firstPid);
      process.kill(firstPid, 0);
    });
  } finally {
    if (fd !== undefined) fs.closeSync(fd);
    await shell?.close().catch(() => {});
    if (host?.pid && host.exitCode === null && !host.signalCode) {
      const exited = new Promise(resolve => host.once('exit', resolve));
      host.kill();
      const timer = setTimeout(() => host.kill('SIGKILL'), 5000);
      await exited;
      clearTimeout(timer);
    }
    fs.rmSync(base, { recursive: true, force: true, maxRetries: 3 });
  }
}

(async () => {
  const args = process.argv.slice(2);
  const mode = args.find(s => s !== '--deepseek') || 'both';
  if (!['chromium', 'electron', 'both'].includes(mode) || args.some(s => s !== mode && s !== '--deepseek')) {
    console.error('Usage: node tests/model_network.cjs [both|chromium|electron] --deepseek');
    process.exitCode = 1;
    return;
  }
  if (!args.includes('--deepseek')) return console.log('SKIP live requests require --deepseek');
  stage = 'DEEPSEEK_API_KEY validation';
  const key = (process.env.DEEPSEEK_API_KEY || '').trim();
  delete process.env.DEEPSEEK_API_KEY;
  delete process.env.DEBUG;
  delete process.env.PWDEBUG;
  if (!/^\S{1,512}$/.test(key)) throw new Error('Missing provider credential');
  process.umask(0o077);
  stage = 'Playwright import (check NODE_PATH)';
  const playwright = require('playwright');
  if (mode !== 'electron') await run('cloud', playwright, key);
  if (mode !== 'chromium') {
    if (process.platform === 'win32') console.log('SKIP Electron needs a Unix FIFO');
    else await run('desktop', playwright, key);
  }
})().catch(() => {
  // Browser exceptions and spawn details can include credential values.
  console.error('FAIL model network verification during ' + stage);
  process.exitCode = 1;
});
