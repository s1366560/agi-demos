import { type ChildProcess, spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

import { type BoundedLogBuffer, SAFE_MODE_HOST_FLAG } from './hostRecovery';

export interface HostHandshake {
  ready: boolean;
  profile: string;
  port: number;
  url: string;
  safe_mode?: boolean;
}

export interface SpawnHostOptions {
  disableExternalPlugins: boolean;
  baseEnv: NodeJS.ProcessEnv;
  dataDir: string;
  workspace: string;
  readyTimeoutMs: number;
  hostBin?: string;
  webDist?: string | null;
}

export interface HostUnexpectedExitInfo {
  exitCode: number | null;
  signal: NodeJS.Signals | null;
  safeMode: boolean;
  secretsToRedact: readonly string[];
  recentLogs: readonly string[];
}

export interface DesktopHostProcessManagerDeps {
  readonly logBuffer: BoundedLogBuffer;
  readonly isAppQuitting: () => boolean;
  readonly onUnexpectedExit: (info: HostUnexpectedExitInfo) => void;
}

export function isProcessAlive(child: ChildProcess): boolean {
  return child.exitCode === null && child.signalCode === null;
}

export function resolveRepoRoot(baseDir = __dirname): string {
  // dist/hostProcess.js -> apps/desktop -> repo root
  return path.resolve(baseDir, '..', '..', '..');
}

export function resolveHostBinary(opts?: {
  env?: NodeJS.ProcessEnv;
  resourcesPath?: string;
  repoRoot?: string;
  platform?: NodeJS.Platform;
}): string {
  const env = opts?.env ?? process.env;
  const fromEnv = env.AGISTACK_HOST_BIN;
  if (fromEnv && fs.existsSync(fromEnv)) {
    return fromEnv;
  }

  const platform = opts?.platform ?? process.platform;
  const exe = platform === 'win32' ? 'agistack-host.exe' : 'agistack-host';
  const repoRoot = opts?.repoRoot ?? resolveRepoRoot();
  const resourcesPath = opts?.resourcesPath ?? (process.resourcesPath ?? '');
  const candidates = [
    resourcesPath ? path.join(resourcesPath, exe) : '',
    path.join(repoRoot, 'target', 'release', exe),
    path.join(repoRoot, 'target', 'debug', exe),
  ];

  for (const candidate of candidates) {
    if (candidate && fs.existsSync(candidate)) {
      return candidate;
    }
  }

  throw new Error(
    `agistack-host binary not found. Run "cargo build -p agistack-host -p agistack-plugin-host" or set AGISTACK_HOST_BIN.`,
  );
}

export function resolveWebDist(opts?: {
  env?: NodeJS.ProcessEnv;
  resourcesPath?: string;
  repoRoot?: string;
}): string | null {
  const env = opts?.env ?? process.env;
  const fromEnv = env.AGISTACK_WEB_DIST;
  if (fromEnv && fs.existsSync(fromEnv)) {
    return fromEnv;
  }

  const repoRoot = opts?.repoRoot ?? resolveRepoRoot();
  const resourcesPath = opts?.resourcesPath ?? (process.resourcesPath ?? '');
  const candidates = [
    resourcesPath ? path.join(resourcesPath, 'web-dist') : '',
    path.join(repoRoot, 'apps', 'web', 'dist'),
  ];

  for (const candidate of candidates) {
    if (candidate && fs.existsSync(path.join(candidate, 'index.html'))) {
      return candidate;
    }
  }
  return null;
}

/**
 * Strictly single-mode local Desktop Host CLI arguments (User Decision #3):
 * always boots local `agistack-host --profile desktop --bind 127.0.0.1:0`.
 */
export function buildDesktopHostArgs(opts: {
  dataDir: string;
  workspace: string;
  webDist: string | null;
  disableExternalPlugins: boolean;
}): string[] {
  const args = [
    '--profile',
    'desktop',
    '--bind',
    '127.0.0.1:0',
    '--data-dir',
    opts.dataDir,
    '--workspace',
    opts.workspace,
  ];
  if (opts.webDist) {
    args.push('--web-dist', opts.webDist);
  }
  if (opts.disableExternalPlugins) {
    args.push(SAFE_MODE_HOST_FLAG);
  }
  return args;
}

export class DesktopHostProcessManager {
  private readonly deps: DesktopHostProcessManagerDeps;
  private hostProcess: ChildProcess | null = null;
  private hostStopping = false;
  private pendingStop: Promise<void> | null = null;
  private lastSecrets: string[] = [];

  constructor(deps: DesktopHostProcessManagerDeps) {
    this.deps = deps;
  }

  get child(): ChildProcess | null {
    return this.hostProcess;
  }

  get stopping(): boolean {
    return this.hostStopping;
  }

  get hasPendingStop(): boolean {
    return this.pendingStop !== null;
  }

  get activeSecrets(): readonly string[] {
    return this.lastSecrets;
  }

  isAlive(): boolean {
    return this.hostProcess !== null && isProcessAlive(this.hostProcess);
  }

  spawn(ipcSecret: string, options: SpawnHostOptions): Promise<HostHandshake> {
    const hostBin = options.hostBin ?? resolveHostBinary({ env: options.baseEnv });
    const webDist =
      options.webDist !== undefined ? options.webDist : resolveWebDist({ env: options.baseEnv });
    const args = buildDesktopHostArgs({
      dataDir: options.dataDir,
      workspace: options.workspace,
      webDist,
      disableExternalPlugins: options.disableExternalPlugins,
    });

    const secretSet = new Set<string>();
    if (ipcSecret) secretSet.add(ipcSecret);
    if (options.baseEnv.AGISTACK_DESKTOP_SURFACE_TOKEN) {
      secretSet.add(options.baseEnv.AGISTACK_DESKTOP_SURFACE_TOKEN);
    }
    if (options.baseEnv.AGISTACK_DESKTOP_BRIDGE_TOKEN) {
      secretSet.add(options.baseEnv.AGISTACK_DESKTOP_BRIDGE_TOKEN);
    }
    const secrets = [...secretSet];

    this.hostStopping = false;
    this.lastSecrets = secrets;

    const child = spawn(hostBin, args, {
      stdio: ['pipe', 'pipe', 'pipe'],
      env: {
        ...options.baseEnv,
        AGISTACK_IPC_SECRET: ipcSecret,
        AGISTACK_PARENT_PID: String(process.pid),
      },
    });
    this.hostProcess = child;

    // Keep stdin open for parent-death EOF detection; swallow EPIPE if host exits first.
    child.stdin?.on('error', () => undefined);

    const started = Date.now();
    this.deps.logBuffer.pushLine('HOST_START');
    return new Promise<HostHandshake>((resolve, reject) => {
      let settled = false;
      let stdoutRemainder = '';

      const timeout = setTimeout(() => {
        if (!settled) {
          settled = true;
          if (this.hostProcess === child) {
            this.deps.logBuffer.pushLine(`HOST_READY_TIMEOUT ${options.readyTimeoutMs}ms`);
            this.deps.logBuffer.flushPending(secrets);
            void this.stop();
          }
          reject(new Error('Timed out waiting for agistack-host readiness handshake'));
        }
      }, options.readyTimeoutMs);

      child.stderr?.on('data', (chunk: Buffer) => {
        this.deps.logBuffer.pushChunk('stderr', chunk, secrets);
      });

      child.once('error', (err: Error) => {
        if (!settled) {
          settled = true;
          clearTimeout(timeout);
          if (this.hostProcess === child) {
            this.deps.logBuffer.pushLine('HOST_SPAWN_FAILED');
            this.hostProcess = null;
          }
          reject(err);
        }
      });

      child.once('exit', (code, signal) => {
        if (this.hostProcess === child) {
          this.deps.logBuffer.flushPending(secrets);
        }
        if (!settled) {
          settled = true;
          clearTimeout(timeout);
          if (this.hostProcess === child) {
            this.hostProcess = null;
          }
          reject(new Error(`agistack-host exited before ready (code=${code}, signal=${signal})`));
          return;
        }
        if (this.hostProcess === child && !this.hostStopping && !this.deps.isAppQuitting()) {
          this.hostProcess = null;
          this.deps.onUnexpectedExit({
            exitCode: code,
            signal,
            safeMode: options.disableExternalPlugins,
            secretsToRedact: secrets,
            recentLogs: this.deps.logBuffer.snapshot(),
          });
        }
      });

      if (!child.stdout) {
        settled = true;
        clearTimeout(timeout);
        reject(new Error('agistack-host stdout pipe unavailable'));
        return;
      }

      child.stdout.on('data', (chunk: Buffer) => {
        if (settled) {
          return;
        }
        stdoutRemainder += chunk.toString('utf8');
        const lines = stdoutRemainder.split(/\r?\n/);
        stdoutRemainder = lines.pop() ?? '';
        for (const line of lines) {
          if (settled) break;
          try {
            const parsed = JSON.parse(line) as Partial<HostHandshake>;
            if (
              parsed.ready === true &&
              typeof parsed.url === 'string' &&
              typeof parsed.port === 'number'
            ) {
              settled = true;
              clearTimeout(timeout);
              this.deps.logBuffer.pushLine(`HOST_READY ${Date.now() - started}ms`);
              resolve({
                ready: true,
                profile: parsed.profile ?? 'desktop',
                port: parsed.port,
                url: parsed.url,
                safe_mode: Boolean(parsed.safe_mode ?? options.disableExternalPlugins),
              });
            }
          } catch {
            // Ignore non-JSON log lines before handshake
          }
        }
      });
    });
  }

  stop(forceKillTimeoutMs = 3_000): Promise<void> {
    const child = this.hostProcess;
    this.hostProcess = null;
    this.hostStopping = true;
    if (!child || !isProcessAlive(child)) {
      return this.pendingStop ?? Promise.resolve();
    }
    const previousStop = this.pendingStop;
    const stopPromise = (async () => {
      await new Promise<void>((resolve) => {
        let finished = false;
        let sigkillFallbackTimer: ReturnType<typeof setTimeout> | null = null;
        const done = (): void => {
          if (finished) return;
          finished = true;
          clearTimeout(forceKillTimer);
          if (sigkillFallbackTimer) {
            clearTimeout(sigkillFallbackTimer);
          }
          resolve();
        };
        child.once('exit', done);
        const forceKillTimer = setTimeout(() => {
          if (isProcessAlive(child)) {
            try {
              child.kill('SIGKILL');
            } catch {
              done();
              return;
            }
            sigkillFallbackTimer = setTimeout(done, 250);
            sigkillFallbackTimer.unref();
          } else {
            done();
          }
        }, forceKillTimeoutMs);
        forceKillTimer.unref();
        try {
          child.stdin?.end();
        } catch {
          // Ignore already-closed stdin pipe
        }
        try {
          child.kill('SIGTERM');
        } catch {
          done();
        }
      });
      if (previousStop) {
        await previousStop;
      }
    })().finally(() => {
      if (this.pendingStop === stopPromise) {
        this.pendingStop = null;
      }
    });
    this.pendingStop = stopPromise;
    return stopPromise;
  }
}

export function installProcessSignalHandlers(
  cleanup: () => Promise<void>,
  exitFn: (code: number) => void = (code) => process.exit(code),
  proc: Pick<NodeJS.Process, 'on' | 'off'> = process,
): () => void {
  let handling = false;
  const handle = (signal: 'SIGINT' | 'SIGTERM'): void => {
    if (handling) return;
    handling = true;
    const exitCode = signal === 'SIGINT' ? 130 : 143;
    void Promise.resolve()
      .then(() => cleanup())
      .catch(() => undefined)
      .finally(() => exitFn(exitCode));
  };
  const onSigInt = (): void => handle('SIGINT');
  const onSigTerm = (): void => handle('SIGTERM');
  proc.on('SIGINT', onSigInt);
  proc.on('SIGTERM', onSigTerm);
  return () => {
    proc.off('SIGINT', onSigInt);
    proc.off('SIGTERM', onSigTerm);
  };
}
