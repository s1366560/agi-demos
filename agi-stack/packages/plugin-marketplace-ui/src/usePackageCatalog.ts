import { useEffect, useState } from 'react';

import type { MarketplaceTransport } from './client';
import { packageBase, packageScope, type Installation } from './pluginMarketTypes';

export type CatalogRelease = Installation & { status: string };
type Response = {
  revision?: string;
  principal_id?: string;
  unchanged?: boolean;
  items?: CatalogRelease[];
};
type Snapshot = {
  key: string;
  transport: MarketplaceTransport;
  items: CatalogRelease[];
  loaded: boolean;
  principalId: string | null;
  error: string;
};
const empty: CatalogRelease[] = [];

function lostPackageAccess(cause: unknown): boolean {
  return (
    typeof cause === 'object' &&
    cause !== null &&
    'status' in cause &&
    (cause.status === 401 || cause.status === 403 || cause.status === 404 || cause.status === 410)
  );
}

/** A full read starts each scope and explicit refresh. Conditional polls only reuse that read. */
export function usePackageCatalog(
  transport: MarketplaceTransport,
  tenantId: string,
  projectId: string | null,
  revision = 0,
  authorityKey?: string,
) {
  const key = JSON.stringify([tenantId, projectId, authorityKey]);
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  useEffect(() => {
    if (!tenantId) return;
    const lifetime = new AbortController();
    let busy = false;
    let known: string | undefined;
    let principal: string | null = null;
    async function refresh() {
      if (busy || lifetime.signal.aborted) return;
      busy = true;
      try {
        const query = new URLSearchParams(packageScope(tenantId, projectId));
        if (known) query.set('known_revision', known);
        const data = await transport<Response>(packageBase(projectId) + '/?' + query, {
          signal: lifetime.signal,
        });
        if (lifetime.signal.aborted) return;
        if (data.unchanged) {
          if (!known || data.revision !== known || (data.principal_id ?? null) !== principal) {
            known = undefined;
            setSnapshot(null);
            throw new Error('page_catalog_revision_mismatch');
          }
          setSnapshot((previous) => (previous?.error ? { ...previous, error: '' } : previous));
        } else {
          if (!Array.isArray(data.items)) throw new Error('page_catalog_invalid');
          known =
            typeof data.revision === 'string' && /^[a-f0-9]{64}$/u.test(data.revision)
              ? data.revision
              : undefined;
          principal = data.principal_id ?? null;
          setSnapshot({
            key,
            transport,
            items: data.items,
            loaded: true,
            principalId: principal,
            error: '',
          });
        }
      } catch (cause) {
        if (lifetime.signal.aborted) return;
        const error = cause instanceof Error ? cause.message : 'page_catalog_failed';
        const revoked = lostPackageAccess(cause);
        if (revoked) known = undefined;
        setSnapshot((previous) =>
          !revoked && previous?.key === key && previous.transport === transport
            ? { ...previous, error }
            : { key, transport, items: empty, loaded: false, principalId: null, error },
        );
      } finally {
        busy = false;
      }
    }
    void refresh();
    const visibleRefresh = () => {
      if (!document.hidden) void refresh();
    };
    const timer = window.setInterval(visibleRefresh, 5000);
    window.addEventListener('focus', visibleRefresh);
    return () => {
      lifetime.abort();
      window.clearInterval(timer);
      window.removeEventListener('focus', visibleRefresh);
    };
  }, [key, transport, tenantId, projectId, revision]);
  return snapshot?.key === key && snapshot.transport === transport
    ? snapshot
    : { items: empty, principalId: null, error: '', loaded: false };
}
