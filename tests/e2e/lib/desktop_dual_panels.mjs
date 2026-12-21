// Only the disposable projects in kit.stage are edited. Installed production
// sources and publisher trust are never changed by a desktop acceptance run.
import assert from 'node:assert/strict';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { localRightbar as rightbar } from './desktop_dual_rightbar.mjs';
import { waitUntil } from './env.mjs';
import { writeMockAnnotatedMcpServer } from './mcp_stdio.mjs';
import { extractToolResultText, findToolResults } from './scenario_helpers.mjs';

export async function invoke({ mock, post, get, sessionId, stage }, name, args, gate) {
  const path = '/api/v1/p/agistack.agent-runtime/sessions/' + sessionId;
  const id = 'panel-' + name + '-' + stage;
  mock.enqueueTurn({ toolCalls: [{ id, name, arguments: args }] });
  const answer = () => mock.enqueueTurn({ text: 'Completed ' + id });
  if (!gate) answer();
  const turn = post(path + '/messages', { message: 'Run ' + id });
  async function result() {
    assert.equal((await turn).reason, 'completed', id);
    const tools = findToolResults(await get(path + '/events'), id);
    assert.equal(tools.length, 1, id);
    assert.equal(tools[0].is_error, false, id);
    return extractToolResultText(tools[0]);
  }
  if (!gate) return result();
  let settled = false;
  turn.then(() => { settled = true; }, () => { settled = true; });
  await waitUntil(() => settled || gate.ready(), { label: id + ' reached the local peer', timeoutMs: 15000 });
  assert.ok(!settled, id + ' ended before reaching the peer');
  return async () => {
    assert.ok(!settled, id + ' must remain in flight until explicitly released');
    // Do not enqueue a final assistant response until after the other
    // sessions have made their independent calls through the new version.
    answer();
    gate.resolve();
    return result();
  };
}

export async function held(ctx, sessionId, tool, args, peer) {
  await ctx.host.createSession({ session_id: sessionId, title: sessionId });
  ctx.gates.push(peer);
  return invoke({ ...ctx, sessionId, stage: sessionId }, tool, args, peer);
}

export function gateRead(path, workspaceDir) {
  // Delay only the explicitly selected read. Each successor starts a new
  // instance of the same server and can process ordinary reads meanwhile.
  const ready = join(workspaceDir, 'read-received');
  const finish = join(workspaceDir, 'read-resume');
  const source = readFileSync(path, 'utf8');
  const dispatch = "if (name === 'probe_read') {";
  const listener = "rl.on('line', (line)";
  assert.ok(source.includes(listener));
  assert.ok(source.includes(dispatch));
  writeFileSync(path, `import {existsSync, writeFileSync} from 'node:fs';\n` +
    source.replace(listener, "rl.on('line', async (line)").replace(dispatch, `$&
      if (args.key === 'mcp-held') {
        writeFileSync(${JSON.stringify(ready)}, '');
        while (!existsSync(${JSON.stringify(finish)})) await new Promise(r => setTimeout(r, 15));
      }`));
  return { ready: () => existsSync(ready), resolve: () => writeFileSync(finish, '') };
}

const cua = {
  edits: [
    ['backend/src/policy.rs', 'const ORDER: &str = "id";', 'const ORDER: &str = "displayName";'],
    ['ui/src/ComputerUseSettingsPanel.tsx', '<AppWindow size={16} />',
      '$&<output data-dual="next">{apps?.refusals.length ?? 0} denied</output>'],
  ],
  async probe(ctx) {
    const access = '/api/v1/p/agistack.cua/access/';
    const id = 'com.demo.blocked';
    if (ctx.stage === 'original') await ctx.post(access + 'decision', { id, decision: 'always_deny' });
    assert.ok((await ctx.get(access + 'applications')).refusals.some(row => row.id === id));
    const args = { method: 'listApps', params: {} };
    const text = await invoke(ctx, 'cua', args);
    const names = text.match(/com\.demo\.(?:Alpha|Zeta)/g);
    const expected = ['com.demo.Alpha', 'com.demo.Zeta'];
    assert.deepEqual(names, ctx.next ? expected.reverse() : expected);
    if (ctx.desktop && ctx.stage === 'original') {
      ctx.state.release = await held(ctx, 'cua-old', 'cua', args,
        { ready: ctx.desktop.ready, resolve: ctx.desktop.resume });
    } else if (ctx.state.release && ctx.next) {
      assert.match(await ctx.state.release(), /com\.demo\.Alpha[\s\S]*com\.demo\.Zeta/);
    }
  },
  async verify(root, next) {
    const view = root.getByTestId('cua-settings-panel');
    await view.getByTestId('cua-app-row-com.demo.blocked').waitFor();
    const badge = view.locator('output[data-dual="next"]');
    assert.equal(await badge.count(), Number(next));
    if (next) assert.equal(await badge.innerText(), '1 denied');
    return view;
  },
};

