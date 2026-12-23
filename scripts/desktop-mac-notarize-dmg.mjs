#!/usr/bin/env node
import { spawnSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const DEFAULT_PASSWORD_ENV = 'APPLE_CERT_PASSWORD';
const DEFAULT_STAPLE_ATTEMPTS = 5;
const DEFAULT_STAPLE_BACKOFF_MS = 15000;
const STAPLER_CLOUDKIT_EXIT_CODE = 65;

const ALLOWED_CLI_FLAGS = new Set([
  'dmg',
  'p12',
  'api-key',
  'api-key-id',
  'api-issuer',
  'p12-password-env',
]);

const REQUIRED_CLI_FLAGS = [
  'dmg',
  'p12',
  'api-key',
  'api-key-id',
  'api-issuer',
];

const DEV_ID_IDENTITY_RE = /^\s*\d+\)\s+([0-9a-fA-F]{40})\s+"Developer ID Application:[^"]*"\s*$/;

function assertNonEmptyTrimmed(value, label) {
  if (typeof value !== 'string' || !value.trim()) {
    throw new Error(`Missing or empty ${label}`);
  }
  return value.trim();
}

function assertNonEmptySecret(value, label) {
  if (typeof value !== 'string' || value.length === 0) {
    throw new Error(`Missing or empty ${label}`);
  }
  return value;
}

function assertRegularNonEmptyFile(filePath, label) {
  const clean = assertNonEmptyTrimmed(filePath, label);
  if (!fs.existsSync(clean)) {
    throw new Error(`Missing required ${label}: ${clean}`);
  }
  const st = fs.lstatSync(clean);
  if (st.isSymbolicLink() || !st.isFile() || st.size <= 0) {
    throw new Error(`${label} must be a non-empty regular file: ${clean}`);
  }
  return clean;
}

function defaultExec(cmd, args, options = {}) {
  const res = spawnSync(cmd, args, {
    encoding: 'utf8',
    maxBuffer: 16 * 1024 * 1024,
    shell: false,
    ...options,
  });
  return {
    status: typeof res.status === 'number' ? res.status : 1,
    stdout: typeof res.stdout === 'string' ? res.stdout : '',
    stderr: typeof res.stderr === 'string' ? res.stderr : '',
    error: res.error ? res.error.message : null,
  };
}

function defaultSleep(ms) {
  return ms > 0 ? new Promise((resolve) => setTimeout(resolve, ms)) : Promise.resolve();
}

function combineOutput(res) {
  return [res?.stdout, res?.stderr, res?.error]
    .filter((part) => typeof part === 'string' && part.trim())
    .join('\n')
    .trim();
}

function redactSecrets(text, secrets) {
  let out = typeof text === 'string' ? text : String(text ?? '');
  const ordered = secrets
    .filter((secret) => typeof secret === 'string' && secret.length > 0)
    .sort((a, b) => b.length - a.length);
  for (const secret of ordered) {
    out = out.split(secret).join('[REDACTED]');
  }
  return out;
}

export function parseKeychainList(stdout) {
  if (typeof stdout !== 'string' || !stdout.trim()) {
    return [];
  }
  const keychains = [];
  for (const rawLine of stdout.split(/\r?\n/)) {
    const trimmed = rawLine.trim();
    if (!trimmed) continue;
    const value =
      trimmed.startsWith('"') && trimmed.endsWith('"') && trimmed.length >= 2
        ? trimmed.slice(1, -1).replace(/\\(.)/g, '$1')
        : trimmed;
    if (value) keychains.push(value);
  }
  return keychains;
}

export function parseDeveloperIdIdentityHash(findIdentityOutput) {
  const raw = typeof findIdentityOutput === 'string' ? findIdentityOutput : '';
  const hashes = new Set();
  for (const line of raw.split(/\r?\n/)) {
    const match = DEV_ID_IDENTITY_RE.exec(line);
    if (match) {
      hashes.add(match[1].toUpperCase());
    }
  }
  const unique = [...hashes];
  if (unique.length !== 1) {
    const detail = unique.length > 1 ? `: ${unique.join(', ')}` : '';
    throw new Error(
      `Expected exactly 1 Developer ID Application identity in keychain, found ${unique.length}${detail}`,
    );
  }
  return unique[0];
}

