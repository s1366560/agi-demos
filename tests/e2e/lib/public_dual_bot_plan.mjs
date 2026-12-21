// Public releases retain private conversations, group messages and approval
// semantics. Exercise the signed policies through a controlled model endpoint.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { botTurn, finishPlan, submitPlan } from './desktop_dual_bot_plan.mjs';

const bot = '/api/v1/p/agistack.bot';
const botName = 'Private review';
const roomName = 'Group review';

async function probeBot(ctx) {
  const { state, stage, mock, post, next } = ctx;
  if (stage === 'original') {
    const user = await post(bot + '/bots', { name: botName, targets: [] });
    const room = await post(bot + '/rooms', {
      id: '', name: roomName, host_id: user.id, members: [user.id], archived: false, version: 0,
    });
    state.room = 'room:' + room.id;
    state.direct = 'bot:' + user.id;
  } else {
    await state.complete();
  }

  const offset = mock.requests.length;
  const text = 'Review ' + stage + ' ' + randomUUID();
  state.complete = await botTurn(ctx, {
    message_id: randomUUID(), conversation_id: next ? state.direct : state.room, text,
  });
  const calls = mock.requests.slice(offset).map(row => row.body).filter(body =>
    body?.tools?.some(tool => tool.function?.name === 'bot_decide') &&
    body.messages.some(message => message.role === 'user' && JSON.stringify(message).includes(text)));
  assert.equal(calls.length, 1, 'one decision for the new conversation turn');
  const system = calls[0].messages.filter(message => message.role === 'system');
  assert.equal(JSON.stringify(system).includes('unverified checks'), next, 'Bot verification policy');
  if (stage === 'rollback') await state.complete();
}

async function verifyBot(root, next) {
  const direct = root.locator('.bot-switch[title="' + botName + '"]');
  await direct.waitFor();
  assert.equal(await direct.getAttribute('aria-current'), 'true');
  await root.locator('.bot-switch[title="' + roomName + '"]').waitFor();
  const badge = root.locator('.bot-top .pill').filter({ hasText: /^(Direct chat|私聊)$/ });
  assert.equal(await badge.count(), Number(next));
  if (next) await badge.waitFor();
  return direct;
}

async function probePlan(ctx) {
  const title = '  Review  API\n  ' + ctx.sessionId + '  ';
  // Review notes stay on the decision receipt for both public versions.
  await submitPlan(ctx, title, ctx.next ? 'Review  API ' + ctx.sessionId : title, false);
}

async function verifyPlan(root, next) {
  const card = root.getByTestId('plan-review-card');
  await card.waitFor();
  const stage = await root.getAttribute('data-test-stage');
  assert.ok((await card.locator('.hitl-title-group strong').innerText()).includes('panel-plan-todo-' + stage));
  assert.equal(await card.getByTestId('plan-approve').isEnabled(), true);
  const summary = card.locator('.hitl-header output');
  assert.equal(await summary.count(), Number(next));
  if (next) assert.match(await summary.innerText(), /1\/3$/);
  return card;
}

export const variants = {
  bot: { probe: probeBot, verify: verifyBot },
  'plan-todo': { probe: probePlan, verify: verifyPlan, finish: finishPlan },
};
