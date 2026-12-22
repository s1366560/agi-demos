// Build the two behaviors inside the publisher's private source copy. Both
// admission and approval run in signed guests, not in renderer-side stubs.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { waitUntil } from './env.mjs';
import { findEventsByType, findToolResults } from './scenario_helpers.mjs';

const bot = '/api/v1/p/agistack.bot';
const rooms = bot + '/rooms';
const messages = bot + '/messages';
const plans = '/api/v1/p/agistack.plan-todo/sessions/';
const sessions = '/api/v1/p/agistack.agent-runtime/sessions/';
const botName = 'Private review';
const roomName = 'Group review';

// The direct-only edition removes rooms from both navigation and management.
// Keeping a room in storage lets the same request test admission after rollback.
const botEdits = [
  ['backend/src/policy.rs', 'matches!(*kind, "bot" | "room")', '*kind == "bot"'],
  ['ui/src/BotWorkspace.tsx', /^[\s\S]+$/, source => source
    .replace('data?.rooms.filter(r => !r.archived)', 'data?.rooms.filter(() => false)')
    .replace('<main className="bot-main"', '<main data-dual="next" className="bot-main"')],
  ['ui/src/sidebarModel.ts', 'data.rooms.filter((r) => !r.archived)', 'data.rooms.filter(() => false)'],
  ['ui/src/TeamSidebar.tsx',
    'disabled: !data || !model.hasActiveBots, onSelect: () => onCreateRoom()',
    'disabled: true, onSelect: () => onCreateRoom()'],
];

export async function botTurn({ get, post, mock, gates }, message) {
  const gate = Promise.withResolvers();
  gates.push(gate);
  const answer = 'Checked ' + message.message_id;
  let inFlight = false;
  mock.enqueueTurn({
    beforeChunk: n => {
      if (n !== 1) return;
      inFlight = true;
      return gate.promise;
    },
    toolCalls: [{ id: randomUUID(), name: 'bot_decide', arguments: {
      action: 'answer', text: answer, verified: true, verification: 'Checked the request',
    } }],
  });
  const receipt = await post(messages, message);
  assert.equal(receipt.message_id, message.message_id);
  await waitUntil(() => inFlight, { label: 'first half of Bot decision', timeoutMs: 20000 });
  const task = async () => (await get(bot + '/snapshot')).tasks
    .find(t => t.task_id === receipt.task_id);
  return async () => {
    try {
      assert.equal((await task()).state, 'planning');
      // Replay is resolved against the original receipt before admission.
      assert.deepEqual(await post(messages, message), receipt);
    } finally {
      gate.resolve();
    }
    await waitUntil(async () => (await task()).state === 'completed',
      { label: 'in-flight Bot decision completed', timeoutMs: 20000 });
    assert.equal((await task()).result, answer);
    const { messages: events } = await get(bot + '/snapshot');
    const delivered = events.filter(e => e.task_id === receipt.task_id);
    assert.equal(delivered.filter(e => e.from === 'user').length, 1);
    assert.equal(delivered.filter(e => e.type === 'task.result').length, 1);
  };
}

async function probeBot(ctx) {
  const { state, stage, host, post } = ctx;
  const message = conversation_id => ({ message_id: randomUUID(), conversation_id, text: 'Review ' + stage });
  if (stage === 'original') {
    const user = await post(bot + '/bots', { name: botName, targets: [] });
    const room = await post(rooms, { id: '', name: roomName, host_id: user.id, members: [user.id],
      archived: false, version: 0 });
    state.room = 'room:' + room.id;
    state.direct = 'bot:' + user.id;
    state.complete = await botTurn(ctx, message(state.room));
    return;
  }
  await state.complete();
  if (stage === 'updated') {
    state.blocked = message(state.room);
    const denied = await host.request('POST', messages, { json: state.blocked });
    assert.equal(denied.status, 400);
    assert.equal(denied.json.error, 'INVALID_OPERATION');
    state.complete = await botTurn(ctx, message(state.direct));
  } else {
    const complete = await botTurn(ctx, state.blocked);
    await complete();
  }
}

async function verifyBot(root, next) {
  const main = root.locator('.bot-main');
  const direct = root.locator('.bt-sidebar button[title="' + botName + '"]');
  await direct.waitFor();
  assert.equal(await main.getAttribute('data-dual'), next ? 'next' : null);
  assert.equal(await direct.getAttribute('aria-current'), 'true');
  assert.equal(await root.locator('.bt-sidebar button[title="' + roomName + '"]').count(), next ? 0 : 1);
  return direct;
}

// The review edition normalizes whitespace in plan titles and forwards the
// reviewer's feedback into the next turn. Its button requires a review note.
const planEdits = [
  ['backend/src/guest/events.rs', 'let title = field("title")?;',
    'let title = field("title")?.split_whitespace().collect::<Vec<_>>().join(" ");'],
  ['backend/src/guest/approval.rs', 'if request.approve {', `if request.approve {
        if let Some(note) = request.feedback.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return format!("Proceed with executing the plan '{}'. Review note: {}", plan.title, note);
        }`],
  ['ui/src/composer.tsx', /^[\s\S]+$/, source => source
    .replace('if (planBusy || !plan) return;',
      'if (planBusy || !plan || (accepted && !planFeedback.trim())) return;')
    .replace('data-testid="plan-approve"', 'data-testid="plan-approve" data-dual="next"')
    .replace('className="btn primary"\n            disabled={planBusy}',
      'className="btn primary"\n            disabled={planBusy || !planFeedback.trim()}')
    .replace('<div className="hitl-actions">', `<div className="hitl-actions">
          <output aria-label="Review tasks">
            {plan.content_markdown.split('\\n').filter(line => line.startsWith('- [ ] ')).length}
          </output>`)],
];

