// Run against the compiled Host and three real signed packages.
import assert from 'node:assert/strict';
import test from 'node:test';
import { signedPackages } from './lib/signed_packages.mjs';
import { startHost } from './lib/host_process.mjs';
import { startMockLlm } from './lib/mock_llm.mjs';
import { extractToolResultText, findToolResults, findEventsByType, getEventData } from './lib/scenario_helpers.mjs';
import { waitUntil } from './lib/env.mjs';

const agent = '/api/v1/p/agistack.agent-runtime';
const sessions = agent + '/sessions/';
const team = '/api/v1/p/agistack.subagent-team';
const packages = ['llm-router', 'agent-runtime', 'subagent-team'];

test('signed subagent tools create, wait for and cancel children within the parent tree', async t => {
  const kit = signedPackages();
  const mock = await startMockLlm();
  let host;
  t.after(async () => {
    await host?.stop({ keepDirs: true });
    await mock.close();
    kit.cleanup();
  });
  host = await startHost(kit.options);
  await kit.install(host, packages);
  assert.equal((await host.configureMockLlm(mock)).ok, true);
  const get = path => host.json('GET', path);
  assert.equal((await get(team + '/status')).active, true);
  const {session_id: parent} = await host.createSession({ title: 'Subagent parent' });
  const events = sid => get(sessions + sid + '/events');
  const blocked = Promise.withResolvers();
  let started = false;
  mock.setDefaultTurn(({body}) => {
    const last = body.messages?.at(-1);
    if (last?.role === 'user' && JSON.stringify(last).includes('blocked-child')) {
      return { text: 'must never commit', beforeChunk: async () => { started = true; await blocked.promise; } };
    }
    if (last?.role === 'user' && JSON.stringify(last).includes('first-child')) return { text: 'child summary' };
    return { text: 'parent finished' };
  });
  async function invoke(id, name, args = {}, sid = parent) {
    mock.enqueueTurn({toolCalls:[{ id, name, arguments: args }]});
    const turn = await host.json('POST', sessions + sid + '/messages', {json:{message:'Tool request ' + id}});
    const results = findToolResults(await events(sid), id);
    assert.equal(results.length, 1, 'one result for ' + id + ', turn status ' + turn.reason);
    const [result] = results;
    const text = extractToolResultText(result);
    if (result.is_error) {
      assert.ok(text, 'denial includes an error');
      return { error: text };
    }
    return JSON.parse(text);
  }
  const {session_id: other} = await host.createSession({ title: 'Independent parent' });
  const catalog = async () => findEventsByType(await events(parent), 'subagent_catalog_added')
    .map(ev => getEventData(ev).entry);
  try {
    for (const [id, args] of [
      ['override', { parent_session_id: other }],
      ['invalid-mode', { mode: 'typo' }],
      ['blank-prompt', { prompt: ' ' }],
      ['invalid-wait', { wait: 'false' }],
      ['overflow', { max_steps: 4294967296 }],
    ]) {
      const invalid = await invoke(id, 'spawn_subagent', { mode: 'spawn', prompt: 'first-child', wait: false, ...args });
      assert.ok(invalid.error, id + ' must fail before spawning a child');
    }
    assert.deepEqual(await catalog(), []);
    const first = await invoke('create', 'spawn_subagent', { mode: 'spawn', prompt: 'first-child', wait: false });
    assert.equal(first.status, 'active');
    assert.equal(first.reason, 'running');
    assert.ok(first.child_session_id && first.path);
    const target = first.child_session_id;
    const completed = await invoke('wait', 'wait_subagent', { target });
    assert.equal(completed.child_session_id, target);
    assert.equal(completed.failed, false);
    assert.equal(completed.stop_reason, 'completed');
    assert.equal(completed.summary, 'child summary');
    const list = await invoke('list', 'list_subagents');
    assert.equal(list.subagents.length, 1);
    assert.equal(list.subagents[0].parent_session_id, parent);
    assert.equal(list.subagents[0].child_session_id, target);
    assert.equal(list.subagents[0].status, 'settled');
    assert.ok((await invoke('unknown', 'wait_subagent', { target: 'no-such-child' })).error);
    assert.ok((await invoke('foreign-wait', 'wait_subagent', { target }, other)).error);

    const second = await invoke('create-running', 'spawn_subagent', { mode: 'spawn', prompt: 'blocked-child', wait: false });
    assert.equal(second.status, 'active');
    assert.notEqual(second.child_session_id, target);
    await waitUntil(() => started, {timeoutMs:5000, label:'blocked child model request'});
    assert.ok((await invoke('foreign-cancel', 'cancel_subagent', { target: second.child_session_id }, other)).error);
    assert.deepEqual((await invoke('foreign-list', 'list_subagents', {}, other)).subagents, []);
    const live = await invoke('live', 'list_subagents');
    assert.equal(live.subagents.find(item => item.child_session_id === second.child_session_id)?.status, 'active');
    const cancelled = await invoke('cancel', 'cancel_subagent', { target: second.path });
    assert.deepEqual(cancelled.cancelled, [second.child_session_id]);
    const aborted = await invoke('wait-cancel', 'wait_subagent', { target: second.child_session_id });
    assert.equal(aborted.failed, true);
    assert.equal(aborted.stop_reason, 'aborted');
    assert.doesNotMatch(aborted.summary, /must never commit/);
    const final = await invoke('list-final', 'list_subagents');
    assert.equal(final.subagents.find(item => item.child_session_id === second.child_session_id)?.status, 'failed');
    assert.equal(final.subagents.find(item => item.child_session_id === target)?.status, 'settled');
    const entries = await catalog();
    assert.deepEqual(entries.map(item => item.child_session_id), [target, second.child_session_id]);
    assert.ok(entries.every(item => item.parent_session_id === parent));

    const task = await invoke('task', 'team_task_create', { id: 'review', subject: 'Review report' });
    assert.equal(task.revision, 1);
    const edit = { id: task.id, expected_revision: 1, status: 'in_progress', owner_id: target };
    const changed = await invoke('change', 'team_task_update', edit);
    assert.equal(changed.revision, 2);
    assert.ok((await invoke('stale', 'team_task_update', { ...edit, status: 'completed' })).error);
    const board = await invoke('board', 'team_task_list');
    assert.equal(board.tasks[0].revision, 2);
    assert.equal(board.tasks[0].status, 'in_progress');
    assert.deepEqual((await invoke('foreign-board', 'team_task_list', {}, other)).tasks, []);
  } finally { blocked.resolve(); }
});
