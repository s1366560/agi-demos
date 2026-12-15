/** No network requests or operations are replayed here. Only reload the renderer.
 * The third fault in the rolling window enters the user-controlled recovery dialog. */
export class PageRecovery {
  private failures: number[] = [];
  private generation = 0;
  private pending?: ReturnType<typeof setTimeout>;

  constructor(private readonly now = () => Date.now(), private readonly report?: (stage: string) => void) {}
  canReload(): boolean {
    const t = this.now();
    this.failures = this.failures.filter(time => t - time < 300000);
    this.failures.push(t);
    return this.failures.length < 3;
  }
  reset(): void {
    this.generation++;
    clearTimeout(this.pending);
  }
  watch(start: () => Promise<void>, unavailable: (stage:string)=>void): void {
    this.reset();
    const generation = this.generation;
    const started = this.now();
    const fail = (stage:string) => {
      if (generation !== this.generation) return;
      this.reset();
      unavailable(stage);
    };
    this.pending = setTimeout(() => fail('PAGE_STALLED'), 30000);
    void start().then(() => {
      if (generation === this.generation) {
        this.report?.(`PAGE_READY ${this.now() - started}ms`);
        this.reset();
      }
    }, () => fail('PAGE_FAILED'));
  }
}

const stages = new Set(['service', 'identity', 'plugins', 'workspace', 'configuration', 'sessions', 'history', 'creation']);
const results = new Set(['ready', 'failed', 'stalled']);

export function stageSummary(stage: unknown, result: unknown, elapsed: unknown): string | undefined {
  if (typeof stage !== 'string' || !stages.has(stage) || typeof result !== 'string' ||
      !results.has(result) || typeof elapsed !== 'number' || !Number.isSafeInteger(elapsed) ||
      elapsed < 0 || elapsed > 3600000) return;
  return `${stage} ${result} ${elapsed}ms`;
}

export function bindRestoreReports(
  ipc: Electron.IpcMain,
  verify: (event: Electron.IpcMainInvokeEvent) => void,
  log: { pushLine: (line: string) => void },
) {
  ipc.handle('desktop:restore-stage', (event, stage, result, elapsed) => {
    verify(event);
    const summary = stageSummary(stage, result, elapsed);
    if (summary) log.pushLine(summary);
  });
}
