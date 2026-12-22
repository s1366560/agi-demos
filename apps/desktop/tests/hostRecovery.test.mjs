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

test('redactSecrets redacts as_dev_, bare Bearer, kv/JSON secrets, and URL credentials; BoundedLogBuffer caps line length', () => {
  const raw = [
    'device token as_dev_0123456789abcdef',
    'bare Bearer eyJhbGciOiJIUzI1NiJ9_secret',
    '{"api_key":"super_secret_val","password":"hunter2"}',
    'password=plain_pass token=tok_value_999',
    'postgres://admin:db_secret_pass@db.internal:5432/agistack',
  ].join(' | ');
  const redacted = recovery.redactSecrets(raw);
  assert.ok(!redacted.includes('as_dev_0123456789abcdef'));
  assert.ok(!redacted.includes('eyJhbGciOiJIUzI1NiJ9_secret'));
  assert.ok(!redacted.includes('super_secret_val'));
  assert.ok(!redacted.includes('hunter2'));
  assert.ok(!redacted.includes('plain_pass'));
  assert.ok(!redacted.includes('tok_value_999'));
  assert.ok(!redacted.includes('db_secret_pass'));
  assert.ok(redacted.includes('postgres://admin:[REDACTED]@db.internal:5432/agistack'));

  const buf = new recovery.BoundedLogBuffer(4);
  const giantSecret = 'secret_straddling_limit_987654321';
  const giantLine = `${'a'.repeat(recovery.MAX_LOG_LINE_CHARS - 10)}${giantSecret}${'b'.repeat(4000)}`;
  buf.pushChunk('stderr', giantLine, [giantSecret]);
  buf.flushPending([giantSecret]);

  const snap = buf.snapshot();
  assert.equal(snap.length, 1);
  assert.ok(snap[0].endsWith('...[truncated]'));
  assert.ok(snap[0].length <= recovery.MAX_LOG_LINE_CHARS + '...[truncated]'.length);
  assert.ok(!snap[0].includes(giantSecret));
});

test('BoundedLogBuffer redacts secrets straddling overflow and line-cap chunk boundaries without leaking partial tails', () => {
  // 1. Explicit extraSecrets straddling byte 4096 (MAX_LOG_LINE_CHARS * 2) across 2 un-newlined chunks.
  const buf1 = new recovery.BoundedLogBuffer(10);
  const ipcSecret = 'ipc_straddle_secret_0123456789abcdef9876543210';
  buf1.pushChunk(
    'stderr',
    `${'x'.repeat(recovery.MAX_LOG_LINE_CHARS * 2 - 6)}${ipcSecret.slice(0, 16)}`,
    [ipcSecret],
  );
  buf1.pushChunk('stderr', `${ipcSecret.slice(16)} trailing\nafter_overflow_ok\n`, [ipcSecret]);
  const snap1 = buf1.snapshot();
  assert.equal(snap1.length, 2);
  assert.ok(snap1[0].endsWith('...[truncated]'));
  assert.equal(snap1[1], '[stderr] after_overflow_ok');
  const joined1 = snap1.join('\n');
  assert.ok(!joined1.includes(ipcSecret));
  assert.ok(!joined1.includes(ipcSecret.slice(0, 16)));
  assert.ok(!joined1.includes(ipcSecret.slice(16)));

  // 2. Regex secrets (as_dev_, Bearer, DB URL) straddling byte 4096 with no trailing newline + flushPending().
  const buf2 = new recovery.BoundedLogBuffer(10);
  buf2.pushChunk(
    'stderr',
    `${'y'.repeat(recovery.MAX_LOG_LINE_CHARS * 2 - 4)}Authorization: Bearer jwt_straddle_head_`,
  );
  buf2.pushChunk(
    'stderr',
    'jwt_straddle_tail_9999 as_dev_straddle_tok_8888 postgres://u:db_straddle_pw@h:5432/db',
  );
  buf2.flushPending();
  const snap2 = buf2.snapshot();
  assert.equal(snap2.length, 1);
  const joined2 = snap2.join('\n');
  assert.ok(!joined2.includes('jwt_straddle_head_'));
  assert.ok(!joined2.includes('jwt_straddle_tail_9999'));
  assert.ok(!joined2.includes('as_dev_straddle_tok_8888'));
  assert.ok(!joined2.includes('db_straddle_pw'));

  // 3. Secret straddling MAX_LOG_LINE_CHARS (byte 2048) split across chunks, plus stream isolation.
  const buf3 = new recovery.BoundedLogBuffer(10);
  buf3.pushChunk('stderr', `${'a'.repeat(recovery.MAX_LOG_LINE_CHARS - 12)}as_dev_splitA_`);
  buf3.pushChunk('stderr', `splitB_998877${'b'.repeat(2500)}`);
  buf3.pushChunk('stdout', 'stdout_still_works\n');
  buf3.pushChunk('stderr', 'ignored_tail\nrecovered_line\n');
  const snap3 = buf3.snapshot();
  assert.equal(snap3.length, 3);
  assert.ok(snap3[0].endsWith('...[truncated]'));
  assert.equal(snap3[1], '[stdout] stdout_still_works');
  assert.equal(snap3[2], '[stderr] recovered_line');
  const joined3 = snap3.join('\n');
  assert.ok(!joined3.includes('splitA_'));
  assert.ok(!joined3.includes('splitB_998877'));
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
  const opened = Promise.withResolvers();
  const dialog = Promise.withResolvers();
  let dialogCount = 0;
  const dedupCtrl = new recovery.HostRecoveryController({
    dataDir,
    showMessageBox: async () => {
      dialogCount += 1;
      opened.resolve();
      await dialog.promise;
      return { response: recovery.RECOVERY_BUTTON_INDEX.RETRY, checkboxChecked: false };
    },
    revealPath: () => {},
    stopHost: async () => {},
    restartHost: async () => {},
    quitApp: () => {},
  });

  const firstPromise = dedupCtrl.handleFailure(baseCtx);
  // Writing the crash report may take longer than a timer tick under load.
  await opened.promise;
  assert.equal(dedupCtrl.isActive, true);
  assert.equal(await dedupCtrl.handleFailure(baseCtx), 'ignored');
  dialog.resolve();
  assert.equal(await firstPromise, 'retry');
  assert.equal(dialogCount, 1);
  assert.equal(dedupCtrl.isActive, false);
});