export function parseNotarySubmitJson(rawOutput) {
  const trimmed = typeof rawOutput === 'string' ? rawOutput.trim() : '';
  if (!trimmed) {
    return { id: null, status: null };
  }
  let parsed = null;
  try {
    parsed = JSON.parse(trimmed);
  } catch {
    const firstBrace = trimmed.indexOf('{');
    const lastBrace = trimmed.lastIndexOf('}');
    if (firstBrace >= 0 && lastBrace > firstBrace) {
      try {
        parsed = JSON.parse(trimmed.slice(firstBrace, lastBrace + 1));
      } catch {
        parsed = null;
      }
    }
  }
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    return { id: null, status: null };
  }
  const id = typeof parsed.id === 'string' && parsed.id.trim() ? parsed.id.trim() : null;
  const status = typeof parsed.status === 'string' && parsed.status.trim() ? parsed.status.trim() : null;
  return { id, status };
}

async function execSafe(execFn, cmd, args) {
  try {
    const res = await execFn(cmd, args);
    return {
      status: typeof res?.status === 'number' ? res.status : 1,
      stdout: typeof res?.stdout === 'string' ? res.stdout : '',
      stderr: typeof res?.stderr === 'string' ? res.stderr : '',
      error: typeof res?.error === 'string' ? res.error : null,
    };
  } catch (err) {
    return {
      status: 1,
      stdout: '',
      stderr: '',
      error: err instanceof Error ? err.message : String(err),
    };
  }
}

