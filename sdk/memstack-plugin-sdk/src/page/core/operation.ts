/**
 * The signed page is one document and one scope. It does not join the host's
 * in-process operation admission. Availability stays true until the document
 * is discarded, which is when `pagehide` fires.
 */

const lifetime = new AbortController();
const owner = Object.freeze({});
const snapshot = Object.freeze({ owner, available: true as const });

if (typeof window !== 'undefined') {
  window.addEventListener('pagehide', () => lifetime.abort(), { once: true });
}

export interface PageOperationGeneration {
  readonly id: string;
}

export interface WebOperationContextV2 {
  readonly signal: AbortSignal;
  readonly generation: PageOperationGeneration;
  readonly owner: object;
  check(): void;
  runChild<T>(work: (operation: WebOperationContextV2) => Promise<T>): Promise<T>;
}

export function getWebOperationAvailabilityV2(): { readonly owner: object; readonly available: boolean } {
  return snapshot;
}

export function subscribeWebOperationAvailabilityV2(listener: () => void): () => void {
  lifetime.signal.addEventListener('abort', listener);
  return () => lifetime.signal.removeEventListener('abort', listener);
}

export class WebOperationCleanupErrorV2 extends AggregateError {}

export async function runWebOperationV2<T>(
  work: (operation: WebOperationContextV2) => Promise<T>,
  options: { parent?: WebOperationContextV2; signal?: AbortSignal } = {},
): Promise<T> {
  const signals = [lifetime.signal, options.signal, options.parent?.signal].filter(
    (signal): signal is AbortSignal => signal !== undefined,
  );
  const controller = new AbortController();
  const abort = () => controller.abort();
  for (const source of signals) {
    if (source.aborted) abort();
    else source.addEventListener('abort', abort, { once: true });
  }
  const signal = controller.signal;
  const generation = { id: 'page' };
  const check = () => signal.throwIfAborted();
  const operation: WebOperationContextV2 = {
    owner,
    signal,
    generation,
    check,
    runChild: (child) => runWebOperationV2(child, { parent: operation, signal }),
  };
  check();
  return work(operation);
}
