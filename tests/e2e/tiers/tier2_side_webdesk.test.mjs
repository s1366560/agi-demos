import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import fsp from 'node:fs/promises';
import path from 'node:path';
import test from 'node:test';
import {
  REPO_ROOT,
  allocateFreePort,
  assertBinaryExists,
  createEphemeralDirs,
  terminateChildProcess,
} from '../lib/env.mjs';
import { startHost } from '../lib/host_process.mjs';
import {
  McpStdioClient,
  startMockBrowserBridgeServer,
} from '../lib/mcp_stdio.mjs';
import { registerCleanup } from '../lib/scenario_helpers.mjs';
import {
  auditClippyExemptions,
  auditDesktopElectron,
  auditDocsAndSymlinks,
  auditKeychainDependencies,
  runArchConstraintsGuard,
} from '../lib/static_audit.mjs';

test('T2-SIDE-01: agistack-execd rejects workspace path traversal and symlink escape with isError: true', async (t) => {
  const binPath = assertBinaryExists('execd');
  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-execd-esc-');
  cleanup.add(() => dirs.cleanup());

  const outsideSecret = path.join(dirs.rootDir, 'outside-secret.txt');
  await fsp.writeFile(outsideSecret, 'TOP_SECRET_OUTSIDE', 'utf8');
  await fsp.symlink(outsideSecret, path.join(dirs.workspaceDir, 'escape-link.txt'));

  const client = new McpStdioClient({
    command: binPath,
    args: ['--workspace', dirs.workspaceDir],
  });
  cleanup.add(() => client.close());
  await client.initialize();

  const travRes = await client.callTool('read', { path: '../outside-secret.txt' });
  assert.equal(travRes.result.isError, true, 'Path traversal must return isError: true');

  const symRes = await client.callTool('read', { path: 'escape-link.txt' });
  assert.equal(symRes.result.isError, true, 'Symlink escape must return isError: true');
  assert.equal(
    symRes.result.content[0].text.includes('TOP_SECRET_OUTSIDE'),
    false,
    'Symlink escape leaked outside file contents',
  );
});

test('T2-SIDE-02: agistack-cua-mcp rejects forbidden target Keychain Access with cua_target_forbidden', async (t) => {
  const binPath = assertBinaryExists('cua-mcp');
  const client = new McpStdioClient({ command: binPath, args: [] });
  t.after(() => client.close());
  await client.initialize();

  const res = await client.callTool('computer_get_app_state', { app: 'Keychain Access' });
  assert.equal(res.result.isError, true);
  const text = res.result.content[0].text;
  assert.match(text, /cua_target_forbidden/i);
  assert.equal(
    text.includes('cua_session_required'),
    false,
    'CuaCallContext must be initialized (must not fail with cua_session_required)',
  );
});

test('T2-SIDE-03: agistack-browser-mcp exits non-zero cleanly when pointed at a closed loopback bridge URL', async (t) => {
  const binPath = assertBinaryExists('browser-mcp');
  const closedPort = await allocateFreePort();
  const child = spawn(
    binPath,
    ['--bridge-url', `ws://127.0.0.1:${closedPort}/api/v1/browser-bridge/ws`],
    { stdio: ['pipe', 'pipe', 'pipe'] },
  );
  t.after(() => terminateChildProcess(child));

  const exit = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      reject(new Error('agistack-browser-mcp hung instead of exiting cleanly on closed bridge'));
    }, 5000);
    timer.unref?.();
    child.once('exit', (code, signal) => {
      clearTimeout(timer);
      resolve({ exitCode: code, signal });
    });
  });

  assert.equal(exit.signal, null, `Expected clean exit without signal, got signal=${exit.signal}`);
  assert.equal(typeof exit.exitCode, 'number');
  assert.notEqual(exit.exitCode, 0, 'Expected non-zero exit when bridge WS is unreachable');
});

test('T2-SIDE-04: All three sidecars return -32601 on unknown methods and ignore blank/malformed lines', async (t) => {
  const execdBin = assertBinaryExists('execd');
  const browserBin = assertBinaryExists('browser-mcp');
  const cuaBin = assertBinaryExists('cua-mcp');

  const cleanup = registerCleanup(t);
  const dirs = await createEphemeralDirs('agistack-side-proto-');
  cleanup.add(() => dirs.cleanup());

  const bridge = await startMockBrowserBridgeServer({ expectedToken: 'proto-tok' });
  cleanup.add(() => bridge.close());

  const specs = [
    {
      name: 'agistack-execd',
      client: new McpStdioClient({ command: execdBin, args: ['--workspace', dirs.workspaceDir] }),
    },
    {
      name: 'agistack-browser-mcp',
      client: new McpStdioClient({
        command: browserBin,
        args: ['--bridge-url', bridge.wsUrl],
        env: { AGISTACK_BROWSER_BRIDGE_TOKEN: 'proto-tok' },
      }),
    },
    {
      name: 'agistack-cua-mcp',
      client: new McpStdioClient({ command: cuaBin, args: [] }),
    },
  ];

  for (const { name, client } of specs) {
    cleanup.add(() => client.close());
    await client.initialize();

    client.sendRawLine('');
    client.sendRawLine('   ');
    client.sendRawLine('{malformed-json-line');

    const unknownRes = await client.request('nonexistent/method', {});
    assert.equal(unknownRes.error?.code, -32601, `${name}: expected -32601 on nonexistent/method`);

    const pingRes = await client.request('ping', {});
    assert.equal(pingRes.error?.code, -32601, `${name}: expected -32601 on ping`);

    // Verify server remained healthy after malformed lines and unknown methods.
    const toolsRes = await client.listTools();
    assert.ok(Array.isArray(toolsRes.result?.tools) && toolsRes.result.tools.length > 0);
  }
});

