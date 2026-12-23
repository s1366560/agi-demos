// Explicit opt-in only. Runs a paid model in the real desktop shell.
// Run after building Host, web and desktop. Use a fresh, signed test profile.
import { botSurfaces } from './lib/plugin_frames.mjs';
import test from 'node:test';
import { assertBinaryExists, REPO_ROOT } from './lib/env.mjs';
import { startHost } from './lib/host_process.mjs';
import { signedPackages } from './lib/signed_packages.mjs';
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import { delimiter, join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
const { _electron } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');
const desktop = join(REPO_ROOT, 'apps/desktop');
const api = '/api/v1/p/agistack.bot';
test('DeepSeek Flash selects the right project, verifies the write and delegates in Electron', {
  skip: !process.argv.includes('--deepseek') && 'requires --deepseek and a configured provider',
  timeout: 900000,
}, async () => {
  assert.notEqual(process.platform, 'win32', 'This live test uses a Unix FIFO');
  const key = process.env.DEEPSEEK_API_KEY;
  // Do not inherit the credential into pack/sign commands, the seed Host or Electron.
  delete process.env.DEEPSEEK_API_KEY;
  if (!key || !/^[^\s]{1,512}$/.test(key)) throw Error('Missing configured provider');
  const kit = signedPackages();
  const { workspaceDir, dataDir } = kit.options;
  const projects = [fs.realpathSync(workspaceDir), join(fs.realpathSync(kit.stage), 'release')];
  const shots = process.env.AGISTACK_BOT_SCREENSHOTS;
  if (shots) fs.mkdirSync(shots, { recursive: true });
  const provider = 'deepseek',
    model = 'deepseek-flash';
  const screen = async (name) => {
    if (page && shots)
      await page.screenshot({
        path: join(shots, 'deepseek-' + name + '.png'),
        animations: 'disabled',
        scale: 'css',
      });
  };
  let fd, page, shell;
  const expected = 'R-' + randomUUID().slice(0, 8);
  const marker = 'audit-' + randomUUID().slice(0, 5) + '.txt';
  const report = 'result.txt';
  const peer = '复核助手';
  const name = '开发助手';
  try {
    fs.mkdirSync(projects[1]);
    fs.writeFileSync(join(projects[0], marker), 'DUMMY-OTHER-ROOT');
    fs.writeFileSync(join(projects[1], marker), expected + '\n');
    const seed = await startHost({
      ...kit.options,
      skipDefaultPlugins: true,
      allowedWorkspaceRoots: projects,
    });
    let reviewer;
    try {
      await kit.install(seed, [
        'llm-router',
        'agent-runtime',
        'dev-workspace',
        'tools-workspace',
        'plan-todo',
        'bot',
        'bot-agent-bridge',
      ]);
      const registry = '/api/v1/p/agistack.dev-workspace/workspace';
      for (const path of [projects[1], projects[0]]) {
        const { revision } = await seed.json('GET', registry);
        await seed.json('POST', registry + '/switch', { json: { revision, path } });
      }
      reviewer = await seed.json('POST', api + '/bots', {
        json: { name: peer, provider, model, introduce: false },
      });
      assert.equal(reviewer.autonomous, true);
    } finally {
      await seed.stop({ keepDirs: true });
    }
    const pipe = join(kit.stage, 'provider.pipe'),
      launcher = join(kit.stage, 'host');
    execFileSync('mkfifo', ['-m', '600', pipe]);
    fs.writeFileSync(
      launcher,
      [
        '#!/bin/sh',
        'set -eu',
        'IFS= read -r DEEPSEEK_API_KEY < "$BOT_TEST_PIPE"',
        'export DEEPSEEK_API_KEY',
        'exec "$BOT_TEST_HOST" "$@"',
        '',
      ].join('\n'),
      { mode: 0o700 },
    );
    fd = fs.openSync(pipe, fs.constants.O_RDWR | fs.constants.O_NONBLOCK);
    const value = Buffer.from(key + '\n');
    if (fs.writeSync(fd, value) !== value.length) throw Error('Incomplete FIFO transfer');
    value.fill(0);
    const { PATH, TMPDIR, LANG } = process.env;
    shell = await _electron.launch({
      executablePath: createRequire(join(desktop, 'package.json'))('electron'),
      args: [join(desktop, 'dist/main.js'), '--user-data-dir=' + join(kit.stage, 'profile')],
      cwd: workspaceDir,
      env: {
        ...kit.options.env,
        PATH,
        TMPDIR,
        LANG,
        ZDOTDIR: kit.stage,
        LLM_PROVIDER: provider,
        LLM_MODEL: model,
        ...(process.env.AGISTACK_LLM_FAKE_DNS_HOST === 'api.deepseek.com'
          ? { AGISTACK_LLM_FAKE_DNS_HOST: 'api.deepseek.com' }
          : {}),
        AGISTACK_WORKSPACE: workspaceDir,
        AGISTACK_ALLOWED_WORKSPACE_ROOTS: projects.join(delimiter),
        AGISTACK_DATA_DIR: dataDir,
        AGISTACK_HOST_BIN: launcher,
        BOT_TEST_HOST: assertBinaryExists('host'),
        BOT_TEST_PIPE: pipe,
        AGISTACK_WEB_DIST: join(REPO_ROOT, 'apps/web/dist'),
        AGISTACK_MODELS_DEV_OFFLINE: '1',
      },
    });
    page = await shell.firstWindow();
    page.setDefaultTimeout(22000);
    await botSurfaces(page).header.waitFor();
    await page.evaluate(() => localStorage.setItem('agistack.locale', 'zh-CN'));
    await page.reload();
    await botSurfaces(page).header.click();
    const app = botSurfaces(page).app,
      rail = app.locator('.bt-sidebar');
    const button = (scope, name) => scope.getByRole('button', { name, exact: true }).first();
    const composer = app.locator('.bot-composer textarea');
    const snapshot = () => page.evaluate(async (path) => (await fetch(path)).json(), api + '/snapshot');
    const controls = [];
    page.on('request', (req) => {
      if (req.method() === 'POST' && new URL(req.url()).pathname === api + '/control')
        controls.push(req.postDataJSON().action);
    });
    async function send(text) {
      await composer.fill(text);
      const [ack] = await Promise.all([
        page.waitForResponse((r) => new URL(r.url()).pathname === api + '/messages'),
        composer.press('Enter'),
      ]);
      assert.equal(ack.status(), 202);
      return (await ack.json()).task_id;
    }
    async function terminal(id, label) {
      let last;
      for (let i = 0; i < 360; i++) {
        const view = await snapshot();
        const rows = view.tasks.filter((x) => x.root_task_id === id);
        const task = rows.find((x) => x.task_id === id);
        const now = rows
          .map((r) => [r.state, r.tokens])
          .flat()
          .join(' ');
        if (now !== last) {
          console.log(label, now);
          last = now;
        }
        assert.ok(rows.reduce((total, r) => total + r.tokens, 0) < 85000, 'Live test turn ceiling reached');
        const blocked = rows.find(
          (row) => row.parent_task_id && ['waiting_approval', 'waiting_input', 'unknown'].includes(row.state),
        );
        if (blocked) {
          await screen(label);
          throw Error('Child needs intervention: ' + blocked.state);
        }
        if (
          ['completed', 'unknown', 'failed', 'cancelled', 'waiting_input', 'waiting_approval'].includes(
            task?.state,
          )
        ) {
          console.log(
            label,
            task.state,
            'project',
            projects.indexOf(task.workspace),
            'receipts',
            task.satisfied_reviews,
            task.required_reviews,
            task.failure?.code || '',
            task.tokens,
          );
          await sleep(650);
          await screen(label);
          assert.equal(task.state, 'completed');
          assert.ok(task.tokens > 0);
          return { task, rows };
        }
        await sleep(900);
      }
      throw Error('Timeout ' + label);
    }
    await button(rail, '新建 Bot、群组或分组').click();
    await rail.getByRole('menuitem', { name: '新建 Bot', exact: true }).click();
    const modal = app.getByRole('dialog', { name: '新建 Bot' });
    await modal.getByLabel('名称', { exact: true }).fill(name);
    assert.ok(await modal.getByRole('checkbox', { name: '自主执行' }).isChecked());
    await button(modal, '模板与高级设置').click();
    await button(modal, '模型与上下文').click();
    const select = modal.getByRole('combobox', { name: 'Bot 模型' });
    const option = select.locator('option').filter({ hasText: 'deepseek/deepseek-flash' }).first();
    await option.waitFor({ state: 'attached' });
    await select.selectOption(await option.getAttribute('value'));
    await screen('model');
    const [response] = await Promise.all([
      page.waitForResponse(
        (r) => new URL(r.url()).pathname === api + '/bots' && r.request().method() === 'POST',
      ),
      button(modal, '新建 Bot').click(),
    ]);
    const saved = await response.json();
    assert.equal(saved.provider, provider);
    assert.equal(saved.model, model);
    assert.equal(saved.autonomous, true);
    console.log('model', saved.provider, saved.model, 'autonomy', saved.autonomous);
    const intro = await terminal('intro-' + saved.id, 'intro');
    assert.doesNotMatch(intro.task.result, /granted_tools|granted_targets|只能进行对话/);
    const check = await send(
      '请独立完成本次核对，不要委派或联系其他机器人。在 release 项目根目录列出文件，读取唯一一个 audit 开头的文本文件。把里面的校验码原样保存为同目录下的 result.txt，读回核对，并告诉我原文件名和校验码。只操作 release 项目。',
    );
    const first = await terminal(check, 'files');
    assert.equal(first.rows.length, 1);
    assert.equal(first.task.workspace, projects[1]);
    assert.ok(first.task.result.includes(marker) && first.task.result.includes(expected));
    assert.equal(fs.readFileSync(join(projects[1], report), 'utf8').trim(), expected);
    assert.equal(fs.existsSync(join(projects[0], report)), false);
    console.log('Verified random file name, read-back and project isolation', marker, expected);
    const collaborationText =
      '请把这项任务委派给机器人「复核助手」独立计算，收到它的回执后再汇总。题目为 1250 次访问中有 175 次注册，注册率是多少？请在最终答复中给出百分比。';
    const collab = await send(collaborationText);
    const team = await terminal(collab, 'collaboration');
    const child = team.rows.find((r) => r.parent_task_id === collab && r.target === 'bot:' + reviewer.id);
    assert.ok(child?.state === 'completed' && child.tokens > 0);
    assert.ok(team.task.satisfied_reviews >= 1 && team.task.satisfied_reviews === team.task.required_reviews);
    assert.match(team.task.result, /14(?:\.0+)?\s*[%％]/);
    // Chat read cursors are automatic. A project choice, approval or any
    // other intervention would invalidate the autonomous run.
    assert.deepEqual(
      controls.filter((action) => action !== 'read' && action !== 'read_activity'),
      [],
    );
    await button(rail, '任务中心').click();
    const inbox = app.locator('.bt-inbox');
    await inbox.waitFor();
    await inbox.locator('.bt-segmented button', { hasText: '全部任务' }).click();
    await sleep(700);
    await screen('center');
    console.log('Verified receipt from the second Bot and aggregated 14% result');
    await inbox.getByText(/请把这项任务委派给机器人/).first().waitFor();
  } catch (error) {
    await screen('issue').catch(() => {});
    throw new Error((error.stack || String(error)).replaceAll(key, '[removed]').slice(0, 1000));
  } finally {
    await shell?.close();
    if (fd !== undefined) fs.closeSync(fd);
    kit.cleanup();
  }
});
