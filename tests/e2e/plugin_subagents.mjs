// Run against the compiled Host and three real signed packages.
import assert from 'node:assert/strict';
import test from 'node:test';
import { packageVersion, signedPackages } from './lib/signed_packages.mjs';
import { startHost } from './lib/host_process.mjs';
import { startMockLlm } from './lib/mock_llm.mjs';
import { release } from './lib/stream_upgrade.mjs';
import { installLocalPluginAndWait, extractToolResultText, findToolResults, findEventsByType, getEventData } from './lib/scenario_helpers.mjs';
import { waitUntil } from './lib/env.mjs';

const agent = '/api/v1/p/agistack.agent-runtime';
const sessions = agent + '/sessions/';
const team = '/api/v1/p/agistack.subagent-team';
const packages = ['llm-router', 'agent-runtime'];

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
  const [firstTeam, nextTeam] = release(kit, 'subagent-team', [
    ['backend/src/team_tasks.rs', 'if let Some(view) = reply.get_mut("view") {',
      `$&
        let active = view["tasks"].as_array().unwrap().iter()
            .filter(|task| task["status"] == "in_progress").count();
        view["active_count"] = json!(active);`],
  ], false);
  const pid = host.child.pid;
  const install = async pkg => {
    const task = await installLocalPluginAndWait(host,pkg,{acceptRisk:false});
    assert.equal(task.status,'done',task.error);
    assert.equal(task.needs_restart,false);
    assert.equal(host.child.pid,pid);
  };
  await install(firstTeam);
  assert.equal((await host.configureMockLlm(mock)).ok, true);
  const get = path => host.json('GET', path);
  assert.equal((await get(team + '/status')).active, true);
  const {session_id: parent} = await host.createSession({ title: 'Subagent parent' });
  const events = sid => get(sessions + sid + '/events');
  const blocked = Promise.withResolvers();
  const slow=Promise.withResolvers();
  let holdingReview=false, slowReviews=0;
  let started = false;
  const queuedTools = new Map();
  mock.setDefaultTurn(async ({body}) => {
    const last = body.messages?.at(-1);
    if (body.tools?.some(tool => tool.function?.name === 'submit_supervisor_verdict')) {
      if (holdingReview) { slowReviews++; await slow.promise; }
      return { toolCalls: [{ id: 'review', name: 'submit_supervisor_verdict',
        arguments: { health: 'goal_drift', next: 'escalate', rationale: 'Request owner guidance.' } }] };
    }
    if (last?.role === 'user') {
      const text = JSON.stringify(last);
      for (const [key, turn] of queuedTools) {
        if (text.includes(key)) {
          queuedTools.delete(key);
          return turn;
        }
      }
      if (text.includes('paused-child')) {
        return { toolCalls: [1, 2, 3].map(n => ({ id: 'paused-' + n, name: 'list_subagents', arguments: {} })) };
      }
      if (text.includes('blocked-child')) {
        return { text: 'must never commit', beforeChunk: async () => { started = true; await blocked.promise; } };
      }
      if (text.includes('first-child')) return { text: 'child summary' };
    }
    return { text: 'parent finished' };
  });
  async function invoke(id, name, args = {}, sid = parent) {
    const prompt = 'Tool request ' + id;
    queuedTools.set(prompt, {toolCalls:[{ id, name, arguments: args }]});
    try {
      const turn = await host.json('POST', sessions + sid + '/messages', {json:{message: prompt}});
      const results = findToolResults(await events(sid), id);
      assert.equal(results.length, 1, 'one result for ' + id + ', turn status ' + turn.reason);
      const [result] = results;
      const text = extractToolResultText(result);
      if (result.is_error) {
        assert.ok(text, 'denial includes an error');
        return { error: text };
      }
      // A repeated call may have a separate loop advisory after the tool output.
      return JSON.parse(result.content[0].text);
    } finally {
      queuedTools.delete(prompt);
    }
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

    const task = await invoke('task', 'team_task_create', { id: 'review', subject: 'Review report' });
    assert.equal(task.revision, 1);
    const initialBoard = await invoke('board-v1', 'team_task_list');
    assert.equal(initialBoard.provider_version, packageVersion(firstTeam));
    assert.ok(!Object.hasOwn(initialBoard, 'active_count'));
    const second = await invoke('create-running', 'spawn_subagent', { mode: 'spawn', prompt: 'blocked-child', wait: false });
    assert.equal(second.status, 'active');
    assert.notEqual(second.child_session_id, target);
    await waitUntil(() => started, {timeoutMs:5000, label:'blocked child model request'});
    await install(nextTeam);
    const pendingBoard = await invoke('board-pending', 'team_task_list');
    assert.deepEqual(pendingBoard.tasks, initialBoard.tasks);
    assert.equal(pendingBoard.active_count, 0);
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

    const paused = await invoke('create-pending', 'spawn_subagent', { mode: 'spawn', prompt: 'paused-child', wait: true });
    assert.equal(paused.status, 'awaiting_human', paused.error);
    assert.equal(paused.reason, 'LOOP_PAUSED');
    assert.equal(paused.operation_id, paused.child_session_id);
    const firstWaitRequest = mock.requests.length;
    const pending = await invoke('wait-pending', 'wait_subagent', { target: paused.child_session_id });
    const firstWaitMessages = mock.requests.slice(firstWaitRequest)
      .find(request => request.body?.messages?.length)?.body.messages;
    assert.ok(JSON.stringify(firstWaitMessages?.at(-1) ?? {}).includes('Tool request wait-pending'),
      'a child pause notice must not displace the actual user prompt');
    assert.equal(pending.status, 'awaiting_human');
    assert.equal(pending.operation_id, paused.operation_id);
    assert.equal(pending.stop_reason, paused.reason);
    assert.ok(!Object.hasOwn(pending, 'failed'));
    assert.ok((await invoke('other-end', 'cancel_subagent', { target: paused.child_session_id }, other)).error);
    const ended = await invoke('end-pending', 'cancel_subagent', { target: paused.child_session_id });
    assert.deepEqual(ended.cancelled, [paused.child_session_id]);
    const stopped = await invoke('wait-ended', 'wait_subagent', { target: paused.child_session_id });
    assert.equal(stopped.stop_reason, 'aborted');
    assert.equal(stopped.failed, true);

    // The review may outlive a single guest invocation. Only wait for the
    // original child, even when no verdict is ready at the first poll.
    holdingReview=true;
    const running = await invoke('create-slow','spawn_subagent',{mode:'spawn',prompt:'paused-child slow',wait:true});
    assert.equal(running.status,'active',running.error);
    assert.equal(running.operation_id,running.child_session_id);
    assert.ok(running.child_session_id);
    const slowWait = await invoke('wait-slow','wait_subagent',{target:running.child_session_id});
    assert.equal(slowWait.status,'pending',slowWait.error);
    assert.equal(slowWait.target,running.child_session_id);
    assert.equal(slowReviews,1);
    holdingReview=false;
    slow.resolve();
    const pendingSlow = await invoke('slow-settled','wait_subagent',{target:running.child_session_id});
    assert.equal(pendingSlow.status,'awaiting_human',pendingSlow.error);
    assert.equal(pendingSlow.operation_id,running.operation_id);
    assert.equal(pendingSlow.stop_reason,'LOOP_PAUSED');
    assert.deepEqual((await invoke('end-slow','cancel_subagent',{target:running.child_session_id})).cancelled,[running.child_session_id]);
    assert.equal((await catalog()).filter(entry=>entry.child_session_id===running.child_session_id).length,1);

    const edit = { id: task.id, expected_revision: 1, status: 'in_progress', owner_id: target };
    const changed = await invoke('change', 'team_task_update', edit);
    assert.equal(changed.revision, 2);
    assert.ok((await invoke('stale', 'team_task_update', { ...edit, status: 'completed' })).error);
    const board = await invoke('board', 'team_task_list');
    assert.equal(board.provider_version, packageVersion(nextTeam));
    assert.equal(board.active_count, 1);
    assert.equal(board.tasks[0].revision, 2);
    assert.equal(board.tasks[0].status, 'in_progress');
    const foreign = await invoke('foreign-board', 'team_task_list', {}, other);
    assert.deepEqual(foreign.tasks, []);
    assert.equal(foreign.active_count, 0);
    const control = '/api/v1/plugins/agistack.subagent-team';
    const current = await get(control + '/release');
    const rollback = await host.json('POST', control + '/rollback/' + current.revision, {json:{}});
    const rolled = await host.pollPluginTask(rollback.id);
    assert.equal(rolled.status, 'done', rolled.error);
    assert.equal(rolled.needs_restart, false);
    const restored = await invoke('board-restored', 'team_task_list');
    assert.equal(restored.provider_version, packageVersion(firstTeam));
    assert.ok(!Object.hasOwn(restored, 'active_count'));
    assert.deepEqual(restored.tasks, board.tasks);
    assert.deepEqual(findEventsByType(await events(parent), 'team_task_updated')
      .map(event => getEventData(event).snapshot.revision), [1, 2]);
    assert.equal(host.child.pid, pid);
  } finally { blocked.resolve(); slow.resolve(); }
});