test('T2-SIDE-05: POST /api/v1/p/agistack.mcp/execd/mount rejects shell metacharacters and leading dashes with 400', async (t) => {
  const cleanup = registerCleanup(t);
  const host = await startHost({ profile: 'desktop' });
  cleanup.add(() => host.stop());

  const invalidPayloads = [
    {
      name: 'bad;rm -rf /',
      mode: 'local',
      workspace_root: host.workspaceDir,
      binary_path: '/bin/echo',
    },
    {
      name: '-leading-dash',
      mode: 'local',
      workspace_root: host.workspaceDir,
      binary_path: '/bin/echo',
    },
    {
      name: 'okname',
      mode: 'local',
      workspace_root: `${host.workspaceDir};$(id)`,
      binary_path: '/bin/echo',
    },
    {
      name: 'okname2',
      mode: 'local',
      workspace_root: host.workspaceDir,
      binary_path: '-bad-binary',
    },
  ];

  for (const payload of invalidPayloads) {
    const res = await host.request('POST', '/api/v1/p/agistack.mcp/execd/mount', {
      json: payload,
    });
    assert.equal(
      res.status,
      400,
      `Expected 400 rejecting unsafe execd/mount payload ${JSON.stringify(payload)}, got ${res.status}`,
    );
  }
});

test('T2-WEBDESK-01: Zero OS keychain dependencies across workspace Cargo.toml, Cargo.lock, and package.json', () => {
  const report = auditKeychainDependencies(REPO_ROOT);
  assert.ok(report.checkedCargoTomls >= 10);
  assert.deepEqual(
    report.findings,
    [],
    `Forbidden OS keychain dependency detected: ${JSON.stringify(report.findings, null, 2)}`,
  );
});

test('T2-WEBDESK-02: apps/desktop/electron/preload.ts never exposes IPC secret or raw ipcRenderer', () => {
  const report = auditDesktopElectron(REPO_ROOT);
  assert.ok(report.preloadSource.length > 0, 'Missing apps/desktop/electron/preload.ts');
  assert.equal(report.preloadStripped.includes('AGISTACK_IPC_SECRET'), false);
  assert.equal(report.preloadStripped.includes('X-AgiStack-IPC-Secret'), false);
  assert.equal(
    report.preloadExposesRawIpcRenderer,
    false,
    'preload.ts must never expose raw ipcRenderer to renderer',
  );
});

test('T2-WEBDESK-03: Electron open-in-app and reveal-path enforce realpathSync, workspace allowlist, POSIX +x check, and extension denylist', () => {
  const report = auditDesktopElectron(REPO_ROOT);
  assert.equal(report.hasOpenInAppHandler, true, 'Missing desktop:open-in-app handler');
  assert.equal(report.hasRevealPathHandler, true, 'Missing desktop:reveal-path handler');
  for (const [channel, ctx] of [
    ['desktop:open-in-app', report.openInAppContext],
    ['desktop:reveal-path', report.revealPathContext],
  ]) {
    assert.match(ctx, /\brealpathSync\b/, `${channel} must canonicalize paths via realpathSync`);
    assert.match(
      ctx,
      /allowedWorkspace|workspaceRoot/i,
      `${channel} must enforce workspace-root allowlist`,
    );
  }
  assert.match(report.openInAppContext, /0o111/, 'desktop:open-in-app must check POSIX +x bit 0o111');
  assert.match(report.openInAppContext, /\.sh['"]/, 'desktop:open-in-app must block script extensions');
});

test('T2-WEBDESK-04: Every Electron ipcMain.handle enforces assertTrustedSender plus Safe Mode recovery and loginShellEnv', () => {
  const report = auditDesktopElectron(REPO_ROOT);
  assert.ok(report.ipcHandlerCount >= 6, `Expected >= 6 ipcMain.handle handlers, found ${report.ipcHandlerCount}`);
  assert.deepEqual(
    report.handlersWithoutTrustedSender,
    [],
    `IPC handlers missing assertTrustedSender: ${report.handlersWithoutTrustedSender.join(', ')}`,
  );
  assert.match(report.combinedStripped, /--disable-external-plugins/);
  assert.ok(
    report.tsFiles.some((f) => f.endsWith('loginShellEnv.ts')),
    'Missing apps/desktop/electron/loginShellEnv.ts',
  );
  assert.ok(
    report.tsFiles.some((f) => f.endsWith('hostRecovery.ts')),
    'Missing apps/desktop/electron/hostRecovery.ts',
  );
});

test('T2-WEBDESK-05: Documentation drift negative guard rejects forbidden legacy strings in PRODUCT.md and AGENTS.md', () => {
  const docs = auditDocsAndSymlinks(REPO_ROOT);
  assert.deepEqual(
    docs.productForbidden,
    [],
    `PRODUCT.md still contains forbidden legacy terms: ${docs.productForbidden.join(', ')}`,
  );
  assert.deepEqual(
    docs.agentsForbidden,
    [],
    `AGENTS.md still contains inaccurate terms: ${docs.agentsForbidden.join(', ')}`,
  );
});

test('T2-WEBDESK-06: Zero Clippy await_holding_lock exemptions and scripts/check-arch-constraints.mjs passes cleanly', () => {
  const clippy = auditClippyExemptions(REPO_ROOT);
  assert.ok(clippy.checkedFiles > 10);
  assert.deepEqual(
    clippy.violations,
    [],
    `Forbidden Clippy exemptions found: ${JSON.stringify(clippy.violations, null, 2)}`,
  );

  const guard = runArchConstraintsGuard(REPO_ROOT);
  assert.equal(guard.exists, true);
  assert.equal(
    guard.exitCode,
    0,
    `Architectural constraints guard failed: ${guard.stdout}\n${guard.stderr}`,
  );
});
