// Never runs in the default suite. Only synthetic pixels are used for the live task.
import { chat } from '../lib/plugin_frames.mjs';
import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { setTimeout as sleep } from 'node:timers/promises';
import {
  findToolResults,
  findEventsByType,
  getEventData,
  extractToolResultText,
} from '../lib/scenario_helpers.mjs';
import { api, liveDesktop } from './live_desktop.mjs';
import { fixture } from './probe.mjs';
import { liveTransport, model } from './vision_transport.mjs';

const output = process.env.AGISTACK_CUA_UI_SCREENSHOTS;
const agent = '/api/v1/p/agistack.agent-runtime/sessions';
const optIn = process.env.AGISTACK_CUA_LIVE === '1';
const rounds = Number(process.env.AGISTACK_CUA_ROUNDS ?? 3);

function prompt(id, phase) {
  const verification = phase === 3 ? '提交后再获取一次窗口截图，读图核实结果' : '核实窗口显示的结果';
  const via = phase === 2 ? ' 的 cua_run_code' : '';
  return `第${phase}轮。请使用 Computer Use${via} 自主完成一次真实桌面操作。只允许控制已授权应用 ${id} 的 CUA Dispatch 窗口，不要列举应用或访问其他目标。窗口顶部图片有本轮随机分派单，必须通过截图自己看清。请把其中的四位代码填入输入框、选择要求的颜色，再按确认按钮。${verification}后简短汇报代码、颜色、是否成功。如失败可重新看图修正。只用 cua 系列工具，不使用文件、网络、剪贴板或系统键鼠。不要猜测或穷举答案。`;
}

