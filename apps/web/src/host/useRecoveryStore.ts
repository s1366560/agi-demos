import { createContext, useContext, useMemo } from 'react';

// Local UI state only. No token, tool arguments or attachment bytes.
export interface LocalOperation {
  id: string;
  kind: string;
  text?: string;
  reply?: string;
  attachmentIds?: string[];
  mentions?: string[];
  preset?: string | null;
  turn?: number;
}
export const RecoveryOwner = createContext('');
export interface LocalRecovery { draft: string; operations: LocalOperation[] }
const empty = (): LocalRecovery => ({ draft: '', operations: [] });
type Update = { draft: string } | { put: LocalOperation; clearMatchingDraft: boolean } | { remove: string };
const volatile = new Map<string, LocalRecovery>();
const pending = new Map<string, Promise<unknown>>();
let database: Promise<IDBDatabase> | undefined;

function openDb(): Promise<IDBDatabase> {
  return database ??= new Promise((resolve, reject) => {
    const req = indexedDB.open('agistack-user-recovery', 1);
    req.onupgradeneeded = () => req.result.createObjectStore('drafts');
    req.onsuccess = () => {
      const db = req.result;
      db.onversionchange = () => { db.close(); database = undefined; };
      resolve(db);
    };
    req.onerror = () => reject(req.error);
    req.onblocked = () => reject(new Error('storage busy'));
  });
}
function update(current: LocalRecovery, change?: Update): LocalRecovery {
  if (!change) return current;
  if ('draft' in change) return { ...current, draft: change.draft };
  const id = 'put' in change ? change.put.id : change.remove;
  const operations = current.operations.filter(op => op.id !== id);
  if ('put' in change) operations.push(change.put);
  const clear = 'put' in change && change.clearMatchingDraft &&
    change.put.text !== undefined && current.draft.trim() === change.put.text.trim();
  return { draft: clear ? '' : current.draft, operations };
}
async function transact(key: string, change?: Update): Promise<LocalRecovery> {
  if (window.agistackDesktop?.recovery) {
    return window.agistackDesktop.recovery(key, change);
  }
  if (!globalThis.indexedDB) throw new Error('storage unavailable');
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction('drafts', change ? 'readwrite' : 'readonly');
    const entries = tx.objectStore('drafts');
    const read = entries.get(key);
    let next: LocalRecovery;
    read.onsuccess = () => {
      next = update(read.result ?? empty(), change);
      if (change) {
        if (next.operations.length || next.draft) entries.put(next, key);
        else entries.delete(key);
      }
    };
    tx.oncomplete = () => resolve(next);
    tx.onabort = tx.onerror = () => reject(tx.error);
  });
}

export function recoveryStore(owner: string, plugin: string, session: string) {
  const key = JSON.stringify([owner, plugin, session]);
  function apply(change?: Update): Promise<LocalRecovery> {
    if (!owner || !session) return Promise.resolve(empty());
    const task = (pending.get(key) ?? Promise.resolve()).then(async () => {
      if (!volatile.has(key)) {
        try { return await transact(key, change); }
        catch {
          window.dispatchEvent(new Event('agistack:draft-unavailable'));
        }
      }
      const next = update(volatile.get(key) ?? empty(), change);
      volatile.set(key, next);
      return next;
    });
    pending.set(key, task);
    void task.finally(() => { if (pending.get(key) === task) pending.delete(key); });
    return task;
  }
  return {
    load: () => apply(),
    saveDraft: async (draft: string) => { await apply({draft}); },
    remember: async (put: LocalOperation, clearMatchingDraft = false) => { await apply({put,clearMatchingDraft}); },
    forget: async (remove: string) => { await apply({remove}); },
  };
}
export function useRecoveryStore(plugin: string, session: string) {
  const owner = useContext(RecoveryOwner);
  return useMemo(() => recoveryStore(owner, plugin, session), [owner, plugin, session]);
}
