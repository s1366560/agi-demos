type TenantCleanup = () => void | Promise<void>;

const listeners = new Set<TenantCleanup>();
let bound = false;

function bindPageHide(): void {
  if (bound || typeof window === 'undefined') return;
  bound = true;
  window.addEventListener(
    'pagehide',
    () => {
      for (const cleanup of [...listeners]) void cleanup();
    },
    { once: true },
  );
}

/**
 * Register work that must stop when this page document is discarded.
 * The host retires a tenant scope in-process. A signed page has no other
 * tenant in its document, so the same registration runs on `pagehide`.
 */
export function onTenantScopeRetired(cleanup: TenantCleanup): () => void {
  listeners.add(cleanup);
  bindPageHide();
  return () => {
    listeners.delete(cleanup);
  };
}

export async function retireTenantScope(): Promise<void> {
  const results = await Promise.allSettled([...listeners].map(async (cleanup) => cleanup()));
  const failure = results.find((result) => result.status === 'rejected');
  if (failure?.status === 'rejected') throw failure.reason;
}
