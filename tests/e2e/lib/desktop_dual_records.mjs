// Test-only edits applied to disposable copies by release(). Each backend
// observation comes from an installed plugin, independently of its UI marker.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { findToolResults } from './scenario_helpers.mjs';

const api = '/api/v1/p/';
const policy = 'backend/src/policy.rs';

export async function invoke({get, post, mock, sessionId}, name, args) {
  const path = api + 'agistack.agent-runtime/sessions/' + sessionId;
  const id = randomUUID();
  mock.enqueueTurns([
    {toolCalls: [{id, name, arguments: args}]},
    {text: 'Completed ' + id},
  ]);
  const turn = await post(path + '/messages', {message: 'Execute ' + name + ' ' + id});
  assert.equal(turn.reason, 'completed');
  const results = findToolResults(await get(path + '/events'), id);
  assert.equal(results.length, 1);
  assert.equal(results[0].is_error, false, name);
  const text = results[0].content[0].text;
  // Current skill presenters return a canonical text block. Historical
  // signed releases use a JSON string and team tools return JSON objects.
  if (name === 'skill' && text.startsWith('<skill_content ')) {
    assert.ok(text.startsWith('<skill_content name="' + args.name + '">'));
    assert.ok(text.trimEnd().endsWith('</skill_content>'));
    return text;
  }
  return JSON.parse(text);
}

async function control(locator, next) {
  await locator.waitFor({state: 'visible'});
  assert.equal(await locator.getAttribute('data-dual'), next ? 'next' : null);
  return locator;
}

