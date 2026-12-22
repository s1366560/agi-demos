import { useLayoutEffect, useMemo, useSyncExternalStore } from 'react';

import type { NotificationPreferenceDto } from '@/generated/NotificationPreferenceDto';
import type { NotificationPreferencesDto } from '@/generated/NotificationPreferencesDto';
import type { UpdateNotificationPreferenceRequest } from '@/generated/UpdateNotificationPreferenceRequest';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import { API_BASE, HttpError, requestJson } from '@/services/httpBase';

const endpoint = API_BASE + '/auth/me/notification-preferences';
type Issue = 'unavailable' | 'pending' | 'conflict' | 'denied';
type Snapshot = {
  rows?: ReadonlyMap<string, NotificationPreferenceDto>;
  pending: ReadonlySet<string>;
  denied: ReadonlySet<string>;
  issue?: Issue;
  saving: boolean;
};

// One owner per sign-in. Desktop uses the local host identity store, so a new
// loopback port never changes the preferences key. No browser storage or notice
// contents participate in synchronization.
class PreferenceSession {
  private subscribers = new Set<() => void>();
  private granted = new Set<string>();
  private denied = new Set<string>();
  private pending = new Map<string, UpdateNotificationPreferenceRequest>();
  private active?: AbortController;
  private snapshot: Snapshot = { pending: new Set(), denied: this.denied, saving: false };

  constructor(
    private tenantId: string,
    private userId: string,
    private desktop: boolean,
  ) {}

  subscribe = (fn: () => void) => {
    this.subscribers.add(fn);
    return () => { this.subscribers.delete(fn); };
  };
  read = () => this.snapshot;

  start(ids: string[]) {
    this.granted = new Set(ids);
    for (const id of this.denied) {
      if (!this.granted.has(id)) {
        this.denied = new Set(this.denied);
        this.denied.delete(id);
      }
    }
    for (const id of this.pending.keys()) {
      if (!this.granted.has(id)) this.pending.delete(id);
    }
    if (!this.tenantId || !this.userId || !ids.length) {
      this.publish(undefined, false);
      return;
    }
    const rows = this.snapshot.rows;
    if (rows && [...rows.keys()].some(id => !this.granted.has(id))) {
      this.publish(new Map([...rows].filter(([id]) => this.granted.has(id))), false);
    }
    this.retry();
    window.addEventListener('focus', this.retry);
    window.addEventListener('online', this.retry);
    window.addEventListener('agistack:identity-ok', this.retry);
    const timer = this.desktop ? undefined : window.setInterval(this.retry, 30_000);
    return () => {
      this.granted.clear();
      this.active?.abort();
      this.active = undefined;
      window.clearInterval(timer);
      window.removeEventListener('focus', this.retry);
      window.removeEventListener('online', this.retry);
      window.removeEventListener('agistack:identity-ok', this.retry);
    };
  }

  private publish(rows: Snapshot['rows'], saving: boolean, issue?: Issue) {
    if (!this.pending.size && !this.snapshot.pending.size && this.snapshot.denied === this.denied && this.snapshot.issue === issue &&
      this.snapshot.saving === saving && this.snapshot.rows === rows) return;
    this.snapshot = { rows, pending: new Set(this.pending.keys()), denied: this.denied, issue, saving };
    this.subscribers.forEach(fn => fn());
  }

  setEnabled = (id: string, enabled: boolean) => {
    const rows = this.snapshot.rows;
    if (!rows || !this.granted.has(id) || this.denied.has(id) || this.snapshot.saving || this.pending.has(id)) return;
    const old = rows.get(id);
    if (!old || enabled === old.enabled) return;
    this.pending.set(id, {
      expected_user_id: this.userId, expected_tenant_id: this.tenantId,
      expected_revision: old.revision, plugin_id: id, enabled,
    });
    // Interrupt a background read. The write is conditional on the displayed revision.
    this.active?.abort();
    void this.sync(this.pending.size > 1);
  };

  retry = () => {
    if (!this.active && this.granted.size) void this.sync(true);
  };

  // A revoke and re-grant can collapse into a single assembly update. Only
  // trust a read started after the denial. Drop any old personal default
  // until the fresh preferences arrive, without replaying the rejected PUT.
  beginGrantCheck = () => {
    const denied = this.denied;
    return (assembly: UiAssemblyDto) => {
      if (!denied.size || denied !== this.denied || this.active) return;
      const restored = [...denied].filter(id => {
        const policy = assembly.notification_policies?.[id];
        return this.granted.has(id) && policy?.granted && policy.types.includes('notice');
      });
      if (!restored.length) return;
      const rows = new Map(this.snapshot.rows);
      this.denied = new Set(denied);
      for (const id of restored) {
        this.denied.delete(id);
        rows.delete(id);
      }
      this.publish(rows, false, this.denied.size ? 'denied' : undefined);
      this.retry();
    };
  };