async function task(page, probe, phase, transport) {
  if (phase > 1) await probe.change(phase);
  const input = chat(page).locator('.composer-textarea');
  const start = Date.now();
  const observed = transport.requests.length;
  const previousFrames = transport.frames.length;
  const prior =
    phase > 1
      ? await chat(page).locator('[data-testid^="assistant-reply-"]').last().getAttribute('data-testid')
      : null;
  await input.fill(prompt(probe.id, phase));
  await chat(page).locator('.composer-send-btn').click();
  let last = -1;
  let events = [];
  const deadline = start + 210000;
  while (Date.now() < deadline) {
    await sleep(850);
    const list = await api(page, agent);
    if (!list.length) continue;
    events = await api(page, agent + '/' + list[0].session_id + '/events');
    if (events.length !== last) {
      last = events.length;
      const results = findToolResults(events);
      const data = probe.state();
      const error = results.at(-1)?.is_error
        ? extractToolResultText(results.at(-1))
            .match(/[A-Z_]{4,}|[a-z]+_[a-z_]+/g)
            ?.slice(0, 4)
        : [];
      console.log(
        'Progress',
        phase,
        last,
        events.at(-1)?.event_type,
        'results',
        results.length,
        'error',
        error,
        'form',
        data.text.length,
        data.selected,
        data.attempts,
        data.success,
      );
    }
    if (findEventsByType(events, 'turn_end').length >= phase) break;
    if (await chat(page).locator('[data-testid^="approval-card-"]').count()) throw new Error('Pending approval');
    if (await chat(page).locator('[data-testid^="turn-error-"]').count()) break;
  }
  const end = findEventsByType(events, 'turn_end');
  const recent = events.filter((e) => e.seq > (end[phase - 2]?.seq ?? -1));
  const calls = findEventsByType(recent, 'assistant_message').flatMap(
    (e) => getEventData(e).tool_calls || [],
  );
  const results = findToolResults(recent);
  const data = probe.state();
  const requests = transport.requests.slice(observed);
  const imageRefs = results.flatMap((r) => r.content || []).filter((b) => b.kind === 'image_ref');
  const header = getEventData(findEventsByType(events, 'request_header').at(-1)).header;
  const summary = {
    model: header?.model,
    code: data.code,
    color: data.color,
    order: data.order,
    newFrames: transport.frames.length - previousFrames,
    usage: findEventsByType(recent, 'assistant_message').reduce(
      (acc, e) => {
        const u = getEventData(e).usage;
        return [acc[0] + (u?.prompt_tokens ?? 0), acc[1] + (u?.completion_tokens ?? 0)];
      },
      [0, 0],
    ),
    phase,
    ms: Date.now() - start,
    requests: requests.length,
    images: imageRefs.length,
    status: getEventData(end.at(-1))?.reason,
    calls: calls.map((c) => c.name),
    errors: results.filter((r) => r.is_error).length,
    attempts: data.attempts,
    success: data.success,
    matchesText: data.code === data.text,
    matchesColor: data.selected === data.color,
  };
  for (const call of calls) {
    const { code, method, params } = JSON.parse(call.raw_arguments);
    const actions = code?.match(/\.[a-zA-Z]+(?=\()/g) ?? [method];
    console.log('Actions', actions.join(','), Object.keys(params ?? {}).join(','));
  }
  for (const result of results.filter((r) => r.is_error)) {
    console.log(
      'Failure',
      extractToolResultText(result)
        .split('\n')[0]
        .replace(/[a-zA-Z0-9_-]{28,}/g, '[id]')
        .slice(0, 240),
    );
  }
  if (output)
    for (const [i, bytes] of transport.frames.entries()) {
      writeFileSync(join(output, 'window-' + (i + 1) + '.jpg'), bytes);
    }
  console.log('Outcome', JSON.stringify(summary));
  await sleep(400);
  assert.equal(end.length, phase);
  assert.equal(summary.status, 'completed');
  assert.ok(
    calls.length &&
      calls.every((c) => ['cua', 'cua_get_api_reference', 'cua_reset', 'cua_run_code'].includes(c.name)),
  );
  assert.ok(
    requests.some((r) => r.fresh && r.phase === phase && r.empty && r.status === 200),
    'a fresh image must reach the model before input',
  );
  if (phase === 2) assert.ok(calls.some((c) => c.name === 'cua_run_code'));
  if (phase === 3)
    assert.ok(
      requests.some((r) => r.fresh && r.phase === phase && r.success && r.status === 200),
      'a new verification image must reach the model after success',
    );
  assert.ok(imageRefs.length > 0 && requests.some((r) => r.status === 200 && r.images > 0));
  assert.equal(data.phase, phase);
  assert.equal(data.success, true);
  assert.equal(data.text, data.code);
  assert.equal(data.selected, data.color);
  assert.ok(data.attempts >= 1 && data.attempts <= 3);
  assert.equal(header.model, model);
  const reply = chat(page)
    .locator('[data-testid^="timeline-turn-"]')
    .last()
    .locator('[data-testid^="assistant-reply-"]')
    .last();
  await reply.waitFor();
  assert.notEqual(await reply.getAttribute('data-testid'), prior);
  const text = (await reply.textContent()).toUpperCase();
  assert.ok(text.includes(data.code), 'final response must report the correct code');
  assert.ok(
    text.includes(data.color.toUpperCase()) ||
      text.includes({ Red: '红', Green: '绿', Blue: '蓝' }[data.color]),
    'final response must report the correct color',
  );
  assert.ok(/成功|完成|SUCCESS/.test(text), 'final response must confirm the result');
  await chat(page).locator('.composer-stop-btn').waitFor({ state: 'hidden' });
  await reply.scrollIntoViewIfNeeded();
  if (output) await page.screenshot({ path: join(output, 'phase-' + phase + '.png'), scale: 'css' });
}

test(
  'Electron and live vision complete independent visual desktop tasks',
  { skip: !optIn, timeout: 780000 },
  async (t) => {
    assert.ok(
      process.platform === 'darwin' && process.env.AGISTACK_CUA_TEST_HELPER && process.env.ARK_API_KEY,
    );
    assert.ok(Number.isInteger(rounds) && rounds >= 1 && rounds <= 3);
    if (output) mkdirSync(output, { recursive: true });
    await liveDesktop(t, {
      helper: process.env.AGISTACK_CUA_TEST_HELPER,
      model,
      output,
      prepare: async () => {
        const probe = await fixture(t, 'VisionFixture.swift');
        const transport = await liveTransport(process.env.ARK_API_KEY, probe.state);
        return {
          transport,
          ids: [probe.id],
          execute: async (page) => {
            for (let phase = 1; phase <= rounds; phase++) await task(page, probe, phase, transport);
          },
        };
      },
    });
  },
);
