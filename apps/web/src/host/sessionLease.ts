import { useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { UiLeaseBatchRenewItemDto } from '@/generated/UiLeaseBatchRenewItemDto';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import type { UiLeaseRequestDto } from '@/generated/UiLeaseRequestDto';
import { API_BASE, getHostAuthToken, HttpError, onHostAuthTokenChange, requestJson } from '@/services/httpBase';
import { resolveClientEntry } from './clientBootGraph';
import { isTransientLeaseError, leaseCoordinator } from './leaseCoordinator';

const root = API_BASE + '/ui/leases';
const options = {method:'POST',credentials:'same-origin',cache:'no-store',redirect:'error'} as const;
type Result = { lease?:UiLeaseDto; error?:Error; missing?:boolean };

/** Page providers keep one ticket across session changes. For session packages
 * the persistent work item chooses the artifact again on each activation. */
class SessionLease {
  private readonly scope:string;
  private readonly owner = getHostAuthToken();
  private lease?:UiLeaseDto;
  private timer?:number;
  private expiry?:number;
  private deadline=0;
  private closed = false;
  private busy = false;
  private queued = false;
  private renewed = 0;
  private deferredExpiry = false;
  private registeredLeaseId?: string;
  private unregisterLease?: () => void;

  constructor(readonly plugin:string, readonly session:string|undefined, private entry:string,
    private readonly update:(state:Result)=>void) {
    this.scope = (session ? 'session-' : 'page-') + crypto.randomUUID();
  }

  private release(id:string) {
    if (getHostAuthToken() !== this.owner) return;
    return requestJson(root+'/'+encodeURIComponent(id), {...options,method:'DELETE',keepalive:true});
  }

  private detachCoordinator() {
    this.unregisterLease?.();
    this.unregisterLease = undefined;
    this.registeredLeaseId = undefined;
  }

  private registerWithCoordinator(leaseId: string) {
    if (this.closed) return;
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
      isStaleAt: (now) =>
        now - this.renewed > 45_000 ||
        this.deferredExpiry ||
        (this.deadline > 0 && now >= this.deadline),
    });
  }

  stop = () => {
    if (this.closed) return;
    this.closed = true;
    this.detachCoordinator();
    window.clearTimeout(this.timer);
    window.clearTimeout(this.expiry);
    if (this.lease) void this.release(this.lease.lease_id)?.catch(() => {});
  };

  private onExpiryTimer = () => {
    if (this.closed) return;
    if ((typeof document !== 'undefined' && document.hidden) || leaseCoordinator.isRecovering()) {
      this.deferredExpiry = true;
      return;
    }
    this.hide(false);
  };

  private hide = (missing=false) => {
    this.deadline=0;
    this.deferredExpiry = false;
    window.clearTimeout(this.expiry);
    if (!this.closed) this.update({error:Error('Session UI unavailable'),missing});
  };

  private validateLease(result: UiLeaseDto, previous?: UiLeaseDto) {
    if (previous && (result.lease_id !== previous.lease_id || result.entry !== previous.entry)) {
      throw Error('Unexpected session replacement');
    }
    if (result.scope !== this.scope || result.plugin_id !== this.plugin || !result.generation ||
        !Number.isSafeInteger(result.expires_at_ms) || result.expires_at_ms <= Date.now() ||
        !result.assembly.active_plugins.includes(this.plugin)) {
      throw Error('Invalid session binding');
    }
    resolveClientEntry(result.graph,this.plugin,result.entry,result.lease_id);
  }

  private applyLease(result: UiLeaseDto) {
    const previous = this.lease;
    if (previous?.generation !== result.generation || previous.lease_id !== result.lease_id) {
      this.lease = result;
    }
    this.renewed = Date.now();
    this.deferredExpiry = false;
    // A stalled renewal must not extend a grant. Retain the same lease ID
    // for recovery, but unmount the protected provider at the deadline.
    window.clearTimeout(this.expiry);
    this.deadline=Math.min(result.expires_at_ms,this.renewed+100_000);
    this.expiry=window.setTimeout(this.onExpiryTimer,Math.max(0,this.deadline-this.renewed));
    if (this.lease) this.registerWithCoordinator(this.lease.lease_id);
    this.update({lease:this.lease});
  }

  private handleBatchItem(item: UiLeaseBatchRenewItemDto) {
    if (this.closed || !this.lease || this.lease.lease_id !== item.lease_id) return;
    if (item.status === 200 && item.lease) {
      try {
        this.validateLease(item.lease, this.lease);
        this.applyLease(item.lease);
      } catch {
        this.detachCoordinator();
        this.hide(false);
      }
      return;
    }
    if (item.status === 409 && this.session) {
      void this.replaceSupersededLease(this.lease);
      return;
    }
    this.detachCoordinator();
    this.hide(item.status === 404);
  }

  private handleTransientError() {
    if (this.closed || leaseCoordinator.isRecovering()) return;
    if (!this.lease || (this.deadline > 0 && Date.now() >= this.deadline)) {
      this.hide(false);
    }
  }

  private handleWakeGraceExpired() {
    if (this.closed) return;
    if (this.deferredExpiry || (this.deadline > 0 && Date.now() >= this.deadline)) {
      this.hide(false);
    }
  }

  private async replaceSupersededLease(previous: UiLeaseDto) {
    if (this.closed || this.lease !== previous) return;
    if (this.busy) { this.queued = true; return; }
    this.busy = true;
    window.clearTimeout(this.timer);
    try {
      this.detachCoordinator();
      window.clearTimeout(this.expiry);
      this.deadline = 0;
      this.deferredExpiry = false;
      this.update({});
      await this.release(previous.lease_id);
      this.lease = undefined;
      if (this.closed) return;
      await this.acquireFreshLease();
    } catch (error) {
      this.handleRefreshFailure(error);
    } finally {
      this.busy = false;
      if (this.queued) { this.queued = false; void this.refresh(); }
    }
  }

  private async acquireFreshLease() {
    const request: UiLeaseRequestDto = { plugin_id:this.plugin, session_id:this.session,
      scope:this.scope, entry:this.entry };
    const result = await requestJson<UiLeaseDto>(root,{...options,body:JSON.stringify(request),signal:AbortSignal.timeout(15_000)});
    if (this.closed) {
      void this.release(result.lease_id)?.catch(() => {});
      return;
    }
    this.validateLease(result);
    this.applyLease(result);
  }

  private handleRefreshFailure(error: unknown) {
    if (this.closed) return;
    const transient = isTransientLeaseError(error);
    if (!transient) {
      this.detachCoordinator();
    }
    if (!transient || !this.lease || (!leaseCoordinator.isRecovering() && Date.now() >= this.deadline)) {
      this.hide(!!this.lease && error instanceof HttpError && error.status === 404);
    }
    if (transient && !this.lease) {
      this.timer = window.setTimeout(this.refresh, 10_000);
    }
  }

  publication(entry:string) {
    if (this.entry === entry) return;
    this.entry = entry;
    void this.refresh();
  }

  refresh = async () => {
    if (this.closed) return;
    if (this.busy) { this.queued = true; return; }
    this.busy = true;
    window.clearTimeout(this.timer);
    try {
      const previous = this.lease;
      if (previous) {
        try {
          const result = await requestJson<UiLeaseDto>(root+'/'+previous.lease_id+'/renew',
            {...options,signal:AbortSignal.timeout(15_000)});
          if (this.closed) return;
          this.validateLease(result, previous);
          this.applyLease(result);
          return;
        } catch (error) {
          // Only a server-confirmed change of the session's binding permits
          // replacement. A denied or missing ticket is never an upgrade.
          if (!this.session || !(error instanceof HttpError && error.status === 409) || this.closed) throw error;
          this.detachCoordinator();
          window.clearTimeout(this.expiry);
          this.deadline=0;
          this.deferredExpiry = false;
          this.update({});
          await this.release(previous.lease_id);
          this.lease = undefined;
        }
      }
      if (this.closed) return;
      await this.acquireFreshLease();
    } catch (error) {
      this.handleRefreshFailure(error);
    } finally {
      this.busy = false;
      if (this.queued) { this.queued=false; void this.refresh(); }
    }
  };
}

