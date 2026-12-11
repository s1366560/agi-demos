import crypto from 'node:crypto';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

export const REPO_ROOT = path.resolve(__dirname, '../../..');
export const E2E_ROOT = path.resolve(__dirname, '..');

export const DEFAULT_TIMEOUT_MS = parsePositiveInt(
  process.env.AGISTACK_E2E_TIMEOUT_MS,
  30_000,
);
export const HOST_BOOT_TIMEOUT_MS = parsePositiveInt(
  process.env.AGISTACK_E2E_HOST_TIMEOUT_MS,
  Math.min(DEFAULT_TIMEOUT_MS, 15_000),
);

const BINARY_SPECS = Object.freeze({
  host: {
    envVar: 'AGISTACK_HOST_BIN',
    defaultRel: 'target/debug/agistack-host',
  },
  execd: {
    envVar: 'AGISTACK_EXECD_BIN',
    defaultRel: 'target/debug/agistack-execd',
  },
  'browser-mcp': {
    envVar: 'AGISTACK_BROWSER_MCP_BIN',
    defaultRel: 'target/debug/agistack-browser-mcp',
  },
  'cua-mcp': {
    envVar: 'AGISTACK_CUA_MCP_BIN',
    defaultRel: 'target/debug/agistack-cua-mcp',
  },
});

function parsePositiveInt(raw, fallback) {
  if (!raw) return fallback;
  const parsed = Number.parseInt(String(raw), 10);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : fallback;
}

export function resolveBinaryPath(kind) {
  const spec = BINARY_SPECS[kind];
  if (!spec) {
    throw new Error(`Unknown binary kind: ${kind}`);
  }
  const fromEnv = process.env[spec.envVar];
  if (fromEnv && fromEnv.trim().length > 0) {
    return path.resolve(fromEnv.trim());
  }
  return path.join(REPO_ROOT, spec.defaultRel);
}

export function assertBinaryExists(kind) {
  const spec = BINARY_SPECS[kind];
  const binPath = resolveBinaryPath(kind);
  if (!fs.existsSync(binPath)) {
    throw new Error(
      `Missing compiled binary for '${kind}': ${binPath}. ` +
        `Build the workspace binary or set ${spec.envVar}.`,
    );
  }
  try {
    fs.accessSync(binPath, fs.constants.X_OK);
  } catch (err) {
    throw new Error(
      `Binary for '${kind}' is not executable: ${binPath} (${err.message})`,
    );
  }
  return binPath;
}

export function randomSecret(bytes = 32) {
  return crypto.randomBytes(bytes).toString('hex');
}

export function sleep(ms) {
  return new Promise((resolve) => {
    setTimeout(resolve, ms);
  });
}

export async function waitUntil(
  predicate,
  { timeoutMs = DEFAULT_TIMEOUT_MS, intervalMs = 50, label = 'condition' } = {},
) {
  const deadline = Date.now() + timeoutMs;
  let lastError = null;
  while (Date.now() < deadline) {
    try {
      const value = await predicate();
      if (value) {
        return value;
      }
      lastError = null;
    } catch (err) {
      lastError = err;
    }
    const remaining = deadline - Date.now();
    if (remaining <= 0) break;
    await sleep(Math.min(intervalMs, remaining));
  }
  const detail = lastError ? ` (last error: ${lastError.message})` : '';
  throw new Error(`Timed out after ${timeoutMs}ms waiting for ${label}${detail}`);
}

export function allocateFreePort(host = '127.0.0.1') {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.unref();
    server.once('error', reject);
    server.listen(0, host, () => {
      const addr = server.address();
      if (!addr || typeof addr === 'string') {
        server.close(() => reject(new Error('Failed to resolve ephemeral port')));
        return;
      }
      const { port } = addr;
      server.close((err) => {
        if (err) reject(err);
        else resolve(port);
      });
    });
  });
}

export async function createEphemeralDirs(prefix = 'agistack-e2e-') {
  const rootDir = await fsp.mkdtemp(path.join(os.tmpdir(), prefix));
  const dataDir = path.join(rootDir, 'data');
  const workspaceDir = path.join(rootDir, 'workspace');
  await fsp.mkdir(dataDir, { recursive: true });
  await fsp.mkdir(workspaceDir, { recursive: true });
  let cleaned = false;

  async function cleanup() {
    if (cleaned) return;
    cleaned = true;
    await fsp.rm(rootDir, { recursive: true, force: true });
  }

  return { rootDir, dataDir, workspaceDir, cleanup };
}

export function createCleanupStack() {
  const fns = [];
  return {
    add(fn) {
      if (typeof fn === 'function') {
        fns.push(fn);
      }
    },
    async runAll() {
      const errors = [];
      while (fns.length > 0) {
        const fn = fns.pop();
        try {
          await fn();
        } catch (err) {
          errors.push(err);
        }
      }
      if (errors.length > 0) {
        const messages = errors.map((e) => e?.message ?? String(e)).join('; ');
        throw new Error(`Cleanup encountered ${errors.length} error(s): ${messages}`);
      }
    },
  };
}

export async function terminateChildProcess(child, { graceMs = 2000 } = {}) {
  if (!child || child.exitCode !== null || child.signalCode !== null) {
    return;
  }
  await new Promise((resolve) => {
    let settled = false;
    const finish = () => {
      if (settled) return;
      settled = true;
      clearTimeout(killTimer);
      clearTimeout(hardTimer);
      resolve();
    };
    child.once('exit', finish);
    child.once('close', finish);

    try {
      child.kill('SIGTERM');
    } catch {
      finish();
      return;
    }

    const killTimer = setTimeout(() => {
      if (child.exitCode === null && child.signalCode === null) {
        try {
          child.kill('SIGKILL');
        } catch {
          finish();
        }
      }
    }, graceMs);
    killTimer.unref?.();

    const hardTimer = setTimeout(finish, graceMs + 1500);
    hardTimer.unref?.();
  });
}

export function createRingBuffer(maxLines = 200) {
  const lines = [];
  return {
    push(chunk) {
      const text = String(chunk);
      for (const line of text.split(/\r?\n/)) {
        if (line.length === 0) continue;
        lines.push(line);
        if (lines.length > maxLines) {
          lines.shift();
        }
      }
    },
    lines() {
      return [...lines];
    },
    toString() {
      return lines.join('\n');
    },
  };
}
