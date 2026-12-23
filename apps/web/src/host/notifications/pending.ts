import { useLayoutEffect, useMemo } from 'react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { PendingNoticeDto } from '@/generated/PendingNoticeDto';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiNotificationPolicyDto } from '@/generated/UiNotificationPolicyDto';
import { localeRuntime, useI18n } from '@/i18n/localeRuntime';
import { principalPermission } from '../principalPermission';
import type { NotificationStore } from './store';
import { maxRecords, readPending, status } from './pendingSource';

type Client = Pick<PluginUiSdk['ui'],'onPendingNotice'|'refreshPendingNotices'|'showingPendingNotices'>;
type Handler = Parameters<NonNullable<Client['onPendingNotice']>>[0];
type Listener = { open: Handler; visible: Set<string>; signal: AbortSignal };
type Port = {
  clients: Map<string,Listener>;
  source?: { render: () => void; refresh: () => void };
};
const ports = new WeakMap<NotificationStore,Map<string,Port>>();
const views = new WeakMap<NonNullable<Client['onPendingNotice']>,(id:string)=>Client>();
const retryDelays = [2_000, 5_000, 15_000, 30_000];

/** Reconcile only currently authorized sources. A renderer is not required. */
export function refreshPendingNotifications(store: NotificationStore) {
  ports.get(store)?.forEach(port => port.source?.refresh());
}

/** The host supplies the view id. A guest never chooses the recipient of
 * a pending action or receives another view's callback, even in the same SDK. */
export function pendingViewClient(ui: Client, view: string): Client {
  return (ui.onPendingNotice && views.get(ui.onPendingNotice)?.(view)) || {};
}

function portFor(store: NotificationStore, plugin: string, generation: string) {
  let all = ports.get(store);
  if (!all) ports.set(store, all = new Map());
  const key = JSON.stringify([plugin,generation]);
  let port = all.get(key);
  if (!port) all.set(key,port = {clients:new Map()});
  const release = () => {
    if (!port.clients.size && !port.source && all.get(key) === port) all.delete(key);
  };
  return { port, release };
}

/** An SDK may expose only the current plugin's callback. Mounting or replacing
 * the callback never opens a record, dispatches a command or settles an item. */
export function pendingClient(store: NotificationStore | undefined, plugin: string,
  generation: string | undefined, signal: AbortSignal, view = ''): Client {
  if (!store || !generation) return {};
  let current: Listener | undefined;
  let port: Port | undefined;
  const client: Required<Client> = {
    onPendingNotice(open) {
      if (signal.aborted || typeof open !== 'function') return () => {};
      const { port: slot, release } = portFor(store,plugin,generation);
      port = slot;
      const owner = { open, signal, visible: new Set<string>() };
      slot.clients.set(view,owner);
      current = owner;
      slot.source?.render();
      function stop() {
        signal.removeEventListener('abort',stop);
        if (slot.clients.get(view) !== owner) return;
        slot.clients.delete(view);
        slot.source?.render();
        release();
      }
      signal.addEventListener('abort',stop,{ once:true });
      return stop;
    },
    showingPendingNotices(ids) {
      if (signal.aborted || !port || !current || port.clients.get(view) !== current || !Array.isArray(ids)) return;
      const visible = new Set<string>(ids.slice(0,maxRecords).filter(v=>typeof v === 'string' && v.length <= 510));
      if (current.visible.size === visible.size && [...visible].every(id=>current?.visible.has(id))) return;
      current.visible = visible;
      port.source?.render();
    },
    refreshPendingNotices() {
      if (!signal.aborted && current && port?.clients.get(view) === current) port.source?.refresh();
    },
  };
  if (!view) views.set(client.onPendingNotice,id=>pendingClient(store,plugin,generation,signal,id));
  return client;
}