async function probePlan(ctx) {
  const {sessionId, next} = ctx;
  const title = 'Review   ' + sessionId;
  await submitPlan(ctx, title, next ? 'Review ' + sessionId : title, next);
}

export async function submitPlan({ host, get, post, mock, sessionId, state, stage },
  title, expectedTitle, forwardsFeedback) {
  state.plans ??= new Map();
  for (const { path, title } of state.plans.values()) {
    const saved = await get(path);
    assert.equal(saved.status, 'pending_approval');
    assert.equal(saved.title, title);
  }
  const route = sessions + sessionId;
  const path = plans + sessionId + '/plan';
  const call = randomUUID();
  await host.json('PUT', plans + sessionId + '/mode', { json: { mode: 'plan' } });
  mock.enqueueTurns([
    { toolCalls: [{ id: call, name: 'submit_plan', arguments: {
      title, content_markdown: '- [ ] Test ' + sessionId + '\n- [x] Draft\n- [ ] Publish',
    } }] },
    { text: 'Ready for review' },
  ]);
  await post(route + '/messages', { message: 'Prepare ' + sessionId });
  const results = findToolResults(await get(route + '/events'), call);
  assert.equal(results.length, 1);
  assert.equal(results[0].is_error, false);
  const plan = await get(path);
  assert.equal(plan.title, expectedTitle);
  assert.equal(plan.status, 'pending_approval');
  assert.equal(plan.version, 1);
  state.plans.set(stage, { sessionId, path, title: plan.title, forwardsFeedback });
}

async function verifyPlan(root, next) {
  const card = root.getByTestId('plan-review-card');
  await card.waitFor();
  const stage = await root.getAttribute('data-test-stage');
  assert.ok((await card.locator('.hitl-title-group strong').innerText()).includes('panel-plan-todo-' + stage));
  const approve = card.getByTestId('plan-approve');
  assert.equal(await approve.getAttribute('data-dual'), next ? 'next' : null);
  assert.equal(await approve.isDisabled(), next);
  const count = card.locator('output[aria-label="Review tasks"]');
  if (next) assert.equal(await count.innerText(), '2');
  else assert.equal(await count.count(), 0);
  return card;
}

export async function finishPlan({ state, roots, get, post, mock }) {
  const receipts = new Set();
  const leases = new Set();
  for (const [stage, { path, sessionId, forwardsFeedback, title }] of state.plans) {
    const card = roots[stage].getByTestId('plan-review-card');
    const feedback = 'Check evidence ' + sessionId;
    await card.getByRole('textbox').fill(feedback);
    const button = card.getByTestId('plan-approve');
    await waitUntil(() => button.isEnabled(), { timeoutMs: 5000, label: 'approval with feedback' });
    mock.enqueueTurn({ text: 'Resumed ' + sessionId });
    const [reply] = await Promise.all([
      card.page().waitForResponse(r => new URL(r.url()).pathname === path + '/approve'
        && r.request().method() === 'POST'),
      button.click(),
    ]);
    assert.equal(reply.status(), 200);
    const headers = reply.request().headers();
    assert.ok(headers['x-agistack-ui-lease'] && headers['x-agistack-plugin-generation']);
    leases.add(headers['x-agistack-ui-lease']);
    const { receipt } = await reply.json();
    assert.ok(receipt.operation_id && !receipts.has(receipt.operation_id));
    receipts.add(receipt.operation_id);
    const repeated = await post(path + '/approve', { version: 1, approve: true, feedback });
    assert.equal(repeated.receipt.operation_id, receipt.operation_id);
    const events = await waitUntil(async () => {
      const rows = await get(sessions + sessionId + '/events');
      return findEventsByType(rows, 'turn_end').length >= 2 && rows;
    }, { timeoutMs: 20000, label: 'resumed plan ' + sessionId });
    const resumed = findEventsByType(events, 'user_message')
      .filter(event => JSON.stringify(event).includes('op-' + receipt.operation_id));
    assert.equal(resumed.length, 1);
    assert.equal(findEventsByType(events, 'turn_end').length, 2);
    const prompt = JSON.stringify(resumed[0]);
    assert.ok(prompt.includes(JSON.stringify(title).slice(1, -1)));
    assert.equal(prompt.includes(feedback), forwardsFeedback);
    const plan = await get(path);
    assert.equal(plan.status, 'approved');
    assert.equal(plan.receipt.status, 'dispatched');
    await card.waitFor({ state: 'detached' });
  }
  assert.equal(receipts.size, 3);
  assert.equal(leases.size, 3);
}

export const variants = {
  bot: { edits: botEdits, probe: probeBot, verify: verifyBot },
  'plan-todo': { edits: planEdits, probe: probePlan, verify: verifyPlan, finish: finishPlan },
};
