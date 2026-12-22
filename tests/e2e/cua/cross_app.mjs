// Explicit, billed acceptance with the real macOS desktop and DeepSeek API.
// Setup creates windows and an order. Only the live agent operates the controls.
import { chat } from '../lib/plugin_frames.mjs';
import assert from 'node:assert/strict';
import { createHash, randomBytes } from 'node:crypto';
import {
  copyFileSync,
  mkdtempSync,
  writeFileSync,
  mkdirSync,
  realpathSync,
  rmSync,
  readdirSync,
} from 'node:fs';
import { join, resolve } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import test from 'node:test';
import {
  findToolResults,
  findEventsByType,
  getEventData,
  extractToolResultText,
} from '../lib/scenario_helpers.mjs';
import { openBrowser, browserId, makeOrder } from './order_browser.mjs';
import { openFinder } from './finder.mjs';
import { openTextEdit } from './textedit.mjs';
import { restrictedHelper } from './window_filter.mjs';
import { deepSeekTransport, flash } from './vision_transport.mjs';
import { liveDesktop, api } from './live_desktop.mjs';

const output = process.env.AGISTACK_CUA_UI_SCREENSHOTS;
const runtime = '/api/v1/p/agistack.agent-runtime/sessions';
const helper = process.env.AGISTACK_CUA_TEST_HELPER;
const finderId = 'com.apple.finder';
const enabled = process.env.AGISTACK_CUA_DEEPSEEK === '1';

function prompt(targets, scenario) {
  const quote = scenario === 'quote';
  const label = quote ? '供应商代号' : 'SKU';
  const choose = quote
    ? '只比较截图中列出的两家供应商，选中两者报价较低的那份 CUA-供应商代号-单价.txt。名单外的报价无效。'
    : '根据 SKU 找到 CUA-商品-单价.txt 并选中该文件。';
  return `请以订单员身份，仅使用 Computer Use 的 cua 系列工具自主完成以下一笔本机订单。
本次只有下列窗口获准操作，每个应用只有一个测试窗口可用。按原样使用括号里的 Bundle ID。
${targets.map((t) => t.title + ' (' + t.id + ')').join('\n')}
1. 在 Chrome for Testing 中截图，识别图片里的订单号、${quote ? '两家合格供应商代号' : label}和数量。订单号格式为两个大写英文字母加五位数字，注意区分字母与数字。
2. 在访达 Finder 的列表里，${choose}核对选中状态。文件名中的数字为单价，不要打开或更名。
3. 算出总价，在文本编辑 TextEdit 的文档中把占位内容替换成一行回执。格式是订单号 ${label} 数量 单价 总价，五项用英文空格分隔。读回核对，保持窗口打开。
4. 将同一行回执填到浏览器 Receipt 输入框，核对编号格式、算式和字段后，点击 Submit order 提交一次。再次截图查看结果，请在最终回复中原样列出完整回执行、所选文件名及页面的实际状态。
不要枚举其他应用，不用文件系统、脚本终端、网络、全局键鼠或剪贴板。只允许对 Chrome 截图，严禁对访达或文本编辑截图，这两个应用请用 getElements 核实。若已写入，请另起一次工具调用核对，避免出错时重复写入。若某个操作被明确拒绝，可重读窗口控件纠正。`;
}

