import { useSyncExternalStore } from 'react';
import { onHostAuthTokenChange } from '@/services/httpBase';

type Risk = { owner: string; plugin: string; session: string; scoped: boolean; receipt: boolean; draft: boolean };
let risks: Risk[] = [];
let epoch = 0;
const listeners = new Set<() => void>();
const subscribe = (fn: () => void) => {
  listeners.add(fn);
  return () => { listeners.delete(fn); };
};

export function useStorageRisks() {
  return useSyncExternalStore(subscribe, () => risks);
}

onHostAuthTokenChange(() => {
  epoch++;
  risks = [];
  listeners.forEach(fn => fn());
});

// Ignore writes that settle after sign-out, even if the next account has
// the same tenant and user identifiers.
export function storageReporter(owner: string, plugin: string, session: string, scoped: boolean) {
  const issued = epoch;
  return (receipt: boolean, failed: boolean) => {
    if (issued !== epoch) return;
    if (failed) {
      // Legacy signal contains no draft, operation, account or session data.
      window.dispatchEvent(new CustomEvent('agistack:draft-unavailable', { detail: { receipt } }));
    }
    storageResult(owner, plugin, session, receipt, failed, scoped);
  };
}

// A successful draft write does not confirm a submission receipt, or vice versa.
function storageResult(owner: string, plugin: string, session: string,
  receipt: boolean, failed: boolean, scoped: boolean) {
  const old = risks.find(row => row.owner === owner && row.plugin === plugin && row.session === session);
  const kind = receipt ? 'receipt' : 'draft';
  if (!!old?.[kind] === failed) return;
  const row = { ...(old ?? { owner, plugin, session, scoped, receipt: false, draft: false }), [kind]: failed };
  risks = risks.filter(item => item !== old);
  if (row.receipt || row.draft) risks.push(row);
  listeners.forEach(fn => fn());
}
