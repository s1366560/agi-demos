import { useLayoutEffect, useState } from 'react';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiAssemblySlotDto } from '@/generated/UiAssemblySlotDto';
import type { UiLeaseBatchRenewItemDto } from '@/generated/UiLeaseBatchRenewItemDto';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import type { UiLeaseRequestDto } from '@/generated/UiLeaseRequestDto';
import { API_BASE, getHostAuthToken, HttpError, onHostAuthTokenChange, requestJson, setHostAuthToken, verifiedPrincipal } from '@/services/httpBase';
import { disposePluginUiSdk, type PluginUiSdk } from '../PluginUiSdk';
import { resolveClientEntry } from '../clientBootGraph';
import { isTransientLeaseError, leaseCoordinator } from '../leaseCoordinator';

export type SdkFactory = (id: string, lease?: UiLeaseDto) => PluginUiSdk;
type Ready = { lease: UiLeaseDto; sdk: PluginUiSdk };
type Snapshot = Ready | 'error' | 'layout-missing' | undefined;
type Listener = (value: Snapshot) => void;
const root = API_BASE + '/ui/leases';
const options = { credentials: 'same-origin', cache: 'no-store', redirect: 'error' } as const;
const instances = new Map<string, Panel>();
type Pin = { id: string; scope: string };
const retained = new Map<string, Pin>();
const marker = 'agistack.panel.lease.';

// Only the opaque ID is remembered. The server must authenticate the account
// and match the original scope before issuing a new resource ticket.
function recall(key: string, scope: string): Pin | undefined {
  const found = retained.get(key);
  if (found) return found;
  try {
    const id = sessionStorage.getItem(marker + scope);
    if (id) {
      const pin = {id, scope};
      retained.set(key, pin);
      return pin;
    }
  } catch { /* The in-memory map still covers a detached component. */ }
}

function remember(key: string, scope: string, id: string) {
  if (retained.get(key)?.id === id) return;
  retained.set(key, {id, scope});
  try { sessionStorage.setItem(marker + scope, id); } catch { /* Storage disabled. */ }
}

function forget(key: string, pin: Pin) {
  retained.delete(key);
  try { sessionStorage.removeItem(marker + pin.scope); } catch { /* Storage disabled. */ }
}
// A tab restored from shared browser storage can be open in several windows.
// The desktop bridge has a single window and keeps layouts across restarts.
function windowScope() {
  if (window.agistackDesktop) return 'desktop';
  const key = 'agistack.panel.window';
  const fresh = crypto.getRandomValues(new Uint32Array(4)).join('-');
  try {
    const saved = sessionStorage.getItem(key);
    if (saved) return saved;
    sessionStorage.setItem(key, fresh);
  } catch { /* Storage unavailable: keep this binding for the document lifetime. */ }
  return fresh;
}
const windowId = windowScope();
const keyOf = (entry: string, session: string | null, tab: string) => {
  const p = verifiedPrincipal();
  return JSON.stringify([windowId, p?.tenant_id, p?.project_id, p?.user_id, p?.role, entry, session, tab]);
};

export function isPanelLayout(name: string) {
  return name === 'workspace.rightbar' || name === 'workspace.bottom';
}

export function leasedPanel(slot: UiAssemblySlotDto, parallel?: readonly string[]) {
  return slot.renderer === 'client_module' && parallel?.includes(slot.plugin_id) &&
    (isPanelLayout(slot.slot) || slot.slot === 'rightbar.tab.body' || slot.slot === 'rightbar.tab.title');
}

export function boundSlot(lease: UiLeaseDto, item: UiAssemblySlotDto) {
  if (lease.plugin_id !== item.plugin_id) return;
  const slot = lease.assembly.slots.find(row =>
    row.plugin_id === lease.plugin_id && row.id === item.id && row.slot === item.slot);
  if (!slot?.entry || slot.renderer !== 'client_module' || !slot.module_url?.endsWith('/' + slot.entry)) return;
  try {
    resolveClientEntry(lease.graph, item.plugin_id, slot.module_url, lease.lease_id);
    return slot;
  } catch { return; }
}

async function scopeId(key: string) {
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(key));
  return 'tab-' + Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, '0')).join('');
}

function release(id: string) {
  // If the browser goes offline the server still expires the outstanding lease.
  void requestJson(root + '/' + encodeURIComponent(id), { ...options, method: 'DELETE' }).catch(() => {});
}

/** Body and title share a binding. Losing the last React subscriber stops
 * timers and disposes its SDK, but only a real tab close releases server state. */
