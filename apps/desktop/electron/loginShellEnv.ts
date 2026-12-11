import { spawn } from 'node:child_process';
import os from 'node:os';

export const LOGIN_SHELL_ENV_DELIMITER = '_AGISTACK_SHELL_ENV_DELIMITER_';
export const DEFAULT_LOGIN_SHELL_TIMEOUT_MS = 5_000;

const MIN_LOGIN_SHELL_TIMEOUT_MS = 500;
const MAX_LOGIN_SHELL_TIMEOUT_MS = 30_000;

const PROBE_ENVIRONMENT: Readonly<Record<string, string>> = {
  DISABLE_AUTO_UPDATE: 'true',
  ZSH_TMUX_AUTOSTARTED: 'true',
  ZSH_TMUX_AUTOSTART: 'false',
};

const SHELL_SESSION_KEYS = new Set<string>([
  'PWD',
  'OLDPWD',
  'SHLVL',
  '_',
  ...Object.keys(PROBE_ENVIRONMENT),
]);

const LAUNCHER_OWNED_PREFIXES = ['AGISTACK_', 'ELECTRON_'] as const;
const FALLBACK_SHELLS = ['/bin/zsh', '/bin/bash', '/bin/sh'] as const;
const DUMP_COMMAND = `printf '\\0${LOGIN_SHELL_ENV_DELIMITER}\\0'; env -0; printf '\\0${LOGIN_SHELL_ENV_DELIMITER}\\0'`;

export interface LoginShellConfig {
  readonly timeoutMs: number;
}

export interface LoginShellFailure {
  readonly shell: string;
  readonly reason: string;
}

export interface LoginShellEnvResult {
  readonly environment: NodeJS.ProcessEnv;
  readonly failures: readonly LoginShellFailure[];
  readonly hydratedFrom: string | null;
}

export interface LoginShellReadOptions {
  readonly platform?: NodeJS.Platform;
  readonly shells?: readonly string[];
  readonly cwd?: string;
  readonly signal?: AbortSignal;
}

export function resolveLoginShellConfig(env: NodeJS.ProcessEnv): LoginShellConfig {
  const raw = env.AGISTACK_LOGIN_SHELL_TIMEOUT_MS;
  if (raw) {
    const parsed = Number.parseInt(raw, 10);
    if (Number.isFinite(parsed)) {
      const clamped = Math.min(
        MAX_LOGIN_SHELL_TIMEOUT_MS,
        Math.max(MIN_LOGIN_SHELL_TIMEOUT_MS, parsed),
      );
      return { timeoutMs: clamped };
    }
  }
  return { timeoutMs: DEFAULT_LOGIN_SHELL_TIMEOUT_MS };
}

export function loginShellCandidates(): readonly string[] {
  const result: string[] = [];
  const seen = new Set<string>();
  const add = (candidate: string | undefined | null): void => {
    const trimmed = candidate?.trim();
    if (trimmed && !seen.has(trimmed)) {
      seen.add(trimmed);
      result.push(trimmed);
    }
  };
  try {
    add(os.userInfo().shell);
  } catch {
    // Ignore userInfo failures in restricted containers
  }
  for (const fallback of FALLBACK_SHELLS) {
    add(fallback);
  }
  return result;
}

export function parseLoginShellOutput(stdout: string): Record<string, string> | undefined {
  const tokens = stdout.split('\0');
  const firstIdx = tokens.indexOf(LOGIN_SHELL_ENV_DELIMITER);
  if (firstIdx < 0) {
    return undefined;
  }
  const lastIdx = tokens.lastIndexOf(LOGIN_SHELL_ENV_DELIMITER);
  if (lastIdx <= firstIdx) {
    return undefined;
  }
  const vars: Record<string, string> = {};
  for (let i = firstIdx + 1; i < lastIdx; i += 1) {
    const entry = tokens[i];
    if (!entry) continue;
    const eqIdx = entry.indexOf('=');
    if (eqIdx <= 0) continue;
    const key = entry.slice(0, eqIdx);
    const value = entry.slice(eqIdx + 1);
    vars[key] = value;
  }
  return vars;
}

function isLauncherOwnedKey(key: string): boolean {
  return LAUNCHER_OWNED_PREFIXES.some((prefix) => key.startsWith(prefix));
}

