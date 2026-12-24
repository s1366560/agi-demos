import crypto from 'node:crypto';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import type { MessageBoxOptions, MessageBoxReturnValue } from 'electron';

export const SAFE_MODE_HOST_FLAG = '--disable-external-plugins';
export const DEFAULT_LOG_BUFFER_LINES = 500;
export const MAX_LOG_LINE_CHARS = 2048;
export const CRASH_REPORTS_RETAINED = 10;

export const RECOVERY_BUTTON_INDEX = {
  RETRY: 0,
  SAFE_MODE: 1,
  EXPORT_LOGS: 2,
  QUIT: 3,
} as const;

export type RecoveryAction = 'retry' | 'safe-mode' | 'quit';

export interface HostFailureContext {
  readonly phase: 'startup' | 'runtime';
  readonly safeMode: boolean;
  readonly errorMessage: string;
  readonly exitCode?: number | null;
  readonly signal?: NodeJS.Signals | string | null;
  readonly recentLogs: readonly string[];
  readonly secretsToRedact?: readonly string[];
  readonly appVersion?: string;
}

export interface HostRecoveryDeps {
  readonly dataDir: string;
  readonly showMessageBox: (options: MessageBoxOptions) => Promise<MessageBoxReturnValue>;
  readonly revealPath: (targetPath: string) => void | Promise<void>;
  readonly stopHost: () => Promise<void>;
  readonly restartHost: (opts: { disableExternalPlugins: boolean }) => Promise<void>;
  readonly quitApp: (exitCode: number) => void;
  readonly getRecentLogs?: () => readonly string[];
  readonly now?: () => Date;
}

