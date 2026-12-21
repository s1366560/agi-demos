// Public release probes exercise signed routes and tools separately from the
// visible controls. A and the fresh mount after rollback receive identical checks.
import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { invoke } from './desktop_dual_records.mjs';

const api = '/api/v1/p/';

export const variants = {
  'memory-graph': {
    async probe({id, stage, post, get, next, state}) {
      const path = api + id + '/memories';
      const title = 'Draft  for\r\n  ' + stage;
      const content = 'Notes\n' + stage;
      const saved = await post(path, {title, content});
      state.memories ??= new Map();
      assert.ok(saved.id && !state.memories.has(saved.id));
      state.memories.set(saved.id, {title: next ? 'Draft  for ' + stage : title, content});
      const rows = await get(path);
      for (const [key, item] of state.memories) {
        const row = rows.find(r => r.id === key);
        assert.equal(row?.title, item.title);
        assert.equal(row.content, item.content);
      }
    },
    async verify(root, next) {
      const save = root.getByRole('button', {name: 'Save', exact: true});
      await save.waitFor({state: 'visible'});
      assert.equal(await save.isDisabled(), next, 'empty memory form');
      return save;
    },
  },
  observability: {
    async probe({id, sessionId, stage, mock, post, get, next}) {
      const path = api + id + '/summary';
      const before = await get(path);
      mock.enqueueTurn({text: 'Observed ' + stage});
      const turn = await post(api + 'agistack.agent-runtime/sessions/' + sessionId + '/messages',
        {message: 'Check ' + stage});
      assert.equal(turn.reason, 'completed');
      const panel = await get(path + '?include_audit=true');
      assert.equal(panel.failed_stage, null);
      const {total_sessions: sessions, total_turns: turns} = panel.summary;
      assert.ok(sessions > 0 && turns > before.total_turns);
      if (next) assert.ok(Math.abs(panel.average_turns_per_session - turns / sessions) < 1e-9);
      else assert.ok(!Object.hasOwn(panel, 'average_turns_per_session'));
    },
    async verify(root, next) {
      await root.getByTestId('audit-binding').waitFor();
      const stats = root.locator('.card-title').filter({hasText: 'Sessions & Turns'}).locator('..');
      const [sessions, turns] = (await stats.locator('.mono').innerText()).split('/').map(Number);
      assert.ok(sessions > 0 && turns > 0);
      assert.equal((await stats.innerText()).includes((turns / sessions).toFixed(2) + ' turns per session'), next);
      return stats;
    },
  },
  orchestration: {
    async probe({id, sessionId, host, post, get, state, next}) {
      const path = api + id + '/schedules';
      const weekdays = {scope_id: sessionId, kind: 'weekdays', time: '09:45', title: 'Check ' + sessionId};
      if (!next) {
        assert.equal((await host.request('POST', path, {json: weekdays})).status, 400);
      }
      const saved = await post(path, next ? weekdays : {...weekdays, kind: 'daily'});
      assert.equal(saved.kind, next ? 'weekly' : 'daily');
      const date = new Date(saved.next_fire_at_ms);
      assert.ok(saved.active && date.getTime() > Date.now());
      assert.equal(date.toISOString().slice(11, 16), '09:45');
      if (next) assert.ok(date.getUTCDay() >= 1 && date.getUTCDay() <= 5);
      state.schedules ??= new Map();
      state.schedules.set(sessionId, saved);
      for (const [sid, item] of state.schedules) {
        const rows = await get(path + '?scope=' + encodeURIComponent(sid));
        assert.equal(rows.find(row => row.id === item.id)?.next_fire_at_ms, item.next_fire_at_ms);
      }
    },
    async verify(root, next) {
      const selector = root.locator('form select');
      await selector.waitFor({state: 'visible'});
      const option = selector.locator('option[value="weekdays"]');
      assert.equal(await option.count(), Number(next));
      if (next) {
        await selector.selectOption('weekdays');
        assert.equal(await root.locator('form input.mono').inputValue(), '09:00');
      }
      return selector;
    },
  },
  workflows: {
    async probe({id, stage, host, sessionId, post, get, state, next}) {
      const path = api + id + '/workflows';
      const key = 'review-public';
      const run = path + '/' + key + '/run';
      if (stage === 'original') {
        await post(path, {id: key, name: 'Review', steps: [
          {kind: 'approval_gate', id: 'review', prompt: 'Check {{input.project.name}}?'},
        ]});
        state.pending = [];
      }
      const nested = {session_id: sessionId, input: {project: {name: stage}}};
      if (!next) {
        assert.equal((await host.request('POST', run, {json: nested})).status, 400);
      }
      const result = await post(run, next ? nested : {session_id: sessionId, input: {'project.name': stage}});
      assert.equal(result.status, 'awaiting_approval');
      assert.equal(JSON.parse(result.steps[0].output).prompt, 'Check ' + stage + '?');
      state.pending.push(result);
      for (const old of state.pending) {
        const {session_id, run_id} = old;
        const saved = await get(path + '?' + new URLSearchParams({session_id, run_id}));
        assert.deepEqual(saved.steps, old.steps);
        if (stage === 'rollback') {
          const {approval_call_id} = JSON.parse(old.steps[0].output);
          const request = {session_id, decision: {run_id, approval_call_id, approve: true}};
          const done = await post(run, request);
          assert.equal(done.status, 'completed');
          assert.deepEqual(await post(run, request), done);
        }
      }
    },
    async verify(root, next) {
      const input = root.getByLabel('Workflow prompt');
      await input.waitFor({state: 'visible'});
      assert.equal(await root.getByText('{{input.project.name}}', {exact: true}).count(), Number(next));
      return input;
    },
  },
  'subagent-team': {
    async probe(ctx) {
      await invoke(ctx, 'team_task_create', {id: 'first', subject: 'Read'});
      await invoke(ctx, 'team_task_create', {id: 'second', subject: 'Review', blocked_by: ['first']});
      const board = await invoke(ctx, 'team_task_list', {});
      assert.equal(board.tasks.length, 2);
      assert.deepEqual(board.tasks.filter(t => t.ready).map(t => t.id), ['first']);
      assert.equal(board.ready_count, ctx.next ? 1 : undefined);
    },
    async verify(root, next) {
      const board = root.locator('.dag-summary');
      await board.waitFor({state: 'visible'});
      assert.equal(await board.getByText('1 ready', {exact: true}).count(), Number(next));
      return board;
    },
  },
  'skills-rules': {
    async probe(ctx) {
      const name = 'review-skill';
      const folder = join(ctx.workspaceDir, '.agents/skills', name);
      mkdirSync(folder, {recursive: true});
      const body = 'Review ' + ctx.stage + '  \r\n\t- Confirm the totals';
      writeFileSync(join(folder, 'SKILL.md'), [
        '---', 'name: ' + name, 'description: Review the totals', '---', body,
      ].join('\n'));
      await ctx.post(api + ctx.id + '/reload', {});
      const result = await invoke(ctx, 'skill', {name});
      const expected = ctx.next ? body.replace('\r\n', '\n') : body;
      assert.ok(String(result).includes(expected), String(result));
    },
    async verify(root, next) {
      const panel = root.locator('section').filter({hasText: 'Progressive Skills (SKILL.md)'});
      await panel.getByText('review-skill', {exact: true}).first().waitFor();
      const badge = panel.locator('.count-badge');
      const total = await panel.locator('article').count();
      const count = await panel.locator('article input:checked').count();
      assert.ok(count > 0);
      assert.equal(await badge.innerText(), next ? count + ' enabled / ' + total : String(total));
      return badge;
    },
  },
};
