// Signed agistack.opensky lifecycle, Cloud profile rejection, authenticated
// loopback Surface Bridge WS, live parallel V1 -> V2 approval drain, rollback,
// and explicit disable/teardown against the real compiled agistack-host binary.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { randomBytes, timingSafeEqual } from 'node:crypto';
import { once } from 'node:events';
import { mkdirSync } from 'node:fs';
import { createServer } from 'node:http';
import { join } from 'node:path';
import test from 'node:test';
import { assertBinaryExists, REPO_ROOT, waitUntil } from './lib/env.mjs';
import { startHost } from './lib/host_process.mjs';
import {
  installLocalPluginAndWait,
  startCloudWithSuperadmin,
} from './lib/scenario_helpers.mjs';
import { packageVersion, signedPackages } from './lib/signed_packages.mjs';
import { release } from './lib/stream_upgrade.mjs';
import {
  computeWsAcceptKey,
  createWsFrameDecoder,
  encodeWsFrame,
} from './lib/ws_client.mjs';

const PLUGIN_ID = 'agistack.opensky';
const SURFACE_BRIDGE_PATH = '/api/v1/desktop-surface/ws';
const API_BASE = `/api/v1/p/${PLUGIN_ID}`;
const CONTROL_BASE = `/api/v1/plugins/${PLUGIN_ID}`;

// Minimal valid 1x1 transparent PNG for isolated browser preview verification.
const TINY_PNG_B64 =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';

function constantTimeTokenMatch(actual, expected) {
  const a = Buffer.from(String(actual || ''), 'utf8');
  const b = Buffer.from(String(expected || ''), 'utf8');
  return a.length === b.length && timingSafeEqual(a, b);
}

/**
 * Starts a loopback RFC6455 Surface Bridge server matching Electron's
 * `surfaceBridge.ts` contract (no Origin header, Bearer token, JSON-RPC 2.0
 * tagged with `scope: { plugin_id, generation, lease_id }`).
 */