export async function signNotarizeAndStapleDmg({
  dmgPath,
  p12Path,
  p12Password,
  apiKeyPath,
  apiKeyId,
  apiIssuer,
  tempDir = os.tmpdir(),
  stapleAttempts = DEFAULT_STAPLE_ATTEMPTS,
  stapleBackoffMs = DEFAULT_STAPLE_BACKOFF_MS,
  execFn = defaultExec,
  sleepFn = defaultSleep,
} = {}) {
  const cleanDmgPath = assertNonEmptyTrimmed(dmgPath, 'dmgPath');
  const cleanP12Path = assertNonEmptyTrimmed(p12Path, 'p12Path');
  const secretP12Password = assertNonEmptySecret(p12Password, 'p12Password');
  const cleanApiKeyPath = assertNonEmptyTrimmed(apiKeyPath, 'apiKeyPath');
  const cleanApiKeyId = assertNonEmptyTrimmed(apiKeyId, 'apiKeyId');
  const cleanApiIssuer = assertNonEmptyTrimmed(apiIssuer, 'apiIssuer');
  const baseTempDir = assertNonEmptyTrimmed(tempDir, 'tempDir');

  if (!Number.isInteger(stapleAttempts) || stapleAttempts < 1) {
    throw new Error(`Invalid stapleAttempts '${String(stapleAttempts)}'; expected positive integer`);
  }
  if (typeof stapleBackoffMs !== 'number' || !Number.isFinite(stapleBackoffMs) || stapleBackoffMs < 0) {
    throw new Error(`Invalid stapleBackoffMs '${String(stapleBackoffMs)}'; expected non-negative number`);
  }

  const keychainPassword = crypto.randomBytes(32).toString('base64url');
  const secrets = [secretP12Password, keychainPassword];

  const runChecked = async (label, cmd, args) => {
    const res = await execSafe(execFn, cmd, args);
    if (res.status !== 0 || res.error) {
      const detail = redactSecrets(combineOutput(res) || 'no diagnostic output', secrets);
      throw new Error(`${label} failed (exit ${res.status}): ${detail}`);
    }
    return res;
  };

  fs.mkdirSync(baseTempDir, { recursive: true });
  const keychainDir = fs.mkdtempSync(path.join(baseTempDir, 'agistack-dmg-sign-'));
  const keychainPath = path.join(keychainDir, 'signing.keychain-db');

  let originalKeychains = [];
  let keychainListModified = false;
  let keychainCreated = false;
  let primaryError = null;

  try {
    const listRes = await runChecked('security list-keychains', 'security', ['list-keychains', '-d', 'user']);
    originalKeychains = parseKeychainList(listRes.stdout);

    await runChecked('security create-keychain', 'security', [
      'create-keychain',
      '-p',
      keychainPassword,
      keychainPath,
    ]);
    keychainCreated = true;

    await runChecked('security unlock-keychain', 'security', [
      'unlock-keychain',
      '-p',
      keychainPassword,
      keychainPath,
    ]);

    await runChecked('security set-keychain-settings', 'security', [
      'set-keychain-settings',
      '-lut',
      '21600',
      keychainPath,
    ]);

    const updatedKeychains = [
      keychainPath,
      ...originalKeychains.filter((entry) => entry !== keychainPath),
    ];
    keychainListModified = true;
    await runChecked('security list-keychains -s', 'security', [
      'list-keychains',
      '-d',
      'user',
      '-s',
      ...updatedKeychains,
    ]);

    await runChecked('security import', 'security', [
      'import',
      cleanP12Path,
      '-k',
      keychainPath,
      '-P',
      secretP12Password,
      '-f',
      'pkcs12',
      '-T',
      '/usr/bin/codesign',
    ]);

    await runChecked('security set-key-partition-list', 'security', [
      'set-key-partition-list',
      '-S',
      'apple-tool:,apple:',
      '-s',
      '-k',
      keychainPassword,
      keychainPath,
    ]);

    const findRes = await runChecked('security find-identity', 'security', [
      'find-identity',
      '-v',
      '-p',
      'codesigning',
      keychainPath,
    ]);
    const identityHash = parseDeveloperIdIdentityHash(findRes.stdout);

    await runChecked('codesign', 'codesign', [
      '--force',
      '--timestamp',
      '--sign',
      identityHash,
      '--keychain',
      keychainPath,
      cleanDmgPath,
    ]);

    const submitRes = await execSafe(execFn, 'xcrun', [
      'notarytool',
      'submit',
      cleanDmgPath,
      '--key',
      cleanApiKeyPath,
      '--key-id',
      cleanApiKeyId,
      '--issuer',
      cleanApiIssuer,
      '--wait',
      '--output-format',
      'json',
    ]);
    const submission = parseNotarySubmitJson(submitRes.stdout);
    if (submitRes.status !== 0 || submitRes.error || submission.status !== 'Accepted' || !submission.id) {
      const submitDetail = redactSecrets(combineOutput(submitRes) || 'no diagnostic output', secrets);
      let logSection = '';
      if (submission.id) {
        const logRes = await execSafe(execFn, 'xcrun', [
          'notarytool',
          'log',
          submission.id,
          '--key',
          cleanApiKeyPath,
          '--key-id',
          cleanApiKeyId,
          '--issuer',
          cleanApiIssuer,
        ]);
        const logDetail = redactSecrets(combineOutput(logRes) || 'no notary log output', secrets);
        logSection = `; notarytool log: ${logDetail}`;
      }
      throw new Error(
        `xcrun notarytool submit failed (exit ${submitRes.status}, id=${submission.id ?? 'unknown'}, status=${submission.status ?? 'unknown'}): ${submitDetail}${logSection}`,
      );
    }

    for (let attempt = 1; attempt <= stapleAttempts; attempt += 1) {
      const stapleRes = await execSafe(execFn, 'xcrun', ['stapler', 'staple', cleanDmgPath]);
      if (stapleRes.status === 0 && !stapleRes.error) {
        return {
          ok: true,
          dmgPath: cleanDmgPath,
          identityHash,
          submissionId: submission.id,
          stapleAttempts: attempt,
        };
      }
      const detail = redactSecrets(combineOutput(stapleRes) || 'no diagnostic output', secrets);
      if (attempt < stapleAttempts && stapleRes.status === STAPLER_CLOUDKIT_EXIT_CODE) {
        await sleepFn(stapleBackoffMs * attempt);
        continue;
      }
      throw new Error(
        `xcrun stapler staple failed (attempt ${attempt}/${stapleAttempts}, exit ${stapleRes.status}): ${detail}`,
      );
    }

    throw new Error(`xcrun stapler staple exhausted ${stapleAttempts} attempts for ${cleanDmgPath}`);
  } catch (err) {
    primaryError = err instanceof Error ? new Error(redactSecrets(err.message, secrets)) : new Error(redactSecrets(String(err), secrets));
    throw primaryError;
  } finally {
    const cleanupErrors = [];
    if (keychainListModified) {
      const restoreRes = await execSafe(execFn, 'security', [
        'list-keychains',
        '-d',
        'user',
        '-s',
        ...originalKeychains,
      ]);
      if (restoreRes.status !== 0 || restoreRes.error) {
        cleanupErrors.push(
          `Failed to restore user keychain search list: ${redactSecrets(combineOutput(restoreRes), secrets)}`,
        );
      }
    }
    if (keychainCreated || fs.existsSync(keychainPath)) {
      const deleteRes = await execSafe(execFn, 'security', ['delete-keychain', keychainPath]);
      if (deleteRes.status !== 0 || deleteRes.error) {
        cleanupErrors.push(
          `Failed to delete ephemeral keychain: ${redactSecrets(combineOutput(deleteRes), secrets)}`,
        );
      }
    }
    try {
      fs.rmSync(keychainDir, { recursive: true, force: true });
    } catch (err) {
      cleanupErrors.push(
        `Failed to remove temporary keychain directory: ${redactSecrets(err instanceof Error ? err.message : String(err), secrets)}`,
      );
    }
    if (cleanupErrors.length > 0) {
      if (primaryError) {
        for (const msg of cleanupErrors) {
          process.stderr.write(`WARN: ${msg}\n`);
        }
      } else {
        throw new Error(cleanupErrors.join('; '));
      }
    }
  }
}

