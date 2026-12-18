import { useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import type { UiLeaseRequestDto } from '@/generated/UiLeaseRequestDto';
import { API_BASE, getHostAuthToken, HttpError, onHostAuthTokenChange, requestJson } from '@/services/httpBase';
import { resolveClientEntry } from './clientBootGraph';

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
  constructor(readonly plugin:string, readonly session:string|undefined, private entry:string,
    private readonly update:(state:Result)=>void) {
    this.scope = (session ? 'session-' : 'page-') + crypto.randomUUID();
  }

  private release(id:string) {
    if (getHostAuthToken() !== this.owner) return;
    return requestJson(root+'/'+encodeURIComponent(id), {...options,method:'DELETE',keepalive:true});
  }

  stop = () => {
    if (this.closed) return;
    this.closed = true;
    window.clearTimeout(this.timer);
    window.clearTimeout(this.expiry);
    if (this.lease) void this.release(this.lease.lease_id)?.catch(() => {});
  };

  wake = () => {
    if (document.hidden) return;
    if (this.deadline && Date.now() >= this.deadline) this.hide();
    if (Date.now()-this.renewed > 45_000) void this.refresh();
  };

  private hide = (missing=false) => {
    this.deadline=0;
    window.clearTimeout(this.expiry);
    if (!this.closed) this.update({error:Error('Session UI unavailable'),missing});
  };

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
      let result: UiLeaseDto | undefined;
      if (previous) {
        try {
          result = await requestJson<UiLeaseDto>(root+'/'+previous.lease_id+'/renew',
            {...options,signal:AbortSignal.timeout(15_000)});
          if (result.lease_id !== previous.lease_id || result.entry !== previous.entry) {
            throw Error('Unexpected session replacement');
          }
        } catch (error) {
          // Only a server-confirmed change of the session's binding permits
          // replacement. A denied or missing ticket is never an upgrade.
          if (!this.session || !(error instanceof HttpError && error.status === 409) || this.closed) throw error;
          window.clearTimeout(this.expiry);
          this.deadline=0;
          this.update({});
          await this.release(previous.lease_id);
          this.lease = undefined;
        }
      }
      if (this.closed) return;
      const request: UiLeaseRequestDto = { plugin_id:this.plugin, session_id:this.session,
        scope:this.scope, entry:this.entry };
      result ??= await requestJson<UiLeaseDto>(root,{...options,body:JSON.stringify(request),signal:AbortSignal.timeout(15_000)});
      if (this.closed) {
        void this.release(result.lease_id)?.catch(() => {});
        return;
      }
      if (result.scope !== this.scope || result.plugin_id !== this.plugin || !result.generation ||
          !Number.isSafeInteger(result.expires_at_ms) || result.expires_at_ms <= Date.now() ||
          !result.assembly.active_plugins.includes(this.plugin)) throw Error('Invalid session binding');
      resolveClientEntry(result.graph,this.plugin,result.entry,result.lease_id);
      if (previous?.generation !== result.generation || previous.lease_id !== result.lease_id) this.lease = result;
      this.renewed = Date.now();
      // A stalled renewal must not extend a grant. Retain the same lease ID
      // for recovery, but unmount the protected provider at the deadline.
      window.clearTimeout(this.expiry);
      this.deadline=Math.min(result.expires_at_ms,this.renewed+100_000);
      this.expiry=window.setTimeout(this.hide,this.deadline-this.renewed);
      this.update({lease:this.lease});
      this.timer = window.setTimeout(this.refresh,50_000);
    } catch (error) {
      if (this.closed) return;
      const transient = error instanceof TypeError || (error instanceof HttpError && error.status >= 500) ||
        (error instanceof DOMException && error.name === 'TimeoutError');
      if (!transient || !this.lease || Date.now()>=this.deadline) {
        this.hide(!!this.lease && error instanceof HttpError && error.status===404);
      }
      if (transient) this.timer = window.setTimeout(this.refresh,10_000);
    } finally {
      this.busy = false;
      if (this.queued) { this.queued=false; void this.refresh(); }
    }
  };
}

export function useSessionLease(plugin:string, entry:string|undefined, session:string|null, authority?:string, page=false) {
  const [attempt,restart] = useState(0);
  const owner = page ? undefined : session;
  const enabled = !!entry && (!!owner || page);
  const key = useMemo(() => ({plugin,owner,enabled,authority,attempt}),[plugin,owner,enabled,authority,attempt]);
  const [result,set] = useState<{key:typeof key; value:Result}>();
  const current = useRef<SessionLease | undefined>(undefined);
  useLayoutEffect(() => {
    if (!enabled || !entry) return;
    const item = new SessionLease(plugin,owner ?? undefined,entry,value => set({key,value}));
    current.current = item;
    const remove = onHostAuthTokenChange(() => {
      item.stop();
      set(undefined);
    });
    const leave = (event:PageTransitionEvent) => { if (!event.persisted) item.stop(); };
    window.addEventListener('pagehide',leave);
    document.addEventListener('visibilitychange',item.wake);
    queueMicrotask(() => void item.refresh());
    return () => {
      remove();
      window.removeEventListener('pagehide',leave);
      document.removeEventListener('visibilitychange',item.wake);
      item.stop();
      current.current = undefined;
    };
  }, [key]);
  useLayoutEffect(() => { if (entry) current.current?.publication(entry); }, [entry]);
  const state = result?.key === key ? result.value : undefined;
  return { ...state, retry: () => {
    // A missing ticket may mean a deleted session or a new incarnation.
    // Starting a fresh scope is an explicit action and carries no prior data.
    if (state?.missing) restart(n => n + 1);
    else void current.current?.refresh();
  }};
}