async function run(page, ctx) {
  const { order, targets, transport, scope, doc, browser, finder, folder, files, file } = ctx;
  const start = Date.now();
  const input = chat(page).locator('.composer-textarea');
  const task = prompt(targets, order.scenario);
  assert.ok(!task.includes(order.code) && order.products.every((p) => !task.includes(p.name)));
  await input.fill(task);
  await chat(page).locator('.composer-send-btn').click();
  let events = [];
  let last = 0;
  while (Date.now() - start < 310000) {
    await sleep(850);
    const sessions = await api(page, runtime);
    if (!sessions.length) continue;
    events = await api(page, runtime + '/' + sessions[0].session_id + '/events');
    const results = findToolResults(events);
    if (results.length !== last) {
      last = results.length;
      const error = results.at(-1).is_error
        ? extractToolResultText(results.at(-1))
            .split('\n')[0]
            .replace(/[a-zA-Z0-9_-]{24,}/g, '[id]')
            .slice(0, 230)
        : '';
      console.log(
        'Step',
        last,
        'screens',
        transport.frames.length,
        'submits',
        browser.submissions.length,
        'last',
        scope.events().slice(-1),
        error,
      );
    }
    if (findEventsByType(events, 'turn_end').length) break;
    if (await chat(page).locator('[data-testid^="approval-card-"]').count()) throw new Error('pending approval');
  }
  const elapsed = Date.now() - start;
  const messages = findEventsByType(events, 'assistant_message').map(getEventData);
  const calls = messages.flatMap((m) => m.tool_calls || []);
  const results = findToolResults(events);
  const header = getEventData(findEventsByType(events, 'request_header').at(-1)).header;
  const end = getEventData(findEventsByType(events, 'turn_end').at(-1)).reason;
  const picked = await finder.selected();
  const shown = await doc.read();
  const activity = scope.events();
  const digest = createHash('sha256').update(order.receipt).digest('hex');
  const readback = activity.filter((e) => e.ok && e.method === 'getState');
  const summary = {
    provider: header?.provider,
    model: header?.model,
    end,
    elapsed,
    scenario: order.scenario,
    eligible: order.eligible,
    prices: order.products.map((p) => [p.name, p.price]),
    expected: order.receipt,
    picked,
    textMatches: shown === order.receipt,
    submits: browser.submissions.length,
    accepted: browser.submissions.at(-1) === order.receipt,
    blocked: activity.filter((e) => e.blocked).length,
    selectedRead: readback.some((e) => picked && e.selected === picked),
    textRead: readback.some((e) => e.kind === 'text' && e.valueHash === digest),
    browserRead: readback.some((e) => e.kind === 'browser' && e.valueHash === digest),
    statusRead: readback.some((e) => e.accepted),
    frames: transport.frames.length,
    requests: transport.requests.length,
    tools: calls.map((c) => c.name),
    errors: results.filter((r) => r.is_error).length,
    usage: messages.reduce(
      ([p, c], m) => [p + (m.usage?.prompt_tokens ?? 0), c + (m.usage?.completion_tokens ?? 0)],
      [0, 0],
    ),
  };
  console.log('Outcome', JSON.stringify(summary));
  console.log(
    'Native operations',
    activity.map((r) => r.kind + '.' + r.method + (r.ok ? '' : '!')).join(' '),
  );
  if (output) {
    for (const [i, data] of transport.frames.entries())
      writeFileSync(join(output, 'browser-' + (i + 1) + '.jpg'), data);
  }
  assert.equal(end, 'completed');
  assert.equal(header.provider, 'deepseek');
  assert.equal(header.model, flash);
  assert.ok(
    calls.length &&
      calls.every((c) => ['cua_run_code', 'cua', 'cua_get_api_reference', 'cua_reset'].includes(c.name)),
  );
  assert.equal(picked, 'CUA-' + order.item.name + '-' + order.item.price + '.txt');
  assert.deepEqual(
    readdirSync(folder)
      .filter((x) => x.startsWith('CUA-'))
      .sort(),
    files.sort(),
  );
  assert.equal(shown, order.receipt);
  assert.deepEqual(browser.submissions, [order.receipt]);
  const expected = [
    'browser.screenshot',
    'finder.performAction',
    'finder.verified',
    'text.setValue',
    'text.verified',
    'browser.setValue',
    'browser.invoke',
    'browser.screenshot',
  ];
  const dispatched = activity
    .filter((e) => e.ok)
    .map((e) => {
      if (e.method === 'getState') {
        if (e.kind === 'finder' && e.selected === picked) return 'finder.verified';
        if (e.kind === 'text' && e.valueHash === digest) return 'text.verified';
      }
      return e.kind + '.' + (e.method === 'click' ? 'invoke' : e.method);
    });
  let i = 0;
  for (const step of dispatched) if (step === expected[i]) i++;
  assert.equal(i, expected.length, 'must perform all operations in order');
  for (const flag of [false, true]) {
    assert.ok(
      transport.requests.some(
        (r) =>
          r.status === 200 && r.fresh && r.freshToolImage && r.success === flag && r.phase === (flag ? 2 : 1),
      ),
      'need fresh tool images before and after submission',
    );
  }
  const reply = chat(page).locator('[data-testid^="assistant-reply-"]').last();
  await reply.waitFor();
  await chat(page).locator('.composer-stop-btn').waitFor({ state: 'hidden' });
  const text = await reply.textContent();
  assert.ok(text.includes(order.receipt) && text.includes(picked));
  await reply.scrollIntoViewIfNeeded();
  if (output) await page.screenshot({ path: join(output, 'electron.png'), scale: 'css' });
  const saved = await doc.saveAndClose();
  assert.equal(saved, order.receipt);
  console.log(
    'Verified independent Finder selection, TextEdit display and file, one accepted browser POST and fresh images',
  );
  if (output) copyFileSync(file, join(output, 'verified.txt'));
}

test(
  'DeepSeek V4.1 Flash solves an order across Chrome, Finder and TextEdit in Electron',
  { skip: !enabled, timeout: 600000 },
  async (t) => {
    assert.ok(process.platform === 'darwin' && helper && process.env.DEEPSEEK_API_KEY);
    if (output) mkdirSync(output, { recursive: true });
    const root = realpathSync('/tmp');
    const dir = mkdtempSync(join(root, 'CUA-Desktop-'));
    const folder = mkdtempSync(join(root, 'CUA-Prices-'));
    const order = makeOrder(process.env.AGISTACK_CUA_SCENARIO);
    const files = order.products.map((p) => 'CUA-' + p.name + '-' + p.price + '.txt');
    for (const f of files) writeFileSync(join(folder, f), '', { flag: 'wx', mode: 0o600 });
    const file = join(dir, 'CUA-Receipt-' + randomBytes(4).toString('hex') + '.txt');
    writeFileSync(file, 'Pending order', { flag: 'wx', mode: 0o600 });
    try {
      await liveDesktop(t, {
        helper: join(dir, 'scoped-helper'),
        model: flash,
        output,
        prepare: async () => {
          const browser = await openBrowser(t, dir, order);
          const finder = await openFinder(t, folder);
          const doc = await openTextEdit(t, file);
          const targets = [
            { id: browserId, title: browser.title, kind: 'browser' },
            { id: finderId, title: finder.title, kind: 'finder', files },
            { id: doc.id, title: doc.title, kind: 'text' },
          ];
          const scope = restrictedHelper(dir, resolve(helper), targets);
          const transport = await deepSeekTransport(process.env.DEEPSEEK_API_KEY, () => ({
            phase: browser.submissions.length ? 2 : 1,
            attempts: browser.submissions.length,
            success: browser.submissions.at(-1) === order.receipt,
          }));
          return {
            transport,
            ids: targets.map((x) => x.id),
            execute: (page) =>
              run(page, { targets, transport, scope, doc, browser, finder, order, folder, files, file }),
          };
        },
      });
    } finally {
      t.after(() => {
        rmSync(folder, { recursive: true, force: true });
        rmSync(dir, { recursive: true, force: true });
      });
    }
  },
);