export function mergeLoginShellEnvironment(
  base: NodeJS.ProcessEnv,
  shellVars: Readonly<Record<string, string>>,
): NodeJS.ProcessEnv {
  const merged: NodeJS.ProcessEnv = { ...base };
  for (const [key, value] of Object.entries(shellVars)) {
    if (SHELL_SESSION_KEYS.has(key) || isLauncherOwnedKey(key)) {
      continue;
    }
    merged[key] = value;
  }
  return merged;
}

function countDelimiters(text: string): number {
  let count = 0;
  let searchFrom = 0;
  while (true) {
    const found = text.indexOf(LOGIN_SHELL_ENV_DELIMITER, searchFrom);
    if (found < 0) {
      return count;
    }
    count += 1;
    searchFrom = found + LOGIN_SHELL_ENV_DELIMITER.length;
  }
}

function killProcessGroup(pid: number | undefined): void {
  if (typeof pid !== 'number' || pid <= 0) {
    return;
  }
  try {
    process.kill(-pid, 'SIGKILL');
  } catch {
    try {
      process.kill(pid, 'SIGKILL');
    } catch {
      // Already exited
    }
  }
}

function probeSingleLoginShell(
  shell: string,
  base: NodeJS.ProcessEnv,
  timeoutMs: number,
  cwd: string,
  signal?: AbortSignal,
): Promise<{ vars?: Record<string, string>; error?: string }> {
  if (signal?.aborted) {
    return Promise.resolve({ error: 'aborted' });
  }

  return new Promise((resolve) => {
    let settled = false;
    let stdout = '';

    const child = spawn(shell, ['-ilc', DUMP_COMMAND], {
      cwd,
      env: { ...base, ...PROBE_ENVIRONMENT },
      stdio: ['ignore', 'pipe', 'ignore'],
      detached: true,
    });

    const finish = (outcome: { vars?: Record<string, string>; error?: string }, kill = false): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (signal) {
        signal.removeEventListener('abort', onAbort);
      }
      if (kill) {
        killProcessGroup(child.pid);
      }
      resolve(outcome);
    };

    const onAbort = (): void => {
      finish({ error: 'aborted' }, true);
    };

    if (signal) {
      signal.addEventListener('abort', onAbort, { once: true });
    }

    const timer = setTimeout(() => {
      finish({ error: `timed out after ${timeoutMs}ms` }, true);
    }, timeoutMs);
    timer.unref();

    child.once('error', (err: Error) => {
      finish({ error: err.message });
    });

    if (child.stdout) {
      child.stdout.on('data', (chunk: Buffer) => {
        if (settled) return;
        stdout += chunk.toString('utf8');
        if (countDelimiters(stdout) >= 2) {
          const parsed = parseLoginShellOutput(stdout);
          if (parsed) {
            finish({ vars: parsed }, true);
          }
        }
      });
    }

    child.once('close', (code, exitSignal) => {
      if (settled) return;
      const parsed = parseLoginShellOutput(stdout);
      if (parsed) {
        finish({ vars: parsed });
      } else {
        finish({
          error: `shell exited without env markers (code=${String(code)}, signal=${String(exitSignal)})`,
        });
      }
    });
  });
}

export async function readLoginShellEnvironment(
  base: NodeJS.ProcessEnv,
  config: LoginShellConfig = resolveLoginShellConfig(base),
  options: LoginShellReadOptions = {},
): Promise<LoginShellEnvResult> {
  const platform = options.platform ?? process.platform;
  if (platform === 'win32') {
    return { environment: { ...base }, failures: [], hydratedFrom: null };
  }

  const candidates = options.shells ?? loginShellCandidates();
  const cwd = options.cwd ?? os.homedir();
  const failures: LoginShellFailure[] = [];

  for (const shell of candidates) {
    if (options.signal?.aborted) {
      failures.push({ shell, reason: 'aborted' });
      break;
    }
    const probe = await probeSingleLoginShell(shell, base, config.timeoutMs, cwd, options.signal);
    if (probe.vars) {
      return {
        environment: mergeLoginShellEnvironment(base, probe.vars),
        failures,
        hydratedFrom: shell,
      };
    }
    failures.push({ shell, reason: probe.error ?? 'unknown failure' });
  }

  return {
    environment: { ...base },
    failures,
    hydratedFrom: null,
  };
}
