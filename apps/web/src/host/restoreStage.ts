type Stage = 'service' | 'identity' | 'plugins' | 'workspace' | 'configuration' | 'sessions' | 'history' | 'creation';

// A timeout ends the wait, never dispatches the original operation again.
export async function restoreStage<T>(stage: Stage, work: Promise<T>,
  report?:(stage:Stage,result:string,elapsed:number)=>void): Promise<T> {
  const start = performance.now();
  let result = 'failed';
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    const value = await Promise.race([work, new Promise<never>((_, reject) => {
      timer = setTimeout(() => {
        result = 'stalled';
        reject(new Error('RESTORE_TIMEOUT'));
      }, 30000);
    })]);
    result = 'ready';
    return value;
  } finally {
    clearTimeout(timer);
    const elapsed = Math.round(performance.now() - start);
    if (report) report(stage,result,elapsed);
    else void window.agistackDesktop?.reportRestore?.(stage, result, elapsed).catch(() => {});
  }
}