function parseCliFlags(args) {
  const flags = {};
  for (let i = 0; i < args.length; i += 1) {
    const tok = args[i];
    if (!tok.startsWith('--')) {
      throw new Error(`Unexpected positional argument: ${tok}`);
    }
    const eq = tok.indexOf('=');
    const name = eq > 0 ? tok.slice(2, eq) : tok.slice(2);
    if (name === 'p12-password') {
      throw new Error('Passing --p12-password on the command line is disallowed; use --p12-password-env');
    }
    if (!ALLOWED_CLI_FLAGS.has(name)) {
      throw new Error(`Unknown flag: --${name}`);
    }
    if (eq > 0) {
      flags[name] = tok.slice(eq + 1);
      continue;
    }
    const next = args[i + 1];
    if (next === undefined || next.startsWith('--')) {
      throw new Error(`Missing value for flag: --${name}`);
    }
    flags[name] = next;
    i += 1;
  }
  return flags;
}

async function runCli(argv, onPasswordEnv) {
  const flags = parseCliFlags(argv);
  const missing = REQUIRED_CLI_FLAGS.filter((name) => !flags[name] || !flags[name].trim());
  if (missing.length > 0) {
    throw new Error(`Missing required flags: ${missing.map((name) => `--${name}`).join(', ')}`);
  }
  const passwordEnv =
    flags['p12-password-env'] !== undefined
      ? assertNonEmptyTrimmed(flags['p12-password-env'], '--p12-password-env')
      : DEFAULT_PASSWORD_ENV;
  onPasswordEnv(passwordEnv);
  const p12Password = process.env[passwordEnv];
  if (typeof p12Password !== 'string' || p12Password.length === 0) {
    throw new Error(`Missing or empty password environment variable: ${passwordEnv}`);
  }
  const result = await signNotarizeAndStapleDmg({
    dmgPath: assertRegularNonEmptyFile(flags.dmg, '--dmg'),
    p12Path: assertRegularNonEmptyFile(flags.p12, '--p12'),
    p12Password,
    apiKeyPath: assertRegularNonEmptyFile(flags['api-key'], '--api-key'),
    apiKeyId: flags['api-key-id'],
    apiIssuer: flags['api-issuer'],
  });
  process.stdout.write(`${JSON.stringify(result)}\n`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  let activePasswordEnv = DEFAULT_PASSWORD_ENV;
  runCli(process.argv.slice(2), (envName) => {
    activePasswordEnv = envName;
  }).catch((err) => {
    const rawMsg = err instanceof Error ? err.message : String(err);
    const secrets = [process.env[activePasswordEnv], process.env[DEFAULT_PASSWORD_ENV]];
    const safeMsg = redactSecrets(rawMsg, secrets);
    process.stderr.write(`ERROR: ${safeMsg}\n`);
    process.exitCode = 1;
  });
}