  private async request(owner: AbortController, change?: UpdateNotificationPreferenceRequest) {
    const snapshot = await requestJson<NotificationPreferencesDto>(endpoint, {
      method: change ? 'PUT' : 'GET',
      body: change && JSON.stringify(change),
      cache: 'no-store',
      redirect: 'error',
      signal: AbortSignal.any([owner.signal, AbortSignal.timeout(10_000)]),
    });
    owner.signal.throwIfAborted();
    if (snapshot.user_id !== this.userId || snapshot.tenant_id !== this.tenantId ||
        !Array.isArray(snapshot.preferences)) throw Error('Invalid preference scope');
    const rows = new Map<string, NotificationPreferenceDto>();
    for (const row of snapshot.preferences) {
      if (!row?.plugin_id || typeof row.plugin_id !== 'string' || typeof row.enabled !== 'boolean' ||
          !Number.isSafeInteger(row.revision) || row.revision < 1 || rows.has(row.plugin_id)) {
        throw Error('Invalid preference');
      }
      rows.set(row.plugin_id, row);
    }
    // Materialize defaults only for the grants covered by this read. A new
    // grant must not inherit an implicit "on" from an older assembly.
    const active = new Map([...this.granted].map(id => [
      id, rows.get(id) ?? { plugin_id: id, enabled: true, revision: 0 },
    ]));
    const previous = this.snapshot.rows;
    if (previous && active.size === previous.size && [...active.values()].every(row =>
      previous.get(row.plugin_id)?.revision === row.revision && previous.get(row.plugin_id)?.enabled === row.enabled)) {
      return previous;
    }
    return active;
  }

  private async sync(refresh: boolean) {
    const owner = this.active = new AbortController();
    let rows = this.snapshot.rows;
    let issue: Issue | undefined;
    if (this.pending.size) this.publish(rows, true);
    try {
      // A reconnect must first observe whether another device already saved
      // this change, or changed the same switch again while we were offline.
      if (refresh) rows = await this.request(owner);
      owner.signal.throwIfAborted();
      for (const [id, change] of this.pending) {
        const remote = rows?.get(id);
        if ((remote?.revision ?? 0) !== change.expected_revision) {
          this.pending.delete(id);
          if (remote?.enabled !== change.enabled) issue = 'conflict';
          continue;
        }
        try {
          rows = await this.request(owner, change);
          owner.signal.throwIfAborted();
          this.pending.delete(id);
          if (rows.get(id)?.enabled !== change.enabled) issue = 'conflict';
        } catch (error) {
          owner.signal.throwIfAborted();
          if (!(error instanceof HttpError) || ![403, 409].includes(error.status)) throw error;
          // An explicit server denial wins over a stale assembly until the
          // host has revoked and reauthorized this particular plugin.
          if (error.status === 403) {
            this.denied = new Set(this.denied).add(id);
            this.pending.delete(id);
            issue = 'denied';
          } else issue = 'conflict';
          rows = await this.request(owner);
          owner.signal.throwIfAborted();
          this.pending.delete(id);
        }
      }
    } catch {
      issue = this.pending.size ? 'pending' : 'unavailable';
    } finally {
      if (this.active === owner) {
        this.active = undefined;
        this.publish(rows, false, issue);
      }
    }
  }
}

export function useNotificationPreferences(
  principal: PrincipalDto | null, profile: string | undefined, assembly: UiAssemblyDto,
) {
  const tenant = principal?.tenant_id ?? '';
  const user = principal?.user_id ?? '';
  const desktop = profile === 'desktop' || principal?.auth_method === 'local_ipc';
  const session = useMemo(() => new PreferenceSession(tenant, user, desktop), [tenant, user, desktop]);
  const plugins = useMemo(() => Object.entries(assembly.notification_policies ?? {})
    .filter(([, policy]) => policy.types.includes('notice'))
    .map(([id, policy]) => ({
      id, granted: policy.granted,
      name: assembly.settings_sections.find(section => section.plugin_id === id)?.plugin_name ??
        assembly.views.find(view => view.plugin_id === id)?.plugin_name ?? id,
    })).sort((a, b) => a.id.localeCompare(b.id)), [assembly]);
  const grants = JSON.stringify(plugins.filter(p => p.granted).map(p => p.id));
  useLayoutEffect(() => session.start(JSON.parse(grants)), [session, grants]);
  const state = useSyncExternalStore(session.subscribe, session.read, session.read);
  return useMemo(() => {
    const active = plugins.map(p => state.denied.has(p.id) ? { ...p, granted: false } : p);
    const authorized = new Set(active.filter(p => p.granted).map(p => p.id));
    // Mute immediately, but wait for confirmation before enabling. Only
    // unresolved reads may temporarily queue notices in the publication policy.
    const decision = (id: string) => authorized.has(id) && !state.pending.has(id) && state.rows?.get(id)?.enabled;
    return {
      plugins: active, desktop, ready: !!state.rows && [...authorized].every(id => state.rows?.has(id)),
      saving: state.saving, issue: state.issue, pending: state.pending,
      setEnabled: session.setEnabled, retry: session.retry, beginGrantCheck: session.beginGrantCheck, decision,
      enabled: (id: string) => decision(id) === true,
    };
  }, [plugins, desktop, session, state]);
}

export type NotificationPreferences = ReturnType<typeof useNotificationPreferences>;
