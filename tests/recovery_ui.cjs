// Opt-in local recovery acceptance. Requires Playwright, make and the dev ports.
// NODE_PATH=/path/to/node_modules node tests/recovery_ui.cjs
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {spawn} = require('node:child_process');
const {randomBytes} = require('node:crypto');
const {setTimeout:delay} = require('node:timers/promises');
const {chromium} = require('playwright');
const net = require('node:net');
const root = path.resolve(__dirname,'..');
const profile = fs.mkdtempSync(path.join(os.tmpdir(),'agistack-desktop-qa-'));
const workspace = fs.mkdtempSync(path.join(os.tmpdir(),'agistack-workspace-'));
const editor = '.chat-workbench textarea.composer-textarea';
const env = Object.fromEntries(['PATH','HOME','USER','LOGNAME','LANG','SHELL','TMPDIR','DISPLAY','CARGO_HOME','RUSTUP_HOME']
  .filter(k=>process.env[k]).map(k=>[k,process.env[k]]));
const password = randomBytes(32).toString('hex');
const email = 'recovery@example.test';
Object.assign(env, {AGISTACK_WORKSPACE:workspace,AGISTACK_MODELS_DEV_OFFLINE:'1',LLM_PROVIDER:'local',
  LLM_MODEL:'echo',RUST_LOG:'error',AGISTACK_WEB_DIST:path.join(root,'apps/web/dist')});

async function portNumber(port) {
  const server = net.createServer();
  await new Promise((resolve,reject) => server.once('error',reject).listen(port,'127.0.0.1',resolve));
  const value = server.address().port;
  await new Promise(resolve=>server.close(resolve));
  return value;
}
async function launch(desktop, run) {
  const port = await portNumber(desktop ? 0 : 8000);
  const data = path.join(profile,desktop?'desktop':'cloud');
  const flags = desktop
    ? ['dev-desktop','DEV_DESKTOP_ARGS=--remote-debugging-address=127.0.0.1 --remote-debugging-port='+port+
      ' --user-data-dir='+path.join(profile,'user')]
    : ['dev','DEV_HOST_ARGS=--data-dir '+data+' --workspace '+workspace];
  const child = spawn('make',flags,{detached:true,cwd:root,stdio:'ignore',env:desktop ?
    {...env,AGISTACK_DATA_DIR:data} : {...env,SECRET_KEY:randomBytes(48).toString('hex'),AGISTACK_STORAGE_BACKEND:'sqlite',
     AGISTACK_BOOTSTRAP_ADMIN_EMAIL:email,AGISTACK_BOOTSTRAP_ADMIN_PASSWORD:password}});
  let browser;
  try {
    const base = 'http://127.0.0.1:'+port;
    const deadline = Date.now() + 240000;
    while (true) {
      assert.equal(child.exitCode,null,'make target exited');
      assert(Date.now()<deadline,'startup timed out');
      if (await fetch(base+(desktop?'/json/version':'/health')).then(r=>r.ok).catch(()=>false)) break;
      await delay(450);
    }
    browser = desktop ? await chromium.connectOverCDP(base) : await chromium.launch({env});
    let page;
    if (desktop) {
      const context = browser.contexts()[0];
      page = context.pages()[0] || await context.waitForEvent('page');
      await page.waitForURL(/http:\/\/127\.0\.0\.1:/);
    } else {
      page = await browser.newPage({viewport:{width:980,height:740},locale:'zh-CN',colorScheme:'dark'});
      await page.goto(base);
    }
    page.setDefaultTimeout(18000);
    await run(page);
  } finally {
    await browser?.close().catch(()=>{});
    if (child.exitCode === null) {
      try {process.kill(-child.pid,'SIGTERM');} catch {}
      for (let i=0;i<60 && child.exitCode===null && !child.signalCode;i++) await delay(100);
    }
  }
}

async function login(page) {
  await page.getByTestId('host-login-email').fill(email);
  await page.getByTestId('host-login-password').fill(password);
  await page.getByTestId('host-login-submit').click();
}
async function session(page) {
  await page.locator(editor).waitFor();
  const title = page.locator('.session-title-chip');
  await page.locator('.session-title-chip[data-session-id], [data-testid="workspace-environment"]').first().waitFor();
  return title.getAttribute('data-session-id');
}
async function restored(page,text) {
  await page.waitForFunction(([selector,want])=>document.querySelector(selector)?.value===want,[editor,text]);
}
(async () => {
  await launch(false,async page=>{
    await login(page);
    const sid = await session(page);
    await page.locator(editor).fill('Recover browser input');
    await page.waitForFunction(async () => (await indexedDB.databases()).some(db=>db.name==='agistack-user-recovery'));
    await delay(350);
    await page.reload();
    await login(page);
    assert.equal(await session(page),sid);
    await restored(page,'Recover browser input');
    console.log('PASS make dev, Chromium login and draft after reload');
  });
  let host, sid;
  await launch(true,async page=>{
    sid=await session(page);
    host=page.url();
    await page.locator(editor).fill('Recover desktop input');
    const dir=path.join(profile,'desktop','local-drafts');
    for(let i=0;i<50 && !fs.existsSync(dir);i++) await delay(100);
    assert(fs.existsSync(dir),'native storage unavailable');
    await delay(300);
  });
  await launch(true,async page=>{
    assert.equal(await session(page),sid);
    assert.notEqual(new URL(page.url()).port,new URL(host).port);
    await restored(page,'Recover desktop input');
    console.log('PASS make dev-desktop, Electron draft after Host restart and port change');
  });
})().catch(e=>{console.error('Recovery test failed',e.message.split('\n')[0],e.stack.split('\n').filter(s=>s.includes('recovery_ui.cjs')).slice(0,2));process.exitCode=1;})
.finally(()=>{
  for (const dir of [profile,workspace]) fs.rmSync(dir,{force:true,recursive:true,maxRetries:4});
});