class Panel {
  readonly listeners = new Set<Listener>();
  private snapshot: Snapshot;
  private original?: UiLeaseDto;
  private scope?: string;
  private timer?: number;
  private running = false;
  private last = 0;
  private closed = false;
  private disposed = false;
  private pending?: AbortController;
  private registeredLeaseId?: string;
  private unregisterLease?: () => void;

  constructor(readonly key: string, private slot: UiAssemblySlotDto, private makeSdk: SdkFactory) {}

  private notify(value: Snapshot) {
    if (this.snapshot === value) return;
    if (typeof this.snapshot === 'object') disposePluginUiSdk(this.snapshot.sdk);
    this.snapshot = value;
    this.listeners.forEach(fn => fn(value));
  }

  private detachCoordinator() {
    this.unregisterLease?.();
    this.unregisterLease = undefined;
    this.registeredLeaseId = undefined;
  }

  private registerWithCoordinator(leaseId: string) {
    if (this.disposed) return;
    if (this.registeredLeaseId === leaseId) {
      leaseCoordinator.markRenewed(leaseId);
      return;
    }
    this.detachCoordinator();
    this.registeredLeaseId = leaseId;
    this.unregisterLease = leaseCoordinator.register({
      leaseId,
      onRenewed: (item) => this.handleBatchItem(item),
      onTransientError: () => this.handleTransientError(),
      onWakeGraceExpired: () => this.handleWakeGraceExpired(),
      isStaleAt: (now) => now - this.last > 45_000,
    });
  }

  private handleBatchItem(item: UiLeaseBatchRenewItemDto) {
    if (this.disposed || !this.original || this.original.lease_id !== item.lease_id) return;
    const id = this.slot.plugin_id;
    const scope = this.scope;
    if (item.status === 200 && item.lease && scope) {
      const lease = item.lease;
      const expected = recall(this.key, scope)?.id;
      try {
        if ((expected && lease.lease_id !== expected) || lease.scope !== scope || lease.plugin_id !== id ||
            !lease.generation || !lease.assembly.active_plugins.includes(id) ||
            lease.lease_id !== this.original.lease_id || lease.entry !== this.original.entry) {
          throw Error('Unexpected panel owner');
        }
        resolveClientEntry(lease.graph, id, lease.entry, lease.lease_id);
      } catch {
        this.detachCoordinator();
        this.notify('error');
        return;
      }
      const previous = this.original;
      remember(this.key, scope, lease.lease_id);
      this.original = lease;
      this.last = Date.now();
      if (typeof this.snapshot !== 'object' || previous.generation !== lease.generation) {
        this.notify({ lease, sdk: this.makeSdk(id, lease) });
      }
      return;
    }
    this.detachCoordinator();
    const missing = isPanelLayout(this.slot.slot) && retained.has(this.key) && item.status === 404;
    this.notify(missing ? 'layout-missing' : 'error');
  }

  private handleTransientError() {
    if (this.disposed || leaseCoordinator.isRecovering()) return;
    if (Date.now() - this.last > 100_000) {
      this.notify('error');
    }
  }

  private handleWakeGraceExpired() {
    if (this.disposed) return;
    if (Date.now() - this.last > 100_000) {
      this.notify('error');
    }
  }

  subscribe(fn: Listener) {
    this.listeners.add(fn);
    fn(this.snapshot);
    if (this.listeners.size === 1) {
      void this.refresh();
    }
    return () => {
      this.listeners.delete(fn);
      queueMicrotask(() => {
        if (!this.listeners.size && instances.get(this.key) === this) this.dispose(false);
      });
    };
  }

  dispose(closing: boolean) {
    this.closed = closing;
    this.disposed = true;
    instances.delete(this.key);
    this.detachCoordinator();
    if (!closing) this.pending?.abort();
    window.clearTimeout(this.timer);
    this.notify(undefined);
  }