async function startMockSurfaceBridge() {
  const token = randomBytes(32).toString('hex');
  const expectedAuth = `Bearer ${token}`;
  const calls = [];
  const sockets = new Set();
  let connected = false;
  let consentGate = null;

  function armConsentGate() {
    const deferred = Promise.withResolvers();
    consentGate = {
      promise: deferred.promise,
      resolve: (verdict) => deferred.resolve(verdict),
    };
    return consentGate;
  }

  function handleRpc(rpc) {
    const { method, params = {}, scope = null } = rpc;
    calls.push({ method, scope, params });

    switch (method) {
      case 'surface.bind_hotkeys':
        return Promise.resolve({ ok: true, bound: params.bindings?.length ?? 0 });
      case 'surface.unbind_hotkeys':
      case 'surface.set_tray_status':
      case 'surface.open_floating_bar':
      case 'surface.close_floating_bar':
      case 'surface.overlay_mark':
      case 'surface.overlay_clear':
      case 'surface.query_state':
      case 'lease.release_generation':
      case 'lease.revoke_plugin':
      case 'consent.cancel':
        return Promise.resolve({ ok: true, method });
      case 'capture.permissions':
        return Promise.resolve({
          platform: process.platform,
          screen: 'granted',
          microphone: 'not-determined',
          accessibility: true,
        });
      case 'browser.open':
        return Promise.resolve({
          session_id: 'iso-e2e-1',
          origin: 'https://example.com',
          url: params.url || 'https://example.com/',
        });
      case 'browser.locate':
        return Promise.resolve({
          control_id: 'ctrl-pay',
          stable_frames: 2,
          origin: 'https://example.com',
          url: 'https://example.com/',
          role: 'button',
          dom_state_hash: 'dom-before',
        });
      case 'browser.preview':
        return Promise.resolve({
          preview_image_base64: TINY_PNG_B64,
          pixel_hash: 'pix-before',
          dom_state_hash: 'dom-before',
        });
      case 'consent.request':
        if (consentGate) {
          const gate = consentGate;
          consentGate = null;
          return gate.promise;
        }
        return Promise.resolve({ approved: true });
      case 'browser.commit':
        return Promise.resolve({
          committed: true,
          confirmed: true,
          dom_changed: true,
          pixel_changed: true,
          after_dom_hash: 'dom-after',
          after_pixel_hash: 'pix-after',
        });
      case 'browser.close':
        return Promise.resolve({ closed: true });
      default:
        return Promise.resolve({ ok: true, method });
    }
  }

  const server = createServer((_req, res) => {
    res.writeHead(426, { 'Content-Type': 'text/plain' });
    res.end('Upgrade Required');
  });

  server.on('upgrade', (req, socket) => {
    const auth = req.headers.authorization;
    const hasOrigin = req.headers.origin !== undefined;
    if (
      req.url !== SURFACE_BRIDGE_PATH ||
      hasOrigin ||
      !constantTimeTokenMatch(auth, expectedAuth)
    ) {
      socket.write('HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\n');
      socket.destroy();
      return;
    }

    const wsKey = req.headers['sec-websocket-key'];
    const accept = computeWsAcceptKey(wsKey);
    socket.write(
      'HTTP/1.1 101 Switching Protocols\r\n' +
        'Upgrade: websocket\r\n' +
        'Connection: Upgrade\r\n' +
        `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
    );

    sockets.add(socket);
    connected = true;
    const decoder = createWsFrameDecoder();

    const sendJson = (obj) => {
      if (socket.destroyed) return;
      const frame = encodeWsFrame({
        opcode: 0x1,
        payload: Buffer.from(JSON.stringify(obj), 'utf8'),
        masked: false,
      });
      socket.write(frame);
    };

    socket.on('data', (chunk) => {
      const frames = decoder.push(chunk);
      for (const frame of frames) {
        if (frame.opcode === 0x8) {
          socket.end();
          return;
        }
        if (frame.opcode === 0x9) {
          socket.write(
            encodeWsFrame({ opcode: 0xa, payload: frame.payload, masked: false }),
          );
          continue;
        }
        if (frame.opcode !== 0x1) continue;
        let rpc;
        try {
          rpc = JSON.parse(frame.payload.toString('utf8'));
        } catch {
          continue;
        }
        if (rpc && rpc.id !== undefined && typeof rpc.method === 'string') {
          Promise.resolve(handleRpc(rpc)).then(
            (result) => sendJson({ jsonrpc: '2.0', id: rpc.id, result }),
            (err) =>
              sendJson({
                jsonrpc: '2.0',
                id: rpc.id,
                error: { code: -32000, message: String(err?.message || err) },
              }),
          );
        }
      }
    });

    socket.on('close', () => {
      sockets.delete(socket);
      connected = sockets.size > 0;
    });
    socket.on('error', () => {
      sockets.delete(socket);
      connected = sockets.size > 0;
    });
  });

  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const { port } = server.address();

  return {
    port,
    token,
    calls,
    isConnected: () => connected,
    armConsentGate,
    async close() {
      if (consentGate) {
        consentGate.resolve({ approved: false, reason: 'bridge_closed' });
        consentGate = null;
      }
      for (const s of sockets) s.destroy();
      sockets.clear();
      server.closeAllConnections?.();
      server.close();
    },
  };
}

test(
  'signed opensky package passes strict check, rejects Cloud, and drains V1->V2 live on Desktop',
  { timeout: 420000 },
  async (t) => {
    const hostBin = assertBinaryExists('host');

    // 1. Strict source validation must succeed cleanly on plugins/agistack.opensky.
    const strictCheck = execFileSync(
      hostBin,
      ['plugin', 'check', join(REPO_ROOT, 'plugins', PLUGIN_ID), '--strict'],
      { encoding: 'utf8', timeout: 60000 },
    );
    assert.match(strictCheck, /Checked agistack\.opensky@0\.1\.0/);

    // 2. Pack, keygen, sign, and verify V1 (0.1.0) and V2 (0.1.1) in a temp directory.
    const kit = signedPackages();
    let bridge;
    let desktopHost;
    let activeGate = null;

    t.after(async () => {
      activeGate?.resolve({ approved: false, reason: 'test_cleanup' });
      await desktopHost?.stop();
      await bridge?.close();
      kit.cleanup();
    });

    bridge = await startMockSurfaceBridge();

    const [pkgV1, pkgV2] = release(
      kit,
      'opensky',
      [
        [
          'backend/src/policy.rs',
          'pub fn dispatch(operation: &str, input: Value) -> Option<Value> {',
          'pub fn dispatch(operation: &str, input: Value) -> Option<Value> {\n    let _v2_release_marker = "0.1.1";',
        ],
      ],
      false,
    );
    assert.equal(packageVersion(pkgV1), '0.1.0');
    assert.equal(packageVersion(pkgV2), '0.1.1');

    // 3. Cloud profile MUST reject installing agistack.opensky (platforms = ["desktop"]).
    await t.test('cloud profile rejects desktop-only opensky package', async (child) => {
      const cloudDataDir = join(kit.stage, 'cloud-data');
      const cloudWorkspaceDir = join(kit.stage, 'cloud-workspace');
      mkdirSync(cloudDataDir, { recursive: true });
      mkdirSync(cloudWorkspaceDir, { recursive: true });
      kit.trust(cloudDataDir, 'cloud');
      const { host: cloudHost, adminAuth } = await startCloudWithSuperadmin(child, {
        adminPassword: `${randomBytes(16).toString('hex')}!Aa`,
        hostOpts: {
          dataDir: cloudDataDir,
          workspaceDir: cloudWorkspaceDir,
          env: { HOME: kit.stage, PATH: '/usr/bin:/bin' },
        },
      });
      const cloudJob = await installLocalPluginAndWait(cloudHost, pkgV1, {
        auth: adminAuth,
        acceptRisk: false,
      });
      assert.equal(
        cloudJob.status,
        'failed',
        `Expected Cloud install of agistack.opensky to fail, got: ${JSON.stringify(cloudJob)}`,
      );
      assert.match(
        cloudJob.error || '',
        /incompatible|platforms|desktop/i,
        `Expected platform compatibility error, got: ${cloudJob.error}`,
      );
      const cloudPlugins = (await cloudHost.json('GET', '/api/v1/plugins', { auth: adminAuth }))
        .plugins;
      assert.equal(
        cloudPlugins.some((p) => p.id === PLUGIN_ID && p.state === 'active'),
        false,
        'agistack.opensky must never activate on Cloud profile',
      );
      const cloudStatus = await cloudHost.request('GET', `${API_BASE}/status`, {
        auth: adminAuth,
      });
      assert.equal(cloudStatus.status, 503);
    });

    // 4. Desktop profile boots with authenticated loopback Surface Bridge WS,
    //    installs signed V1, drains an open Approval Window across live V1->V2
    //    parallel upgrade, rolls back cleanly, and revokes leases on disable.
    kit.trust(kit.options.dataDir, 'desktop');
    desktopHost = await startHost({
      ...kit.options,
      profile: 'desktop',
      env: {
        ...kit.options.env,
        AGISTACK_DESKTOP_SURFACE_PORT: String(bridge.port),
        AGISTACK_DESKTOP_SURFACE_TOKEN: bridge.token,
      },
    });
    const hostPid = desktopHost.child.pid;

    await waitUntil(() => bridge.isConnected(), {
      label: 'desktop host connected to loopback surface bridge',
      timeoutMs: 10000,
    });

    async function publishSigned(pkg) {
      const task = await installLocalPluginAndWait(desktopHost, pkg, {
        acceptRisk: false,
      });
      assert.equal(task.status, 'done', task.error || JSON.stringify(task));
      assert.equal(task.needs_restart, false);
      assert.equal(desktopHost.child.pid, hostPid);
    }

    // Install signed V1 (0.1.0).
    await publishSigned(pkgV1);

    const statusV1 = await desktopHost.json('GET', `${API_BASE}/status`);
    assert.equal(statusV1.mounted, true);
    const diagV1 = await desktopHost.json('GET', `${API_BASE}/diagnostics`);
    assert.ok(
      Array.isArray(diagV1.items) &&
        diagV1.items.some((item) => item.name === 'safety_policy' && item.ok === true),
      `expected safety_policy diagnostic ok, got: ${JSON.stringify(diagV1)}`,
    );
    const permsV1 = await desktopHost.json('GET', `${API_BASE}/permissions`);
    assert.equal(permsV1.surface_bridge_connected, true);
    assert.equal(permsV1.bridge_permissions?.accessibility, true);
    assert.equal(permsV1.bridge_permissions?.screen, 'granted');
    assert.equal(permsV1.bridge_permissions?.microphone, 'not-determined');
    assert.equal(typeof permsV1.permissions?.accessibility, 'string');
    assert.equal(typeof permsV1.permissions?.screen, 'string');
    assert.equal(typeof permsV1.permissions?.microphone, 'string');

    await waitUntil(
      () =>
        bridge.calls.some((c) => c.method === 'surface.bind_hotkeys') &&
        bridge.calls.some((c) => c.method === 'surface.set_tray_status'),
      { label: 'V1 binds hotkeys and tray status', timeoutMs: 5000 },
    );
    const v1HotkeyCall = bridge.calls.find((c) => c.method === 'surface.bind_hotkeys');
    assert.ok(v1HotkeyCall?.scope?.generation >= 1);
    const genV1 = v1HotkeyCall.scope.generation;
    assert.equal(v1HotkeyCall.scope.plugin_id, PLUGIN_ID);

    // Open an isolated browser session on V1, then start a hand-approved browser
    // click that suspends on an open Approval Window under generation V1.
    const opened = await desktopHost.json('POST', `${API_BASE}/command`, {
      json: { text: '/browser open https://example.com' },
    });
    assert.equal(opened.handled_locally, true);
    assert.equal(opened.status, 'completed');

    activeGate = bridge.armConsentGate();
    const v1PendingClick = desktopHost.request('POST', `${API_BASE}/command`, {
      json: { text: '/browser click Pay' },
      timeoutMs: 60000,
    });

    await waitUntil(
      () =>
        bridge.calls.some(
          (c) => c.method === 'consent.request' && c.scope?.generation === genV1,
        ),
      { label: 'V1 opens Approval Window (consent.request)', timeoutMs: 10000 },
    );

    // Upgrade live to signed V2 (0.1.1) while V1's Approval Window is open!
    await publishSigned(pkgV2);

    // V2 claims singletons under a strictly newer generation while V1 stays draining.
    await waitUntil(
      () =>
        bridge.calls.some(
          (c) => c.method === 'surface.bind_hotkeys' && (c.scope?.generation ?? 0) > genV1,
        ) &&
        bridge.calls.some(
          (c) => c.method === 'surface.set_tray_status' && (c.scope?.generation ?? 0) > genV1,
        ),
      { label: 'V2 claims hotkeys and tray status upon publication', timeoutMs: 5000 },
    );
    const v2HotkeyCall = bridge.calls.findLast((c) => c.method === 'surface.bind_hotkeys');
    const genV2 = v2HotkeyCall.scope.generation;
    assert.ok(genV2 > genV1, `expected V2 generation (${genV2}) > V1 (${genV1})`);

    const v2TrayCall = bridge.calls.findLast((c) => c.method === 'surface.set_tray_status');
    assert.equal(v2TrayCall.scope.generation, genV2);

    // V1's generation MUST NOT have been released or cancelled before its Approval Window resolves.
    assert.equal(
      bridge.calls.some(
        (c) => c.method === 'lease.release_generation' && c.params?.generation === genV1,
      ),
      false,
      'V1 generation must stay alive while its Approval Window is draining',
    );
    assert.equal(
      bridge.calls.some((c) => c.method === 'consent.cancel'),
      false,
      'parallel V1->V2 cutover must not cancel V1 open Approval Window',
    );

    // Installed version is now 0.1.1 and live endpoints serve V2 cleanly.
    const pluginsAfterV2 = (await desktopHost.json('GET', '/api/v1/plugins')).plugins;
    const openskyV2 = pluginsAfterV2.find((p) => p.id === PLUGIN_ID);
    assert.equal(openskyV2?.version, '0.1.1');
    assert.equal(openskyV2?.state, 'active');
    assert.equal((await desktopHost.json('GET', `${API_BASE}/status`)).mounted, true);

    // Resolve V1's open Approval Window -> V1 commits under G1 and drains cleanly!
    const gateToResolve = activeGate;
    activeGate = null;
    gateToResolve.resolve({ approved: true });

    const v1ClickResp = await v1PendingClick;
    assert.equal(
      v1ClickResp.status,
      200,
      `V1 draining command should complete, got ${v1ClickResp.status}: ${v1ClickResp.text}`,
    );
    assert.equal(v1ClickResp.json?.status, 'completed');

    const v1Commit = bridge.calls.find(
      (c) => c.method === 'browser.commit' && c.scope?.generation === genV1,
    );
    assert.ok(v1Commit, 'expected V1 browser.commit executed under original V1 generation');

    // Once V1 finishes draining, Host releases V1's generation cleanly.
    await waitUntil(
      () =>
        bridge.calls.some(
          (c) =>
            c.method === 'lease.release_generation' &&
            c.params?.plugin_id === PLUGIN_ID &&
            c.params?.generation === genV1,
        ),
      { label: 'V1 generation released after drain', timeoutMs: 5000 },
    );

    // Clean rollback from V2 -> V1 preserves process liveness and hands off singletons.
    const rel = await desktopHost.json('GET', `${CONTROL_BASE}/release`);
    const rbJob = await desktopHost.json('POST', `${CONTROL_BASE}/rollback/${rel.revision}`, {
      json: {},
    });
    const rbDone = await desktopHost.pollPluginTask(rbJob.id);
    assert.equal(rbDone.status, 'done', rbDone.error || JSON.stringify(rbDone));
    assert.equal(rbDone.needs_restart, false);
    assert.equal(desktopHost.child.pid, hostPid);
    const pluginsAfterRb = (await desktopHost.json('GET', '/api/v1/plugins')).plugins;
    assert.equal(
      pluginsAfterRb.find((p) => p.id === PLUGIN_ID)?.version,
      '0.1.0',
    );
    await waitUntil(
      () =>
        bridge.calls.some(
          (c) => c.method === 'surface.bind_hotkeys' && (c.scope?.generation ?? 0) > genV2,
        ) &&
        bridge.calls.some(
          (c) => c.method === 'surface.set_tray_status' && (c.scope?.generation ?? 0) > genV2,
        ),
      { label: 'rolled-back V1 re-claims hotkeys and tray under G3 > G2', timeoutMs: 5000 },
    );
    const v3HotkeyCall = bridge.calls.findLast((c) => c.method === 'surface.bind_hotkeys');
    const genV3 = v3HotkeyCall.scope.generation;
    assert.ok(genV3 > genV2, `expected rollback generation (${genV3}) > V2 (${genV2})`);
    const v3TrayCall = bridge.calls.findLast((c) => c.method === 'surface.set_tray_status');
    assert.equal(v3TrayCall.scope.generation, genV3);

    // Explicit disable MUST send lease.revoke_plugin and tear down routes immediately.
    const toggleRes = await desktopHost.json('POST', `${CONTROL_BASE}/toggle`, {
      json: { enabled: false, cascade: false },
    });
    assert.equal(toggleRes.enabled, false);
    await waitUntil(
      () =>
        bridge.calls.some(
          (c) => c.method === 'lease.revoke_plugin' && c.params?.plugin_id === PLUGIN_ID,
        ),
      { label: 'disable triggers lease.revoke_plugin on bridge', timeoutMs: 5000 },
    );
    const disabledStatus = await desktopHost.request('GET', `${API_BASE}/status`);
    assert.equal(disabledStatus.status, 503);
    assert.equal(desktopHost.child.pid, hostPid);
  },
);