function mount(store: NotificationStore, plugin: string, generation: string, policy: UiNotificationPolicyDto,
  canManage: boolean, navigate: (id:string) => void, locale: string, views: string[]) {
  const { port, release } = portFor(store,plugin,generation);
  const t = localeRuntime.translate.bind(localeRuntime);
  const date = new Intl.DateTimeFormat(locale,{month:'short',day:'numeric',hour:'2-digit',minute:'2-digit'});
  const lifetime = new AbortController();
  let channel = new AbortController();
  let publisher = store.connect(plugin,channel.signal);
  const rows = new Map<string,PendingNoticeDto>();
  const incomplete = 'pending-incomplete';
  const idFor = (id:string) => 'p:'+id;
  let request: AbortController | undefined;
  let timer: number | undefined;
  let retryTimer: number | undefined;
  let reloadHint: string | undefined;

  function render() {
    for (const row of rows.values()) {
      const label = t('notice.pendingRecord',{number:row.sequence});
      const reasonKey = 'notice.reason.'+plugin+'.'+row.reason;
      const reason = t(reasonKey);
      const view = row.view_id && views.includes(row.view_id) ? row.view_id : undefined;
      const listener = () => (view && port.clients.get(view)) || port.clients.get('');
      const bound = listener();
      const unavailable = reloadHint ?? t(view ? 'notice.pendingWaiting' :
        canManage ? 'notice.pendingUnavailable' : 'notice.pendingAdmin');
      publisher.publishNotice({
        kind:'action_required', id:idFor(row.id), reason:row.reason,
        title:reason === reasonKey ? t('notice.pendingTitle') : reason,
        detail:bound ? label : label+' · '+unavailable,
        context:row.created_at_ms == null ? undefined : date.format(row.created_at_ms),
        sessionId:row.session_id, viewId:row.view_id,
        suppressWhenVisible:bound?.visible.has(row.id) === true,
        action:bound ? { id:'open_record',label:t('notice.openRecord'),run:() => {
          if (bound.signal.aborted || bound !== listener() || rows.get(row.id) !== row) return;
          return bound.open(row.id,row.revision);
        }} : reloadHint ? undefined : view ? {label:t('notice.openPanel'),run:()=>navigate(view)}
          : canManage ? {label:t('notice.pendingOpen'), run:()=>navigate('host:plugins')} : undefined,
      });
    }
  }

  function failed() {
    publisher.publishNotice({ id:incomplete, title:t('notice.pendingIncomplete'),
      action:{label:t('notice.pendingRefresh'),run:scan} });
  }

  async function scan(attempt = 0) {
    if (lifetime.signal.aborted) return;
    window.clearTimeout(timer);
    window.clearTimeout(retryTimer);
    timer = undefined;
    request?.abort();
    const {signal} = request = new AbortController();
    const timeout = AbortSignal.timeout(60000);
    try {
      const {result,complete} = await readPending(plugin,generation,policy,AbortSignal.any([signal,timeout]));
      if (signal.aborted) return;
      // A full window of distinct records from one snapshot replaces the
      // previous window, even when more pages exist. A partial read cannot
      // evict known records. Leaving the window never implies resolution.
      if (complete || result.size === maxRecords) {
        for (const id of rows.keys()) if (!result.has(id)) {
          rows.delete(id);
          publisher.withdrawNotice(idFor(id),'removed');
        }
      }
      if (complete) publisher.withdrawNotice(incomplete);
      for (const [id,row] of result) {
        if (rows.size < maxRecords || rows.has(id)) {
          if ((rows.get(id)?.revision ?? -1) <= row.revision) rows.set(id,row);
        }
      }
      render();
      if (!complete) failed();
    } catch (err) {
      if (signal.aborted) return;
      const code = status(err);
      if (code === 401 || code === 403) {
        rows.clear();
        channel.abort();
        channel = new AbortController();
        publisher = store.connect(plugin,channel.signal);
      } else if (timeout.aborted || err instanceof TypeError || code === 408 || code === 429 ||
          (typeof code === 'number' && code >= 500 && code < 600)) {
        // Only rediscover records via GET. Never retry a stale cursor,
        // a malformed result or a plugin action on this timer.
        const delay = retryDelays[attempt];
        if (delay !== undefined) retryTimer = window.setTimeout(() => void scan(attempt + 1),delay);
      }
      failed();
    }
  }

  function refresh() {
    request?.abort();
    window.clearTimeout(retryTimer);
    if (timer === undefined) timer = window.setTimeout(()=>void scan(),100);
  }
  function online() { if (document.visibilityState !== 'hidden') refresh(); }
  port.source = { render, refresh };
  window.addEventListener('online',online);
  document.addEventListener('visibilitychange',online);
  queueMicrotask(()=>void scan());
  function stop() {
    lifetime.abort();
    window.clearTimeout(timer);
    window.clearTimeout(retryTimer);
    request?.abort();
    window.removeEventListener('online',online);
    document.removeEventListener('visibilitychange',online);
    channel.abort();
    port.source = undefined;
    release();
  }
  return {
    plugin, stop,
    updatePage(hint?: string) {
      if (reloadHint === hint) return;
      reloadHint = hint;
      render();
    },
  };
}

/** The host reads the authenticated plugin's declared GET source independently
 * of mounted UI, even if a package update has suspended its renderer. */
export function usePendingNotifications(assembly: UiAssemblyDto, principal: PrincipalDto | null,
  store: NotificationStore, navigate: (id: string) => void, pageUpdates?: readonly string[], profile?: string) {
  const { locale } = useI18n();
  const authority = JSON.stringify([principal?.tenant_id,principal?.project_id,principal?.user_id,
    principal?.auth_method,principal?.role,principal?.permissions.slice().sort()]);
  type Source = ReturnType<typeof mount>;
  const activeSources = useMemo(() => new Map<string,Source>(),[authority,store,navigate,locale]);
  useLayoutEffect(() => () => {
    activeSources.forEach(source => source.stop());
    activeSources.clear();
  },[activeSources]);
  useLayoutEffect(() => {
    const plans = new Map<string,()=>Source>();
    const manage = !!assembly.host_access?.can_manage_plugins;
    for (const [id,policy] of Object.entries(assembly.notification_policies ?? {})) {
      const version = assembly.plugin_generations?.[id];
      if (!version || !assembly.active_plugins.includes(id) || !policy.pending_source ||
          !policy.types.includes('action_required') || !policy.actions.includes('open_record') ||
          !policy.reasons.length || !principalPermission(principal,id+':read')) continue;
      const views = assembly.sandbox_plugins?.includes(id)
        ? assembly.views.filter(view => view.plugin_id === id).map(view => view.full_view_id) : [];
      // Ordinary notification consent is independent of this read authority.
      const key = JSON.stringify([id,version,policy.pending_source,policy.reasons,manage,views]);
      plans.set(key,()=>mount(store,id,version,policy,manage,navigate,locale,views));
    }
    // Keep known items and in-flight pagination when an unrelated plugin changes.
    for (const [key,source] of activeSources) if (!plans.has(key)) {
      source.stop();
      activeSources.delete(key);
    }
    for (const [key,start] of plans) if (!activeSources.has(key)) activeSources.set(key,start());
    // A retained page can only handle records from its own generation.
    // Changing its hint must not discard records or restart pagination.
    for (const source of activeSources.values()) {
      source.updatePage(pageUpdates?.includes(source.plugin) ? localeRuntime.translate(
        profile === 'desktop' ? 'plugin.ops.reloadWindow' : 'plugin.ops.reloadPage', {plugins:source.plugin},
      ) : undefined);
    }
  }, [activeSources,store,locale,navigate,assembly,principal,pageUpdates,profile]);
}
