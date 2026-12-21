// Exercise the shipped clients and guest policies. Only the local MCP peer and
// desktop input helper are controlled, never the signed files or API replies.
import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import { gateRead, held, invoke } from './desktop_dual_panels.mjs';
import { writeMockAnnotatedMcpServer } from './mcp_stdio.mjs';

const appsById = ['com.demo.Alpha', 'com.demo.Zeta'];
function checkApps(text, byId) {
  const ids = text.match(/com\.demo\.(?:Alpha|Zeta)/g);
  assert.deepEqual(ids, byId ? appsById : [...appsById].reverse());
}

const cua = {
  async probe(ctx) {
    const access = '/api/v1/p/agistack.cua/access/';
    const id = 'com.demo.blocked';
    if (ctx.stage === 'original') await ctx.post(access + 'decision', { id, decision: 'always_deny' });
    const { refusals } = await ctx.get(access + 'applications');
    assert.ok(refusals.some(row => row.id === id));
    const args = { method: 'listApps', params: {} };
    checkApps(await invoke(ctx, 'cua', args), ctx.next);
    assert.equal(ctx.desktop.pids().length, 1);
    if (ctx.stage === 'original') {
      ctx.state.release = await held(ctx, 'cua-old', 'cua', args,
        { ready: ctx.desktop.ready, resolve: ctx.desktop.resume });
    } else if (ctx.next) {
      checkApps(await ctx.state.release(), false);
    }
  },
  async verify(root, next) {
    const view = root.getByTestId('cua-saved-applications');
    await view.getByTestId('cua-app-row-com.demo.blocked').waitFor();
    assert.equal(await view.getByText('0 allowed · 1 denied', { exact: true }).count(), Number(next));
    return view;
  },
};

const mcp = {
  async probe(ctx) {
    const path = '/api/v1/p/agistack.mcp/servers';
    const name = 'panelprobe';
    const tool = 'mcp__panelprobe__probe_read';
    if (ctx.stage === 'original') {
      const { command, args, scriptPath } = await writeMockAnnotatedMcpServer(ctx.workspaceDir);
      const peer = readFileSync(scriptPath, 'utf8');
      const blank = peer.replace('Read-only probe tool for dynamic risk verification', '   ');
      assert.notEqual(blank, peer);
      writeFileSync(scriptPath, blank);
      ctx.state.peer = gateRead(scriptPath, ctx.workspaceDir);
      assert.equal((await ctx.post(path, { name, command, args })).tool_count, 2);
    }
    assert.equal((await ctx.get(path)).filter(s => s.name === name).length, 1);
    const start = ctx.mock.requests.length;
    const args = { key: ctx.sessionId };
    const value = JSON.parse(await invoke(ctx, tool, args));
    assert.deepEqual(value, { ok: true, mode: 'read', args });
    const descriptor = ctx.mock.requests.slice(start).flatMap(req => req.body?.tools ?? [])
      .find(t => t.function?.name === tool)?.function;
    assert.ok(descriptor);
    assert.equal(descriptor.description ?? '', ctx.next ? 'MCP tool probe_read on panelprobe' : '');
    if (ctx.next) {
      ctx.state.release = await held(ctx, 'mcp-held', tool, { key: 'mcp-held' }, ctx.state.peer);
    } else if (ctx.stage === 'rollback') {
      assert.deepEqual(JSON.parse(await ctx.state.release()), {
        ok: true, mode: 'read', args: { key: 'mcp-held' },
      });
    }
  },
  async verify(root, next) {
    const section = root.locator('section.card').filter({ hasText: 'MCP Servers' });
    await section.getByText('panelprobe', { exact: true }).waitFor();
    const counts = await section.locator('article .pill').allTextContents();
    const tools = counts.reduce((n, text) => n + Number(text.match(/(\d+) tools/)[1]), 0);
    assert.ok(tools >= 2);
    const servers = counts.length;
    const summary = servers + (servers === 1 ? ' server' : ' servers') + ' · ' + tools + ' tools';
    const badge = section.locator('.count-badge');
    assert.equal(await badge.innerText(), next ? summary : String(servers));
    return badge;
  },
};

const deliverables = {
  async probe(ctx) {
    const { state, stage, sessionId, next, get } = ctx;
    const rows = ['Draft', 'Release notes'].map(title => ({
      title, kind: 'report', content: title + ' for ' + sessionId,
    }));
    for (const [index, row] of rows.entries()) {
      await invoke({ ...ctx, stage: stage + '-' + index }, 'present_deliverable', row);
    }
    state.cards ??= new Map();
    state.cards.set(sessionId, rows);
    for (const [sid, saved] of state.cards) {
      const path = '/api/v1/p/agistack.deliverables/sessions/' + sid + '/deliverables';
      const cards = await get(path);
      assert.deepEqual(cards.map(({ title, kind, content }) => ({ title, kind, content })), saved);
      assert.deepEqual(await get(path + '?latest=true'), next ? cards.slice(-1) : cards);
    }
  },
  async verify(root, next) {
    const titles = root.locator('article.sub-card strong');
    await titles.nth(1).waitFor();
    assert.deepEqual(await titles.allTextContents(), next ? ['Release notes', 'Draft'] : ['Draft', 'Release notes']);
    return titles.first();
  },
};

export const variants = { cua, mcp, deliverables };
