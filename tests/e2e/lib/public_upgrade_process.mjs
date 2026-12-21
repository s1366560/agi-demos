// Keep all peers under the temporary profile. Browser and LSP execute the
// native binaries contained in the signed archives, never operator binaries.
import assert from 'node:assert/strict';
import { existsSync, mkdirSync, realpathSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { waitUntil } from './env.mjs';
import { startMockBrowserBridgeServer } from './mcp_stdio.mjs';
import { processFixtures } from './process_fixtures.mjs';
import { recordingDesktop } from './recording_desktop.mjs';
import { extractToolResultText, findToolResults } from './scenario_helpers.mjs';
import { connectRawWs } from './ws_client.mjs';

const api = '/api/v1/p/agistack.';
const workspace = api + 'dev-workspace';
const access = api + 'cua/access/';

export async function prepareProcesses({ profile, dataDir, workspaceDir, env, t }) {
  const fixture = name => {
    const stage = join(dataDir, name);
    mkdirSync(stage);
    return { stage, options: { workspaceDir, env } };
  };
  const desktop = recordingDesktop(fixture('recording'));
  const peers = { desktop, t };
  if (profile === 'cloud') return peers;

  // processFixtures provides a controlled language server for both Linux and
  // macOS. Only its executable path is selected in the LSP plugin's settings.
  peers.language = processFixtures(fixture('language'));
  const bridge = await startMockBrowserBridgeServer({ tabs: async () => {
    const title = peers.title;
    await peers.hold?.();
    return [{ tabId: 7, windowId: 1, title, url: 'http://127.0.0.1/', active: true }];
  } });
  t.after(() => bridge.close());
  env.AGISTACK_BROWSER_BRIDGE_URL = bridge.wsUrl;
  env.AGISTACK_BROWSER_BRIDGE_TOKEN = undefined;
  const dir = join(dataDir, 'profiles', 'desktop');
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, 'profile.patch.yaml'), JSON.stringify({
    version: 2, revision: 0, rows: {
      'agistack.browser': { config: { bridge_url: bridge.wsUrl } },
      'agistack.lsp': { config: { command: env.AGISTACK_LSP_COMMAND, language: 'c' } },
    },
  }), { flag: 'wx' });
  return peers;
}

function modelTool({ mock, get, post, id, sessionId }) {
  const session = api + 'agent-runtime/sessions/' + sessionId;
  return async (stage, name, args, gate) => {
    const call = id.slice('agistack.'.length) + '-' + stage;
    const finish = () => mock.enqueueTurn({ text: 'finished ' + call });
    mock.enqueueTurn({ toolCalls: [{ id: call, name, arguments: args }] });
    if (!gate) finish();
    const turn = post(session + '/messages', { message: 'Probe ' + call });
    const verify = async () => {
      const result = await turn;
      assert.equal(result.reason, 'completed', call);
      const calls = findToolResults(await get(session + '/events'), call);
      assert.equal(calls.length, 1, call);
      const body = extractToolResultText(calls[0]);
      assert.equal(calls[0].is_error, false, call + ' ' + body.slice(0, 170));
      return body;
    };
    if (!gate) return verify();

    // Hold the real tool at its local peer, with no queued model response.
    // The next invocation may run only after the host has rolled back.
    let ended = false;
    turn.then(() => { ended = true; }, () => { ended = true; });
    await waitUntil(() => ended || gate.ready(), { label: call + ' reached peer', timeoutMs: 10000 });
    assert.ok(!ended, call + ' never reached peer');
    return async () => {
      assert.ok(!ended, call + ' ended during rollback');
      finish();
      gate.resume();
      return verify();
    };
  };
}

function bridgeGate(peers) {
  const hold = Promise.withResolvers();
  let entered = false;
  peers.hold = () => {
    entered = true;
    return hold.promise;
  };
  peers.t.after(hold.resolve);
  return { ready: () => entered, resume: () => { peers.hold = undefined; hold.resolve(); } };
}

function languageGate(peers) {
  const path = suffix => peers.language.marker('lsp-one-' + suffix);
  writeFileSync(path('pause'), '');
  return { ready: () => existsSync(path('ready')), resume: () => writeFileSync(path('resume'), '') };
}

function acrossRollback(tool, gate, request) {
  let pending;
  return async stage => {
    if (stage === 'rollback') {
      const { verify, finish } = pending;
      verify(await finish());
    }
    const { name, args, verify } = await request(stage);
    const output = await tool(stage, name, args, stage === 'updated' ? gate() : null);
    if (stage === 'updated') pending = { verify, finish: output };
    else verify(output);
  };
}