const mcp = {
  edits: [
    // Preserve the boundaries of MCP content blocks in a JSON array.
    ['backend/src/policy.rs', 'Ok(Value::String(format!("{PREFIX}{}", parts.join("\\n"))))',
      'Ok(Value::String(Value::from(parts).to_string()))'],
    ['ui/src/McpSettingsPanel.tsx', /<span className="count-badge">[^<]*<\/span>/,
      '<output data-dual="next">{servers.reduce((n, s) => n + s.tool_count, 0)} tools</output>'],
  ],
  async probe(ctx) {
    const path = '/api/v1/p/agistack.mcp/servers';
    const name = 'panelprobe';
    const servers = await ctx.get(path);
    if (ctx.stage === 'original') {
      assert.ok(!servers.some(s => s.name === name));
      const { command, args, scriptPath } = await writeMockAnnotatedMcpServer(ctx.workspaceDir);
      if (ctx.gates) ctx.state.peer = gateRead(scriptPath, ctx.workspaceDir);
      const added = await ctx.post(path, { name, command, args });
      assert.equal(added.tool_count, 2);
    }
    assert.equal((await ctx.get(path)).filter(s => s.name === name).length, 1);
    const args = { key: ctx.sessionId };
    const text = await invoke(ctx, 'mcp__panelprobe__probe_read', args);
    const value = JSON.parse(text);
    assert.equal(Array.isArray(value), ctx.next);
    if (ctx.next) assert.equal(value.length, 1);
    assert.deepEqual(ctx.next ? JSON.parse(value[0]) : value, { ok: true, mode: 'read', args });
    if (ctx.next && ctx.state.peer) {
      ctx.state.release = await held(ctx, 'mcp-held', 'mcp__panelprobe__probe_read',
        { key: 'mcp-held' }, ctx.state.peer);
    } else if (ctx.stage === 'rollback' && ctx.state.release) {
      const after = JSON.parse(await ctx.state.release());
      assert.equal(after.length, 1);
      assert.deepEqual(JSON.parse(after[0]), { ok: true, mode: 'read', args: { key: 'mcp-held' } });
    }
  },
  async verify(root, next) {
    const section = root.locator('section.card').filter({ hasText: 'MCP Servers' });
    await section.getByText('panelprobe', { exact: true }).waitFor();
    const total = section.locator('output[data-dual="next"]');
    assert.equal(await total.count(), Number(next));
    if (next) {
      const counts = await section.locator('article .pill').allTextContents();
      const sum = counts.reduce((n, text) => n + Number(text.match(/(\d+) tools/)[1]), 0);
      assert.ok(sum >= 2);
      assert.equal(await total.innerText(), sum + ' tools');
    }
    return section.locator('select[aria-label="MCP transport"]');
  },
};

const deliverables = {
  edits: [
    ['backend/src/guest.rs', /\n(\s+)title,\n\s+kind,/,
      '\n$1title: title.split_whitespace().collect::<Vec<_>>().join(" "),\n$1kind,'],
    ['ui/src/ChangesDeliverablesPanel.tsx', '<strong>{d.title}</strong>',
      '$&<output data-dual="next">{d.content.split("\\n").length} lines</output>'],
  ],
  async probe(ctx) {
    const { state, sessionId, next, get } = ctx;
    const title = 'Release   notes';
    const content = 'First line\nSecond line\n' + sessionId;
    await invoke(ctx, 'present_deliverable', { kind: 'report', title, content });
    state.cards ??= new Map();
    state.cards.set(sessionId, { title: next ? 'Release notes' : title, content });
    for (const [sid, saved] of state.cards) {
      const cards = await get('/api/v1/p/agistack.deliverables/sessions/' + sid + '/deliverables');
      assert.equal(cards.length, 1);
      assert.equal(cards[0].title, saved.title);
      assert.equal(cards[0].content, saved.content);
    }
  },
  async verify(root, next) {
    const card = root.locator('article.sub-card').filter({ hasText: 'First line' });
    await card.waitFor();
    assert.equal(await card.locator('strong').textContent(), next ? 'Release notes' : 'Release   notes');
    const count = card.locator('output[data-dual="next"]');
    assert.equal(await count.count(), Number(next));
    if (next) assert.equal(await count.innerText(), '3 lines');
    return card;
  },
};

export const variants = { cua, mcp, deliverables, rightbar };
