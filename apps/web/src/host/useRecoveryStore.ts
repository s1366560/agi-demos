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
const drafts = new Map<string, string>();
const observers = new Map<string, Set<(id: string) => void>>();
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
  async function apply(change?: Update) {
    const receipt = !!change && 'put' in change;
    const failed = () => {
      if (owner && session && change && 'draft' in change) drafts.set(key, change.draft);
      if (receipt || (owner && session)) {
        window.dispatchEvent(new CustomEvent('agistack:draft-unavailable', {detail: {receipt}}));
      }
      return {saved: false, data: {draft: drafts.get(key) ?? '', operations: [] as LocalOperation[]}};
    };
    if (!owner || !session) return failed();
    const task = (pending.get(key) ?? Promise.resolve()).then(async () => {
      try {
        // Never manufacture or queue a submission receipt in volatile storage.
        // Retry the real store on every interaction, including after an IPC failure.
        const data = await transact(key, change);
        if (change && 'put' in change && !data.operations.some(op => op.id === change.put.id)) return failed();
        if (change && ('draft' in change || ('put' in change && change.clearMatchingDraft &&
            drafts.get(key)?.trim() === change.put.text?.trim()))) drafts.delete(key);
        return {saved:true, data: drafts.has(key) ? {...data, draft:drafts.get(key)!} : data};
      } catch {
        database = undefined;
        return failed();
      }
    });
    pending.set(key, task);
    try { return await task; }
    finally { if (pending.get(key) === task) pending.delete(key); }
  }
  return {
    load: async () => (await apply()).data,
    saveDraft: async (draft: string) => { await apply({draft}); },
    remember: async (put: LocalOperation, clearMatchingDraft = false) =>
      (await apply({put,clearMatchingDraft})).saved,
    onForget: (callback: (id: string) => void) => {
      const listeners = observers.get(key) ?? new Set();
      observers.set(key,listeners);
      listeners.add(callback);
      return () => {
        listeners.delete(callback);
        if (!listeners.size) observers.delete(key);
      };
    },
    forget: async (remove: string) => {
      observers.get(key)?.forEach(listener => listener(remove));
      return (await apply({remove})).saved;
    },
  };
}
export function useRecoveryStore(plugin: string, session: string) {
  const owner = useContext(RecoveryOwner);
  return useMemo(() => recoveryStore(owner, plugin, session), [owner, plugin, session]);
}