async function terminalProbe({ host, sessionId, get, post, processes, workspaceDir }) {
  const path = workspace + '/terminals';
  const term = await post(path, { session_id: sessionId });
  const query = '?session_id=' + encodeURIComponent(sessionId);
  const socket = await connectRawWs(host.wsUrl + workspace + '/ws/terminals/' + term.terminal_id + query,
    { headers: host.authHeaders() });
  processes.t.after(() => socket.close());
  return async stage => {
    const info = await get(workspace + '/workspace');
    assert.equal(info.current_root, realpathSync(workspaceDir));
    const setup = stage === 'original' ? 'export SAVED=live; ' : '';
    socket.sendJson({ type: 'input', data: setup + 'echo "$SAVED-' + stage + '"\r' });
    await socket.waitForJson(f => f.type === 'output' && f.data.includes('live-' + stage), 10000);
    if (stage === 'rollback') {
      await socket.close();
      const removed = await host.request('DELETE', path + '/' + term.terminal_id + query);
      assert.ok(removed.status >= 200 && removed.status < 300);
    }
  };
}

async function checkSidecar(get, name) {
  const server = await waitUntil(async () => {
    const status = await get(api + name + '/status');
    return status.connected && status.servers[0];
  }, { label: name + ' connected', timeoutMs: 15000 });
  assert.match(server.program_sha256, /^[a-f0-9]{64}$/);
  assert.ok(server.tool_count > 0);
  const peers = await get(api + 'mcp/servers');
  const matches = peers.filter(p => p.name === 'agistack_' + name && p.transport === 'stdio');
  assert.equal(matches.length, 1);
  assert.equal(matches[0].tool_count, server.tool_count);
}

export async function processProbe(ctx) {
  const { id, profile, workspaceDir, get, post, host, auth, processes } = ctx;
  const cloud = profile === 'cloud';
  const tool = modelTool(ctx);
  const browser = acrossRollback(tool, () => bridgeGate(processes), async stage => {
    await checkSidecar(get, 'browser');
    const title = id + '-bridge-' + stage;
    processes.title = title;
    return {
      name: 'mcp__agistack_browser__browser_list_tabs', args: { backend: 'chrome' },
      verify: text => assert.ok(text.includes(title)),
    };
  });
  switch (id) {
    case 'agistack.dev-workspace':
      return terminalProbe(ctx);
    case 'agistack.browser':
      return browser;
    case 'agistack.lsp':
      return acrossRollback(tool, () => languageGate(processes), async stage => {
        await checkSidecar(get, 'lsp');
        const source = 'definition-' + stage;
        writeFileSync(join(workspaceDir, 'main.c'), source);
        return {
          name: 'mcp__agistack_lsp__lsp',
          args: { operation: 'goToDefinition', file_path: 'main.c', line: 1, character: 1 },
          verify: text => {
            assert.ok(text.includes(source));
            assert.match(text, /workspace\/main\.c/);
          },
        };
      });
    case 'agistack.mcp':
      return async stage => {
        const capabilities = await get(api + 'mcp/capabilities');
        assert.ok(capabilities.can_manage);
        assert.equal(capabilities.transports.includes('stdio'), !cloud);
        if (!cloud) return browser(stage);
        const url = api + 'mcp/servers';
        const before = await get(url);
        const denied = await host.request('POST', url, {
          auth, json: { name: 'blocked', transport: 'stdio', command: 'no-such-command' },
        });
        assert.equal(denied.status, 403);
        assert.deepEqual(await get(url), before);
      };
    case 'agistack.tools-workspace':
      return async stage => {
        const status = await get(api + 'tools-workspace/status');
        assert.ok(status.tools.includes('read'));
        const content = 'isolated-' + stage;
        const path = 'probe-' + stage + '.txt';
        writeFileSync(join(workspaceDir, path), content);
        assert.ok((await tool(stage, 'read', { path })).includes(content));
      };
    case 'agistack.cua':
      return async stage => {
        const decision = { id: 'com.demo.blocked', decision: 'always_deny' };
        if (cloud) {
          const system = await get(access + 'system');
          assert.equal(system.helper_available, false);
          assert.equal(system.supports_system_input, false);
          const result = await host.request('POST', access + 'decision', { auth, json: decision });
          assert.equal(result.status, 403);
          assert.deepEqual(processes.desktop.pids(), []);
          return;
        }
        if (stage === 'original') await post(access + 'decision', decision);
        const { refusals } = await get(access + 'applications');
        assert.ok(refusals.some(row => row.id === decision.id));
        const text = await tool(stage, 'cua', { method: 'listApps', params: {} });
        assert.match(text, stage === 'updated'
          ? /com\.demo\.Alpha[\s\S]*com\.demo\.Zeta/
          : /com\.demo\.Zeta[\s\S]*com\.demo\.Alpha/);
        assert.equal(processes.desktop.pids().length, 1);
      };
    case 'agistack.rightbar':
      return async () => {
        const { slots } = await get('/api/v1/ui/assembly');
        const own = slots.filter(s => s.plugin_id === id);
        for (const [slot, symbol] of [['workspace.rightbar', 'Rightbar'], ['workspace.bottom', 'Bottom']]) {
          const entries = own.filter(row => row.slot === slot);
          assert.equal(entries.length, 1, slot);
          assert.equal(entries[0].export_name, symbol);
          assert.ok(entries[0].module_url);
        }
      };
    default:
      throw new Error('No process probe for ' + id);
  }
}