  refresh = async () => {
    if (this.running || this.disposed) return;
    window.clearTimeout(this.timer);
    this.running = true;
    const signal = (this.pending = new AbortController()).signal;
    // An error disposes the SDK, never the binding. A retry must still renew
    // the original lease, even after a 403 or 404.
    const previous = this.original;
    let scheduleRetry = false;
    try {
      const scope = await scopeId(this.key);
      if (this.disposed) return;
      this.scope = scope;
      const id = this.slot.plugin_id;
      const expected = recall(this.key, scope)?.id;
      const body: UiLeaseRequestDto = {
        plugin_id: id, entry: this.slot.module_url!, scope,
        ...(expected && {expected_lease_id:expected}),
      };
      const lease = await requestJson<UiLeaseDto>(
        previous ? root + '/' + previous.lease_id + '/renew' : root, {
          ...options, signal, method: 'POST',
          body: previous ? undefined : JSON.stringify(body),
        });
      if ((expected && lease.lease_id !== expected) || lease.scope !== scope || lease.plugin_id !== id || !lease.generation ||
          !lease.assembly.active_plugins.includes(id)) throw Error('Unexpected panel owner');
      resolveClientEntry(lease.graph, id, lease.entry, lease.lease_id);
      if (this.closed) {
        if (!previous) release(lease.lease_id);
        return;
      }
      if (this.disposed) return;
      if (previous && (previous.lease_id !== lease.lease_id || previous.entry !== lease.entry)) {
        throw Error('Unexpected lease change');
      }
      remember(this.key, scope, lease.lease_id);
      this.original = lease;
      this.last = Date.now();
      this.registerWithCoordinator(lease.lease_id);
      if (typeof this.snapshot !== 'object' || previous?.generation !== lease.generation) {
        this.notify({ lease, sdk: this.makeSdk(id, lease) });
      }
    } catch (error) {
      if (this.disposed) return;
      const transient = isTransientLeaseError(error);
      if (!transient) {
        this.detachCoordinator();
      }
      if (!previous || !transient || (!leaseCoordinator.isRecovering() && Date.now() - this.last > 100_000)) {
        const missing = isPanelLayout(this.slot.slot) && retained.has(this.key) &&
          error instanceof HttpError && error.status === 404;
        this.notify(missing ? 'layout-missing' : 'error');
      }
      if (!this.original) scheduleRetry = true;
    } finally {
      this.running = false;
      if (!this.disposed && scheduleRetry) this.timer = window.setTimeout(this.refresh, 10_000);
    }
  };
}

export function closePanel(entry: string, session: string | null, tab: string) {
  const key = keyOf(entry, session, tab);
  instances.get(key)?.dispose(true);
  const remove = (pin?: Pin) => {
    if (!pin) return;
    forget(key, pin);
    release(pin.id);
  };
  const known = retained.get(key);
  if (known) return remove(known);
  // Inactive tabs may not have mounted at all after a reload.
  const owner = getHostAuthToken();
  void scopeId(key).then(scope => {
    if (owner === getHostAuthToken() && !instances.has(key)) remove(recall(key, scope));
  }).catch(() => {});
}

// Only an authoritative removal ends a layout. A new revision, a failed
// renewal or temporarily missing UI permission must keep its original pin.
export function releaseDisabledLayouts(previous: Pick<UiAssemblyDto,'slots'|'active_plugins'|'parallel_plugins'>,
  active: readonly string[]) {
  for (const slot of previous.slots) {
    if (!isPanelLayout(slot.slot) || !leasedPanel(slot, previous.parallel_plugins)) continue;
    if (previous.active_plugins.includes(slot.plugin_id) && !active.includes(slot.plugin_id)) {
      closePanel(slot.plugin_id + ':' + slot.id, null, 'layout');
    }
  }
}

export async function releaseLayout(entry: string) {
  const key = keyOf(entry, null, 'layout');
  const pin = retained.get(key);
  if (!pin) throw Error('Layout is unavailable');
  try {
    await requestJson(root + '/' + encodeURIComponent(pin.id), { ...options, method:'DELETE' });
  } catch (error) {
    if (!(error instanceof HttpError && error.status === 404)) throw error;
  }
  if (retained.get(key) !== pin) throw Error('Layout changed');
  forget(key, pin);
  instances.get(key)?.dispose(true);
}

onHostAuthTokenChange(() => {
  for (const panel of instances.values()) panel.dispose(false);
  retained.clear();
});

export function usePanelLease(slot: UiAssemblySlotDto, session: string | null, tab: string, makeSdk: SdkFactory) {
  const key = keyOf(slot.plugin_id + ':' + slot.id, session, tab);
  const [state, set] = useState<{key: string; value: Snapshot}>();
  useLayoutEffect(() => {
    if (!tab) return;
    const panel = instances.get(key) ?? new Panel(key, slot, makeSdk);
    instances.set(key, panel);
    return panel.subscribe(value => set({key, value}));
  }, [key, slot, makeSdk, tab]);
  return {
    current: state?.key === key ? state.value : undefined,
    retry: () => void instances.get(key)?.refresh(),
  };
}

export async function signOut() {
  const owner = getHostAuthToken();
  if (!owner) return;
  try {
    await requestJson(root + '/logout', { ...options, method: 'POST', signal: AbortSignal.timeout(5000) });
  } finally {
    if (owner === getHostAuthToken()) {
      try {
        for (const key of Object.keys(sessionStorage)) if (key.startsWith(marker)) sessionStorage.removeItem(key);
      } catch { /* Storage disabled. */ }
      setHostAuthToken(null);
      window.dispatchEvent(new Event('agistack:login-required'));
    }
  }
}
