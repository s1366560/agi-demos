import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const recovery = require('../dist/hostRecovery.js');

function makeTempDir(prefix) {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

test('BoundedLogBuffer enforces line cap, reassembles split chunks, and redacts secrets before storing', () => {
  const buf = new recovery.BoundedLogBuffer(5);
  const ipcSecret = 'deadbeefcafebabe0123456789abcdef';

  buf.pushChunk('stdout', 'part1-', [ipcSecret]);
  buf.pushChunk('stdout', `part2 secret=${ipcSecret}\n`, [ipcSecret]);
  buf.pushChunk(
    'stderr',
    'Authorization: Bearer tok_super_secret\nX-AgiStack-IPC-Secret: raw_header_secret\nkey=as_sk_abc123XYZ\n',
    [ipcSecret],
  );
  buf.pushChunk('stdout', 'line4\nline5\nline6-pending', [ipcSecret]);
  buf.flushPending([ipcSecret]);

  const snap = buf.snapshot();
  assert.equal(snap.length, 5);
  const joined = snap.join('\n');
  assert.ok(!joined.includes(ipcSecret), 'ipcSecret must be redacted');
  assert.ok(!joined.includes('tok_super_secret'), 'Bearer token must be redacted');
  assert.ok(!joined.includes('raw_header_secret'), 'IPC header must be redacted');
  assert.ok(!joined.includes('as_sk_abc123XYZ'), 'API key must be redacted');
  assert.ok(snap[snap.length - 1].includes('line6-pending'));
});

test('writeHostCrashReport creates 0o600 redacted crash reports and prunes beyond retention limit', async (t) => {
  const dataDir = makeTempDir('agistack-crash-');
  t.after(() => fs.rmSync(dataDir, { recursive: true, force: true }));

  const crashDir = path.join(dataDir, 'crash-reports');
  fs.mkdirSync(crashDir, { recursive: true });
  fs.writeFileSync(path.join(crashDir, 'keep-me.txt'), 'unrelated file');

  const secret = 'ipc-secret-token-999999';
  let lastPath = null;
  for (let i = 0; i < 13; i += 1) {
    const ts = new Date(Date.UTC(2026, 0, 1, 0, 0, i));
    lastPath = await recovery.writeHostCrashReport(
      dataDir,
      {
        phase: 'runtime',
        safeMode: false,
        errorMessage: `crash #${i} with ${secret}`,
        exitCode: 1,
        recentLogs: [`[stderr] Authorization: Bearer secret_jwt_${i} ${secret}`],
        secretsToRedact: [secret],
        appVersion: '0.2.0',
      },
      ts,
    );
    assert.ok(lastPath);
  }

  const content = fs.readFileSync(lastPath, 'utf8');
  assert.ok(!content.includes(secret), 'crash report must never contain raw ipcSecret');
  assert.ok(!content.includes('secret_jwt_'), 'crash report must never contain raw Bearer token');
  assert.ok(content.includes('[REDACTED]'));

  if (process.platform !== 'win32') {
    const mode = fs.statSync(lastPath).mode & 0o777;
    assert.equal(mode, 0o600);
  }

  const entries = fs.readdirSync(crashDir);
  const crashLogs = entries.filter((name) => /^crash-.*\.log$/.test(name));
  assert.equal(crashLogs.length, recovery.CRASH_REPORTS_RETAINED);
  assert.ok(entries.includes('keep-me.txt'), 'unrelated files must not be pruned');
});

test('HostRecoveryController handles Retry, Safe Mode, Export Logs loop, failure resilience, Quit, and deduplication', async (t) => {
  const dataDir = makeTempDir('agistack-ctrl-');
  t.after(() => fs.rmSync(dataDir, { recursive: true, force: true }));

  const baseCtx = {
    phase: 'runtime',
    safeMode: false,
    errorMessage: 'host crashed',
    exitCode: 137,
    signal: null,
    recentLogs: ['[stderr] panic in external plugin'],
    appVersion: '0.2.0',
  };

  // 1. Export Logs -> Retry (fails once with fresh retry logs) -> Export Logs -> Restart in Safe Mode (succeeds)
  const responses = [
    recovery.RECOVERY_BUTTON_INDEX.EXPORT_LOGS,
    recovery.RECOVERY_BUTTON_INDEX.RETRY,
    recovery.RECOVERY_BUTTON_INDEX.EXPORT_LOGS,
    recovery.RECOVERY_BUTTON_INDEX.SAFE_MODE,
  ];
  const calls = { revealed: [], restarts: [], stops: 0, quits: [] };
  let restartAttempt = 0;
  let liveLogs = [...baseCtx.recentLogs];

  const ctrl = new recovery.HostRecoveryController({
    dataDir,
    showMessageBox: async () => ({ response: responses.shift(), checkboxChecked: false }),
    revealPath: (p) => {
      calls.revealed.push(p);
    },
    stopHost: async () => {
      calls.stops += 1;
    },
    restartHost: async (opts) => {
      calls.restarts.push(opts);
      restartAttempt += 1;
      if (restartAttempt === 1) {
        liveLogs = ['[stderr] fresh retry failure log line'];
        throw new Error('normal retry still crashed');
      }
    },
    quitApp: (code) => {
      calls.quits.push(code);
    },
    getRecentLogs: () => liveLogs,
  });

  const action = await ctrl.handleFailure(baseCtx);
  assert.equal(action, 'safe-mode');
  assert.equal(ctrl.isActive, false);
  assert.equal(calls.revealed.length, 2);
  assert.ok(fs.existsSync(calls.revealed[0]));
  assert.ok(fs.existsSync(calls.revealed[1]));
  const retryCrashReport = fs.readFileSync(calls.revealed[1], 'utf8');
  assert.ok(
    retryCrashReport.includes('fresh retry failure log line'),
    'regenerated crash report after failed retry must include fresh retry-failure logs',
  );
  assert.ok(
    !retryCrashReport.includes('panic in external plugin'),
    'regenerated crash report must refresh logs instead of retaining stale initial crash snapshot',
  );
  assert.deepEqual(calls.restarts, [
    { disableExternalPlugins: false },
    { disableExternalPlugins: true },
  ]);
  assert.equal(calls.stops, 2);
  assert.deepEqual(calls.quits, []);

  // 2. Retry succeeds immediately
  const retryCalls = [];
  const retryCtrl = new recovery.HostRecoveryController({
    dataDir,
    showMessageBox: async () => ({ response: recovery.RECOVERY_BUTTON_INDEX.RETRY, checkboxChecked: false }),
    revealPath: () => {},
    stopHost: async () => {},
    restartHost: async (opts) => retryCalls.push(opts),
    quitApp: () => {},
  });
  assert.equal(await retryCtrl.handleFailure(baseCtx), 'retry');
  assert.deepEqual(retryCalls, [{ disableExternalPlugins: false }]);

  // 3. Quit exits cleanly with phase-appropriate exit code
  const quitCodes = [];
  const quitCtrl = new recovery.HostRecoveryController({
    dataDir,
    showMessageBox: async () => ({ response: recovery.RECOVERY_BUTTON_INDEX.QUIT, checkboxChecked: false }),
    revealPath: () => {},
    stopHost: async () => {},
    restartHost: async () => {},
    quitApp: (code) => quitCodes.push(code),
  });
  assert.equal(await quitCtrl.handleFailure({ ...baseCtx, phase: 'startup' }), 'quit');
  assert.deepEqual(quitCodes, [1]);

  // 4. Deduplication ignores overlapping failure triggers while dialog is open
  let releaseDialog;
  let dialogCount = 0;
  const dedupCtrl = new recovery.HostRecoveryController({
    dataDir,
    showMessageBox: async () => {
      dialogCount += 1;
      await new Promise((r) => {
        releaseDialog = r;
      });
      return { response: recovery.RECOVERY_BUTTON_INDEX.RETRY, checkboxChecked: false };
    },
    revealPath: () => {},
    stopHost: async () => {},
    restartHost: async () => {},
    quitApp: () => {},
  });

  const firstPromise = dedupCtrl.handleFailure(baseCtx);
  // Wait a microtask tick for showMessageBox to start
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(dedupCtrl.isActive, true);
  assert.equal(await dedupCtrl.handleFailure(baseCtx), 'ignored');
  releaseDialog();
  assert.equal(await firstPromise, 'retry');
  assert.equal(dialogCount, 1);
  assert.equal(dedupCtrl.isActive, false);
});