/** Use the same renewal, account invalidation and unload rules for fixed
 * providers and for a variable number of pages discovered in the assembly. */
export function watchUiLease(plugin: string, owner: string | undefined, entry: string, update: (value: Result) => void) {
  let missing = false;
  let closed = false;
  const create = () => new SessionLease(plugin, owner, entry, value => {
    missing = value.missing === true;
    update(value);
  });
  let item = create();
  const stop = () => {
    closed = true;
    item.stop();
  };
  const remove = onHostAuthTokenChange(() => {
    stop();
    update({});
  });
  const leave = (event: PageTransitionEvent) => { if (!event.persisted) stop(); };
  window.addEventListener('pagehide', leave);
  queueMicrotask(() => void item.refresh());
  return {
    retry: () => {
      if (closed) return;
      // A missing ticket may refer to a deleted session or a new incarnation.
      // Only an explicit retry starts a fresh scope against the latest publication.
      if (missing) {
        item.stop();
        missing = false;
        update({});
        item = create();
      }
      void item.refresh();
    },
    publication: (url: string) => {
      entry = url;
      item.publication(url);
    },
    stop: () => {
      remove();
      window.removeEventListener('pagehide', leave);
      stop();
    },
  };
}

export function useSessionLease(plugin:string, entry:string|undefined, session:string|null, authority?:string, page=false) {
  const owner = page ? undefined : session;
  const enabled = !!entry && (!!owner || page);
  const key = useMemo(() => ({plugin,owner,enabled,authority}),[plugin,owner,enabled,authority]);
  const [result,set] = useState<{key:typeof key; value:Result}>();
  const current = useRef<ReturnType<typeof watchUiLease> | undefined>(undefined);
  useLayoutEffect(() => {
    if (!enabled || !entry) return;
    const item = watchUiLease(plugin,owner ?? undefined,entry,value => set({key,value}));
    current.current = item;
    return () => {
      item.stop();
      current.current = undefined;
    };
  }, [key]);
  useLayoutEffect(() => { if (entry) current.current?.publication(entry); }, [entry]);
  const state = result?.key === key ? result.value : undefined;
  return { ...state, retry: () => current.current?.retry() };
}