export function redactSecrets(input: string, extraSecrets: readonly string[] = []): string {
  let out = input;
  const sortedSecrets = [...extraSecrets]
    .filter((s) => s.length > 0)
    .sort((a, b) => b.length - a.length);
  for (const secret of sortedSecrets) {
    out = out.split(secret).join('[REDACTED]');
  }

  out = out
    .replace(/\b(AGISTACK_IPC_SECRET\s*=\s*)[^\s"'`]+/gi, '$1[REDACTED]')
    .replace(/\b(AGISTACK_DESKTOP_SURFACE_TOKEN\s*=\s*)[^\s"'`]+/gi, '$1[REDACTED]')
    .replace(/\b(AGISTACK_DESKTOP_BRIDGE_TOKEN\s*=\s*)[^\s"'`]+/gi, '$1[REDACTED]')
    .replace(/\b(SECRET_KEY\s*=\s*)[^\s"'`]+/gi, '$1[REDACTED]')
    .replace(/(X-AgiStack-IPC-Secret\s*:\s*)[^\r\n\s]+/gi, '$1[REDACTED]')
    .replace(/(X-API-Key\s*:\s*)[^\r\n\s]+/gi, '$1[REDACTED]')
    .replace(/(Authorization\s*:\s*Bearer\s+)[^\r\n\s]+/gi, '$1[REDACTED]')
    .replace(/\b(Bearer\s+)[A-Za-z0-9._~+/=-]{8,}\b/gi, '$1[REDACTED]')
    .replace(/\bas_(?:sk|dev)_[A-Za-z0-9_-]+\b/g, '[REDACTED]')
    .replace(/\bsk-[A-Za-z0-9_-]{12,}\b/g, '[REDACTED]')
    .replace(/([?&](?:ticket|token|api_key|access_token)=)[^&\s"']+/gi, '$1[REDACTED]')
    .replace(
      /((?:"?(?:api_key|apiKey|access_token|refresh_token|password|secret|token|client_secret|ipc_secret)"?\s*[:=]\s*)"?)([^\s"',}\r\n]+)/gi,
      '$1[REDACTED]',
    )
    .replace(/([a-z][a-z0-9+.-]*:\/\/[^/\s:@]+:)([^/\s@]+)(@)/gi, '$1[REDACTED]$3');

  return out;
}

function redactAndTruncate(line: string, secrets: readonly string[]): string {
  const redacted = redactSecrets(line, secrets);
  if (redacted.length <= MAX_LOG_LINE_CHARS) {
    return redacted;
  }
  return `${redacted.slice(0, MAX_LOG_LINE_CHARS)}...[truncated]`;
}

export class BoundedLogBuffer {
  private readonly maxLines: number;
  private readonly lines: string[] = [];
  private readonly pending: Record<'stdout' | 'stderr', string> = {
    stdout: '',
    stderr: '',
  };
  private readonly discardingOverflow: Record<'stdout' | 'stderr', boolean> = {
    stdout: false,
    stderr: false,
  };

  constructor(maxLines = DEFAULT_LOG_BUFFER_LINES) {
    this.maxLines = Math.max(1, maxLines);
  }

  pushChunk(
    stream: 'stdout' | 'stderr',
    chunk: string | Buffer,
    secrets: readonly string[] = [],
  ): void {
    let text = typeof chunk === 'string' ? chunk : chunk.toString('utf8');
    if (this.discardingOverflow[stream]) {
      const nlIdx = text.indexOf('\n');
      if (nlIdx === -1) {
        return;
      }
      this.discardingOverflow[stream] = false;
      text = text.slice(nlIdx + 1);
      if (text.length === 0) {
        return;
      }
    }

    const combined = this.pending[stream] + text;
    const parts = combined.split(/\r?\n/);
    this.pending[stream] = parts.pop() ?? '';
    for (const part of parts) {
      if (part.length > 0) {
        this.pushLine(`[${stream}] ${part}`, secrets);
      }
    }
    const maxSecretLen = secrets.reduce((max, s) => (s.length > max ? s.length : max), 0);
    const lookahead = Math.max(MAX_LOG_LINE_CHARS, Math.min(maxSecretLen, MAX_LOG_LINE_CHARS * 4));
    if (this.pending[stream].length > MAX_LOG_LINE_CHARS + lookahead) {
      const overflow = this.pending[stream];
      this.pending[stream] = '';
      this.discardingOverflow[stream] = true;
      this.pushLine(`[${stream}] ${overflow}`, secrets);
    }
  }

  pushLine(line: string, secrets: readonly string[] = []): void {
    const safeLine = redactAndTruncate(line, secrets);
    this.lines.push(safeLine);
    if (this.lines.length > this.maxLines) {
      this.lines.splice(0, this.lines.length - this.maxLines);
    }
  }

  flushPending(secrets: readonly string[] = []): void {
    for (const stream of ['stdout', 'stderr'] as const) {
      const rem = this.pending[stream];
      this.pending[stream] = '';
      this.discardingOverflow[stream] = false;
      if (rem.length > 0) {
        this.pushLine(`[${stream}] ${rem}`, secrets);
      }
    }
  }

  snapshot(): readonly string[] {
    return [...this.lines];
  }

  clear(): void {
    this.lines.length = 0;
    this.pending.stdout = '';
    this.pending.stderr = '';
    this.discardingOverflow.stdout = false;
    this.discardingOverflow.stderr = false;
  }
}

export function crashReportFileName(now: Date, suffix?: string): string {
  const iso = now.toISOString().replace(/[:.]/g, '-');
  return suffix ? `crash-${iso}-${suffix}.log` : `crash-${iso}.log`;
}

export function renderHostCrashReport(ctx: HostFailureContext, now: Date): string {
  const secrets = ctx.secretsToRedact ?? [];
  const safeError = redactSecrets(ctx.errorMessage, secrets);
  const safeLogs = ctx.recentLogs.map((line) => redactSecrets(line, secrets));
  const header = [
    '=== AGI Stack Desktop Host Crash Report ===',
    `timestamp: ${now.toISOString()}`,
    `diagnostic_id: ${crypto.randomUUID()}`,
    `phase: ${ctx.phase}`,
    `safe_mode: ${ctx.safeMode}`,
    `exit_code: ${ctx.exitCode ?? 'none'}`,
    `signal: ${ctx.signal ?? 'none'}`,
    `app_version: ${ctx.appVersion ?? 'unknown'}`,
    `platform: ${process.platform}`,
    `arch: ${process.arch}`,
    `electron_version: ${process.versions.electron ?? 'none'}`,
    `node_version: ${process.versions.node}`,
    `pid: ${process.pid}`,
    '',
    '--- Error ---',
    safeError,
    '',
    `--- Host Logs (last ${safeLogs.length} lines) ---`,
    ...safeLogs,
    '',
  ];
  return header.join('\n');
}

export async function pruneCrashReports(
  crashDir: string,
  retained = CRASH_REPORTS_RETAINED,
): Promise<void> {
  try {
    const entries = await fsp.readdir(crashDir);
    const crashFiles = entries.filter((name) => /^crash-.*\.log$/.test(name)).sort();
    if (crashFiles.length <= retained) {
      return;
    }
    const toRemove = crashFiles.slice(0, crashFiles.length - retained);
    await Promise.all(
      toRemove.map((name) => fsp.unlink(path.join(crashDir, name)).catch(() => undefined)),
    );
  } catch {
    // Ignore directory read/prune errors
  }
}

export async function writeHostCrashReport(
  dataDir: string,
  ctx: HostFailureContext,
  now = new Date(),
): Promise<string | null> {
  const crashDir = path.join(dataDir, 'crash-reports');
  const content = renderHostCrashReport(ctx, now);
  try {
    await fsp.mkdir(crashDir, { recursive: true, mode: 0o700 });
    let reportPath = path.join(crashDir, crashReportFileName(now));
    try {
      await fsp.writeFile(reportPath, content, { encoding: 'utf8', mode: 0o600, flag: 'wx' });
    } catch (err) {
      const code = (err as NodeJS.ErrnoException).code;
      if (code !== 'EEXIST') {
        throw err;
      }
      const suffix = crypto.randomBytes(4).toString('hex');
      reportPath = path.join(crashDir, crashReportFileName(now, suffix));
      await fsp.writeFile(reportPath, content, { encoding: 'utf8', mode: 0o600, flag: 'wx' });
    }
    if (process.platform !== 'win32') {
      await fsp.chmod(reportPath, 0o600).catch(() => undefined);
    }
    await pruneCrashReports(crashDir, CRASH_REPORTS_RETAINED);
    return reportPath;
  } catch (err) {
    process.stderr.write(`[agistack-desktop] failed to write crash report: ${String(err)}\n`);
    return null;
  }
}

function formatDialogDetail(
  ctx: HostFailureContext,
  reportPath: string | null,
  statusNote?: string,
): string {
  const secrets = ctx.secretsToRedact ?? [];
  const parts: string[] = [];
  if (statusNote) {
    parts.push(statusNote);
  }
  parts.push(`Error: ${redactSecrets(ctx.errorMessage, secrets)}`);
  if (ctx.exitCode !== undefined || ctx.signal !== undefined) {
    parts.push(`Exit code: ${ctx.exitCode ?? 'none'}, Signal: ${ctx.signal ?? 'none'}`);
  }
  if (reportPath) {
    parts.push(`Crash report: ${reportPath}`);
  }
  const tail = ctx.recentLogs.slice(-8).map((l) => redactSecrets(l, secrets));
  if (tail.length > 0) {
    parts.push('', 'Recent logs:', ...tail);
  }
  const joined = parts.join('\n');
  return joined.length > 1200 ? `${joined.slice(0, 1197)}...` : joined;
}

export class HostRecoveryController {
  private readonly deps: HostRecoveryDeps;
  private active = false;

  constructor(deps: HostRecoveryDeps) {
    this.deps = deps;
  }

  get isActive(): boolean {
    return this.active;
  }

  async handleFailure(ctx: HostFailureContext): Promise<RecoveryAction | 'ignored'> {
    if (this.active) {
      return 'ignored';
    }
    this.active = true;

    const getNow = this.deps.now ?? (() => new Date());
    let currentCtx = ctx;
    let reportPath = await writeHostCrashReport(this.deps.dataDir, currentCtx, getNow());
    let statusNote: string | undefined;

    try {
      while (true) {
        const title =
          currentCtx.phase === 'startup'
            ? 'AGI Stack Failed to Start'
            : 'AGI Stack Host Stopped Unexpectedly';
        const message =
          currentCtx.phase === 'startup'
            ? 'The local AGI Stack runtime could not start.'
            : 'The local AGI Stack runtime exited unexpectedly.';

        const result = await this.deps.showMessageBox({
          type: 'error',
          title,
          message,
          detail: formatDialogDetail(currentCtx, reportPath, statusNote),
          buttons: [
            'Retry',
            'Restart in Safe Mode (Disable External Plugins)',
            'Export / Reveal Logs',
            'Quit',
          ],
          defaultId: RECOVERY_BUTTON_INDEX.RETRY,
          cancelId: RECOVERY_BUTTON_INDEX.QUIT,
          noLink: true,
        });

        if (result.response === RECOVERY_BUTTON_INDEX.EXPORT_LOGS) {
          if (!reportPath || !fs.existsSync(reportPath)) {
            reportPath = await writeHostCrashReport(this.deps.dataDir, currentCtx, getNow());
          }
          if (reportPath) {
            await this.deps.revealPath(reportPath);
            statusNote = `Crash logs revealed at: ${reportPath}`;
          } else {
            statusNote = 'Unable to write crash report to disk.';
          }
          continue;
        }

        if (result.response === RECOVERY_BUTTON_INDEX.QUIT) {
          await this.deps.stopHost().catch(() => undefined);
          this.deps.quitApp(currentCtx.phase === 'startup' ? 1 : 0);
          return 'quit';
        }

        const disableExternalPlugins = result.response === RECOVERY_BUTTON_INDEX.SAFE_MODE;
        try {
          await this.deps.stopHost().catch(() => undefined);
          await this.deps.restartHost({ disableExternalPlugins });
          return disableExternalPlugins ? 'safe-mode' : 'retry';
        } catch (restartErr) {
          currentCtx = {
            ...currentCtx,
            phase: 'startup',
            safeMode: disableExternalPlugins,
            errorMessage: String(restartErr),
            recentLogs: this.deps.getRecentLogs ? this.deps.getRecentLogs() : currentCtx.recentLogs,
          };
          reportPath = await writeHostCrashReport(this.deps.dataDir, currentCtx, getNow());
          statusNote = disableExternalPlugins
            ? 'Restart in Safe Mode failed. You can retry, export logs, or quit.'
            : 'Retry failed. Try restarting in Safe Mode to disable external plugins.';
        }
      }
    } finally {
      this.active = false;
    }
  }
}
