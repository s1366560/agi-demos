import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const shellEnv = require('../dist/loginShellEnv.js');

test('parseLoginShellOutput extracts NUL-delimited variables amidst noisy rc output', () => {
  const d = shellEnv.LOGIN_SHELL_ENV_DELIMITER;
  const raw = `Welcome banner!\n\0${d}\0PATH=/opt/homebrew/bin:/usr/bin\0FOO=bar=baz\0EMPTY=\0${d}\0trailing noise`;
  const parsed = shellEnv.parseLoginShellOutput(raw);
  assert.deepEqual(parsed, {
    PATH: '/opt/homebrew/bin:/usr/bin',
    FOO: 'bar=baz',
    EMPTY: '',
  });

  // Missing start or end delimiter returns undefined
  assert.equal(shellEnv.parseLoginShellOutput('no markers here'), undefined);
  assert.equal(shellEnv.parseLoginShellOutput(`\0${d}\0PATH=/usr/bin`), undefined);
});

test('mergeLoginShellEnvironment filters session keys and preserves AGISTACK_* / ELECTRON_* without mutating inputs', () => {
  const base = Object.freeze({
    PATH: '/usr/bin',
    AGISTACK_IPC_SECRET: 'super-secret-ipc',
    AGISTACK_DATA_DIR: '/srv/data',
    ELECTRON_RUN_AS_NODE: '1',
    KEEP_ME: 'original',
  });
  const shellVars = Object.freeze({
    PATH: '/opt/homebrew/bin:/usr/bin',
    CUSTOM_TOOL_HOME: '/Users/dev/.tools',
    PWD: '/tmp/elsewhere',
    OLDPWD: '/tmp',
    SHLVL: '3',
    _: '/usr/bin/env',
    DISABLE_AUTO_UPDATE: 'true',
    AGISTACK_IPC_SECRET: 'hijacked-by-rc',
    AGISTACK_DATA_DIR: '/tmp/evil',
    ELECTRON_RUN_AS_NODE: '0',
  });

  const merged = shellEnv.mergeLoginShellEnvironment(base, shellVars);
  assert.equal(merged.PATH, '/opt/homebrew/bin:/usr/bin');
  assert.equal(merged.CUSTOM_TOOL_HOME, '/Users/dev/.tools');
  assert.equal(merged.KEEP_ME, 'original');
  // Session keys stripped
  assert.equal(merged.PWD, undefined);
  assert.equal(merged.OLDPWD, undefined);
  assert.equal(merged.SHLVL, undefined);
  assert.equal(merged._, undefined);
  assert.equal(merged.DISABLE_AUTO_UPDATE, undefined);
  // Launcher-owned keys preserved intact
  assert.equal(merged.AGISTACK_IPC_SECRET, 'super-secret-ipc');
  assert.equal(merged.AGISTACK_DATA_DIR, '/srv/data');
  assert.equal(merged.ELECTRON_RUN_AS_NODE, '1');
});

test('readLoginShellEnvironment skips win32, hydrates via POSIX mock shell, and falls back gracefully on failures/timeouts/abort', async (t) => {
  const base = { PATH: '/usr/bin:/bin', AGISTACK_PROFILE: 'desktop' };

  // 1. Non-POSIX win32 returns base immediately
  const winRes = await shellEnv.readLoginShellEnvironment(base, { timeoutMs: 2000 }, { platform: 'win32' });
  assert.deepEqual(winRes.environment, base);
  assert.equal(winRes.hydratedFrom, null);
  assert.deepEqual(winRes.failures, []);

  // 2. Real executable mock shell script emitting NUL-delimited environment
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'agistack-shell-'));
  t.after(() => fs.rmSync(tmpDir, { recursive: true, force: true }));

  const mockShell = path.join(tmpDir, 'mock-shell.sh');
  fs.writeFileSync(
    mockShell,
    [
      '#!/bin/sh',
      `printf 'rc banner\\n\\0${shellEnv.LOGIN_SHELL_ENV_DELIMITER}\\0PATH=/custom/bin:/usr/bin\\0AGISTACK_PROFILE=hijacked\\0MY_SDK=/opt/sdk\\0${shellEnv.LOGIN_SHELL_ENV_DELIMITER}\\0'`,
      '',
    ].join('\n'),
    { mode: 0o755 },
  );
  fs.chmodSync(mockShell, 0o755);

  const okRes = await shellEnv.readLoginShellEnvironment(
    base,
    { timeoutMs: 3000 },
    { platform: 'linux', shells: ['/nonexistent/shell-xyz', mockShell], cwd: tmpDir },
  );
  assert.equal(okRes.hydratedFrom, mockShell);
  assert.equal(okRes.failures.length, 1);
  assert.equal(okRes.environment.PATH, '/custom/bin:/usr/bin');
  assert.equal(okRes.environment.MY_SDK, '/opt/sdk');
  assert.equal(okRes.environment.AGISTACK_PROFILE, 'desktop');

  // 3. Timeout fallback kills slow shell cleanly without rejecting
  const slowShell = path.join(tmpDir, 'slow-shell.sh');
  fs.writeFileSync(slowShell, '#!/bin/sh\nsleep 10\n', { mode: 0o755 });
  fs.chmodSync(slowShell, 0o755);

  const timeoutRes = await shellEnv.readLoginShellEnvironment(
    base,
    { timeoutMs: 120 },
    { platform: 'linux', shells: [slowShell], cwd: tmpDir },
  );
  assert.equal(timeoutRes.hydratedFrom, null);
  assert.deepEqual(timeoutRes.environment, base);
  assert.equal(timeoutRes.failures.length, 1);
  assert.match(timeoutRes.failures[0].reason, /timed out/i);

  // 4. Pre-aborted AbortSignal returns cleanly without spawning
  const ac = new AbortController();
  ac.abort();
  const abortRes = await shellEnv.readLoginShellEnvironment(
    base,
    { timeoutMs: 1000 },
    { platform: 'linux', shells: [mockShell], cwd: tmpDir, signal: ac.signal },
  );
  assert.equal(abortRes.hydratedFrom, null);
  assert.deepEqual(abortRes.environment, base);
  assert.equal(abortRes.failures.length, 1);
  assert.equal(abortRes.failures[0].reason, 'aborted');
});
