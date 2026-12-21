import test from 'node:test';
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const recovery = require('../dist/hostRecovery.js');
const hostProcess = require('../dist/hostProcess.js');

function makeTempDir(prefix) {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

function writeExecutableScript(dir, name, jsSource) {
  const scriptPath = path.join(dir, name);
  fs.writeFileSync(scriptPath, `#!/usr/bin/env node\n${jsSource}`, { mode: 0o755 });
  return scriptPath;
}

test('buildDesktopHostArgs enforces single-mode local desktop host args (Decision #3)', () => {
  const args = hostProcess.buildDesktopHostArgs({
    dataDir: '/tmp/data',
    workspace: '/tmp/ws',
    webDist: '/tmp/web-dist',
    disableExternalPlugins: true,
  });
  assert.deepEqual(args, [
    '--profile',
    'desktop',
    '--bind',
    '127.0.0.1:0',
    '--data-dir',
    '/tmp/data',
    '--workspace',
    '/tmp/ws',
    '--web-dist',
    '/tmp/web-dist',
    '--disable-external-plugins',
  ]);
  assert.ok(!args.includes('cloud'));

  const minimal = hostProcess.buildDesktopHostArgs({
    dataDir: '/tmp/data',
    workspace: '/tmp/ws',
    webDist: null,
    disableExternalPlugins: false,
  });
  assert.ok(!minimal.includes('--web-dist'));
  assert.ok(!minimal.includes('--disable-external-plugins'));
});

test('DesktopHostProcessManager pipes stdin, passes env secrets, captures redacted stderr, and stops cleanly', async (t) => {
  const dir = makeTempDir('agistack-hostproc-');
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

  const markerPath = path.join(dir, 'stdin-eof.txt');
  const envOutPath = path.join(dir, 'env-seen.json');
  const mockHost = writeExecutableScript(
    dir,
    'mock-host.js',
    `
const fs = require('node:fs');
fs.writeFileSync(${JSON.stringify(envOutPath)}, JSON.stringify({
  ipc: process.env.AGISTACK_IPC_SECRET || '',
  ppid: process.env.AGISTACK_PARENT_PID || '',
  stdinIsTTY: Boolean(process.stdin.isTTY),
}));
process.stderr.write('boot diag secret=' + process.env.AGISTACK_IPC_SECRET + ' Bearer tok_1234567890 as_dev_xyz987 sk-secret1234567890\\n');
process.stdout.write(JSON.stringify({ ready: true, profile: 'desktop', port: 43210, url: 'http://127.0.0.1:43210', safe_mode: false }) + '\\n');
process.stdin.resume();
process.stdin.on('end', () => {
  fs.writeFileSync(${JSON.stringify(markerPath)}, 'EOF');
  process.exit(0);
});
process.on('SIGTERM', () => {
  setTimeout(() => process.exit(0), 20);
});
`,
  );

  const logBuffer = new recovery.BoundedLogBuffer(50);
  const unexpected = [];
  const mgr = new hostProcess.DesktopHostProcessManager({
    logBuffer,
    isAppQuitting: () => false,
    onUnexpectedExit: (info) => unexpected.push(info),
  });

  const ipcSecret = 'ipc_secret_hex_0123456789abcdef';
  const handshake = await mgr.spawn(ipcSecret, {
    disableExternalPlugins: false,
    baseEnv: { ...process.env },
    dataDir: dir,
    workspace: dir,
    readyTimeoutMs: 5_000,
    hostBin: mockHost,
    webDist: null,
  });

  assert.equal(handshake.ready, true);
  assert.equal(handshake.port, 43210);
  assert.equal(mgr.isAlive(), true);

  const envSeen = JSON.parse(fs.readFileSync(envOutPath, 'utf8'));
  assert.equal(envSeen.ipc, ipcSecret);
  assert.equal(envSeen.ppid, String(process.pid));
  assert.equal(envSeen.stdinIsTTY, false);

  await new Promise((r) => setTimeout(r, 50));
  const logs = logBuffer.snapshot().join('\n');
  assert.ok(logs.includes('[stderr] boot diag'), `expected stderr capture, got: ${logs}`);
  assert.ok(!logs.includes(ipcSecret));
  assert.ok(!logs.includes('tok_1234567890'));
  assert.ok(!logs.includes('as_dev_xyz987'));
  assert.ok(!logs.includes('sk-secret1234567890'));

  await mgr.stop(2_000);
  assert.equal(mgr.isAlive(), false);
  assert.equal(unexpected.length, 0);
  assert.equal(fs.readFileSync(markerPath, 'utf8'), 'EOF');
});

test('DesktopHostProcessManager escalates SIGKILL when child ignores SIGTERM and reports unexpected crashes with redacted stderr', async (t) => {
  const dir = makeTempDir('agistack-hostproc-kill-');
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

  const stubbornHost = writeExecutableScript(
    dir,
    'stubborn-host.js',
    `
process.on('SIGTERM', () => {});
process.stdin.resume();
process.stdout.write(JSON.stringify({ ready: true, profile: 'desktop', port: 43211, url: 'http://127.0.0.1:43211' }) + '\\n');
setInterval(() => {}, 1000);
`,
  );

  const logBuffer = new recovery.BoundedLogBuffer(50);
  const mgr = new hostProcess.DesktopHostProcessManager({
    logBuffer,
    isAppQuitting: () => false,
    onUnexpectedExit: () => {},
  });

  await mgr.spawn('secret_stubborn_1', {
    disableExternalPlugins: false,
    baseEnv: { ...process.env },
    dataDir: dir,
    workspace: dir,
    readyTimeoutMs: 5_000,
    hostBin: stubbornHost,
    webDist: null,
  });
  await mgr.stop(150);
  assert.equal(mgr.isAlive(), false);

  // Now verify unexpected exit invokes callback with redacted stderr logs.
  const crashHost = writeExecutableScript(
    dir,
    'crash-host.js',
    `
process.stdout.write(JSON.stringify({ ready: true, profile: 'desktop', port: 43212, url: 'http://127.0.0.1:43212' }) + '\\n');
setTimeout(() => {
  process.stderr.write('fatal crash with ' + process.env.AGISTACK_IPC_SECRET + '\\n');
  process.exit(42);
}, 40);
`,
  );
  const crashLogs = new recovery.BoundedLogBuffer(50);
  const crashPromise = new Promise((resolve) => {
    const crashMgr = new hostProcess.DesktopHostProcessManager({
      logBuffer: crashLogs,
      isAppQuitting: () => false,
      onUnexpectedExit: (info) => resolve(info),
    });
    void crashMgr.spawn('crash_ipc_secret_999', {
      disableExternalPlugins: true,
      baseEnv: { ...process.env },
      dataDir: dir,
      workspace: dir,
      readyTimeoutMs: 5_000,
      hostBin: crashHost,
      webDist: null,
    });
  });

  const info = await crashPromise;
  assert.equal(info.exitCode, 42);
  assert.equal(info.safeMode, true);
  const joined = info.recentLogs.join('\n');
  assert.ok(joined.includes('[stderr] fatal crash'));
  assert.ok(!joined.includes('crash_ipc_secret_999'));
});

test('installProcessSignalHandlers deduplicates signals and exits with 130 on SIGINT / 143 on SIGTERM', async () => {
  const proc1 = new EventEmitter();
  let cleanupCalls = 0;
  const exitCodes = [];
  const detach1 = hostProcess.installProcessSignalHandlers(
    async () => {
      cleanupCalls += 1;
      await new Promise((r) => setTimeout(r, 10));
    },
    (code) => exitCodes.push(code),
    proc1,
  );
  proc1.emit('SIGINT');
  proc1.emit('SIGTERM');
  await new Promise((r) => setTimeout(r, 30));
  detach1();
  assert.equal(cleanupCalls, 1);
  assert.deepEqual(exitCodes, [130]);

  const proc2 = new EventEmitter();
  const exitCodes2 = [];
  const detach2 = hostProcess.installProcessSignalHandlers(
    async () => {},
    (code) => exitCodes2.push(code),
    proc2,
  );
  proc2.emit('SIGTERM');
  await new Promise((r) => setTimeout(r, 20));
  detach2();
  assert.deepEqual(exitCodes2, [143]);
});