export const variants = {
  'memory-graph': {
    edits: [
      [policy, 'let title = input["title"].as_str()?.trim();',
        'let title = input["title"].as_str()?.split_whitespace().collect::<Vec<_>>().join(" ");'],
      ['ui/src/MemoryGraphPanel.tsx', 'disabled={!title.trim() || !content.trim()}',
        'data-dual="next" disabled={!title.trim() || !content.trim() || !tags.trim()}'],
    ],
    async probe({id, stage, post, get, next, state}) {
      const path = api + id + '/memories';
      const title = 'Draft   for    ' + stage;
      const content = 'Notes ' + stage;
      const saved = await post(path, {title, content});
      state.memories ??= new Map();
      assert.ok(saved.id && !state.memories.has(saved.id));
      state.memories.set(saved.id, {title: next ? 'Draft for ' + stage : title, content});
      const rows = await get(path);
      for (const [key, item] of state.memories) {
        const row = rows.find(r => r.id === key);
        assert.equal(row?.title, item.title);
        assert.equal(row.content, item.content);
      }
    },
    async verify(root, next) {
      const save = await control(root.getByRole('button', {name: 'Save', exact: true}), next);
      await root.getByPlaceholder('Title', {exact: true}).fill('Review');
      await root.getByPlaceholder('Memory content...').fill('Check the totals');
      assert.equal(await save.isDisabled(), next, 'memory without tags');
      return save;
    },
  },
  observability: {
    edits: [
      ['backend/src/lib.rs', 'json!(refresh(host, &req).await)', [
        'let mut report = json!(refresh(host, &req).await);',
        'let sessions = report["summary"]["total_sessions"].as_u64().unwrap_or(0);',
        'let turns = report["summary"]["total_turns"].as_u64().unwrap_or(0);',
        'report["turns_per_session"] = json!(turns as f64 / sessions.max(1) as f64);',
        'report',
      ].join('\n')],
      ['ui/src/ObservabilityPanel.tsx', `<div className="card-title">{tr('obs.sessionsTurnsTitle')}</div>`,
        '<div className="card-title" data-dual="next">Sessions &amp; Turns · ' +
        '{((telemetry?.total_turns ?? 0) / Math.max(1, telemetry?.total_sessions ?? 0)).toFixed(2)} turns/session</div>'],
    ],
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
      if (next) assert.ok(Math.abs(panel.turns_per_session - turns / sessions) < 1e-9);
      else assert.ok(!Object.hasOwn(panel, 'turns_per_session'));
    },
    async verify(root, next) {
      await root.getByTestId('audit-binding').waitFor();
      const stats = await control(root.locator('.card-title').filter({hasText: 'Sessions & Turns'}), next);
      const [sessions, turns] = (await stats.locator('..').locator('.mono').innerText()).split('/').map(Number);
      assert.ok(sessions > 0 && turns > 0);
      const suffix = next ? ' · ' + (turns / sessions).toFixed(2) + ' turns/session' : '';
      assert.equal(await stats.innerText(), 'Sessions & Turns' + suffix);
      return stats;
    },
  },
  orchestration: {
    edits: [
      [policy, '.max(minimum);', '.max(minimum).div_ceil(300).saturating_mul(300);'],
      ['ui/src/SchedulesPanel.tsx', 'value={specValue}',
        'data-dual="next" type={kind === "every" ? "number" : "text"} ' +
        'min={kind === "every" ? 300 : undefined} step={kind === "every" ? 300 : undefined} value={specValue}'],
    ],
    async probe({id, sessionId, post, get, state, next}) {
      const path = api + id + '/schedules';
      const start = Date.now();
      const saved = await post(path, {
        scope_id: sessionId, kind: 'every', interval_secs: 3651, title: 'Periodic ' + sessionId,
      });
      const delta = (next ? 3900 : 3651) * 1000;
      assert.ok(saved.active && saved.next_fire_at_ms >= start + delta - 1000);
      assert.ok(saved.next_fire_at_ms <= Date.now() + delta + 1000);
      state.schedules ??= new Map();
      state.schedules.set(sessionId, saved);
      for (const [sid, item] of state.schedules) {
        const rows = await get(path + '?scope=' + encodeURIComponent(sid));
        assert.equal(rows.find(row => row.id === item.id)?.next_fire_at_ms, item.next_fire_at_ms);
      }
    },
    async verify(root, next) {
      const interval = await control(root.locator('form:has(select) input.mono'), next);
      assert.deepEqual(await interval.evaluate(el => [el.type, el.min, el.step]),
        next ? ['number', '300', '300'] : ['text', '', '']);
      return interval;
    },
  },
  workflows: {
    edits: [
      [policy, 'rendered.push_str(v);', 'rendered.push_str(v.trim());'],
      ['ui/src/WorkflowPanel.tsx',
        /^[\s\S]+$/, source => source
          .replace('const [wfGate, setWfGate] = useState(false);', 'const [wfGate, setWfGate] = useState(true);')
          .replaceAll('setWfGate(false);', 'setWfGate(true);')
          .replace('className="toggle-switch toggle-switch-labeled"', 'data-dual="next" $&')],
    ],
    async probe({id, stage, sessionId, post, get, state, next}) {
      const path = api + id + '/workflows';
      const key = 'review-dual';
      const run = path + '/' + key + '/run';
      if (stage === 'original') {
        await post(path, {id: key, name: 'Review', steps: [
          {kind: 'approval_gate', id: 'review', prompt: 'Check [{{input.item}}]?'},
        ]});
        state.pending = [];
      }
      const item = '  ' + stage + '  ';
      const result = await post(run, {session_id: sessionId, input: {item}});
      assert.equal(result.status, 'awaiting_approval');
      assert.equal(JSON.parse(result.steps[0].output).prompt, 'Check [' + (next ? stage : item) + ']?');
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
      const zh = await root.evaluate(el => el.ownerDocument.documentElement.lang.startsWith('zh'));
      const gate = await control(root.locator('label').filter({hasText: zh ? '添加人工审批步骤' : 'Add HITL Approval Gate'}), next);
      assert.equal(await gate.locator('input').isChecked(), next);
      return gate;
    },
  },
  'subagent-team': {
    edits: [
      ['backend/src/team_tasks.rs', 'view["provider_version"] = json!(crate::manifest().version);',
        '$&\n        let ready: Vec<_> = view["tasks"].as_array().into_iter().flatten().filter(|row| row["ready"] == true).map(|row| row["id"].clone()).collect();' +
        '\n        view["ready_ids"] = json!(ready);'],
      ['ui/src/TeamBoardPanel.tsx', '<div className="dag-summary">',
        '$&<output data-dual="next">Ready · {tasks.filter(t => t.status === "pending" && !t.blocked_by.length).length}</output>'],
    ],
    async probe(ctx) {
      const task = await invoke(ctx, 'team_task_create', {id: 'first', subject: 'Read'});
      assert.equal(task.revision, 1);
      await invoke(ctx, 'team_task_create', {id: 'second', subject: 'Review', blocked_by: ['first']});
      const board = await invoke(ctx, 'team_task_list', {});
      assert.equal(board.tasks.length, 2);
      assert.deepEqual(board.tasks.filter(t => t.ready).map(t => t.id), ['first']);
      assert.deepEqual(board.ready_ids, ctx.next ? ['first'] : undefined);
    },
    async verify(root, next) {
      const zh = await root.evaluate(el => el.ownerDocument.documentElement.lang.startsWith('zh'));
      const board = root.locator('.panel-stack:has(> .dag-board)');
      await board.getByRole('button', {name: zh ? '写入范围' : 'Write Scopes', exact: true}).waitFor({state:'visible'});
      const ready = board.locator('.dag-column').first().locator('.dag-task-card:not(:has(.dag-blocked-callout))');
      const count = await ready.count();
      const badge = root.locator('output[data-dual="next"]');
      assert.equal(await badge.count(), Number(next));
      assert.equal(count, 1, 'one task is unblocked');
      if (next) assert.equal(await badge.innerText(), 'Ready · ' + count);
      return board;
    },
  },
  'skills-rules': {
    edits: [
      [policy, '.replace("\\r\\n", "\\n")', '.replace("\\r\\n", "\\n").replace(\'\\t\', "    ")'],
      ['ui/src/SkillsPanel.tsx', '<span className="count-badge">', '<span className="count-badge" data-dual="next">'],
    ],
    async probe(ctx) {
      const name = 'dual-skill';
      const folder = join(ctx.workspaceDir, '.agents/skills', name);
      mkdirSync(folder, {recursive: true});
      const body = 'Review ' + ctx.stage + '\n\t- Confirm the totals';
      writeFileSync(join(folder, 'SKILL.md'), [
        '---', 'name: ' + name, 'description: Review the totals', '---', body,
      ].join('\n'));
      await ctx.post(api + ctx.id + '/reload', {});
      const result = await invoke(ctx, 'skill', {name});
      const expected = ctx.next ? body.replace('\t', '    ') : body;
      assert.ok(String(result).includes(expected), String(result));
    },
    async verify(root, next) {
      const panel = root.locator('section').filter({hasText: 'Progressive Skills (SKILL.md)'});
      await panel.getByText('dual-skill', {exact: true}).first().waitFor();
      const badge = await control(panel.locator('.count-badge'), next);
      const total = await panel.locator('article').count();
      const count = await panel.locator('article input:checked').count();
      assert.ok(count > 0);
      assert.equal(await badge.innerText(), count + ' enabled / ' + total);
      return badge;
    },
  },
};
