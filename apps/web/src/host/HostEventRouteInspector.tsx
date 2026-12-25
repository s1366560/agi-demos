import { useI18n } from '@/i18n/localeRuntime';
import { InlineIssues } from './notifications/InlineIssues';
import { usePanel } from './notifications/panels';
import type { Access } from './settings/catalog';
import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Pause, Play, Radio, RefreshCw, Route, Send } from 'lucide-react';

import { hostApiClient, subscribeHostEvents } from '@/services/hostApiClient';

import type { EventAuditDto } from '@/generated/EventAuditDto';
import type { EventCatalogDto } from '@/generated/EventCatalogDto';
import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';
import type { RegisteredRouteDto } from '@/generated/RegisteredRouteDto';

const MAX_LIVE_EVENTS = 100;

/**
 * Pure Host Event Bus & Dynamic Route Inspector (Responsibilities #3 & #4).
 */
export function HostEventRouteInspector({ access }: { access: Access }): React.JSX.Element {
  const [subTab, setSubTab] = useState<'routes' | 'catalog' | 'log'>(access.can_inspect_routes ? 'routes' : 'catalog');
  const [routes, setRoutes] = useState<RegisteredRouteDto[]>([]);
  const [catalog, setCatalog] = useState<EventCatalogDto[]>([]);
  const [log, setLog] = useState<EventAuditDto[]>([]);
  const [liveEvents, setLiveEvents] = useState<EventStreamFrameDto[]>([]);
  const [liveEnabled, setLiveEnabled] = useState(true);
  const [pubTopic, setPubTopic] = useState('custom.ping');
  const [pubPayload, setPubPayload] = useState('{"hello":"world"}');
  const {t} = useI18n();
  const [delivered, setDelivered] = useState<number>();
  const [invalid, setInvalid] = useState(false);
  const request = useRef(0);
  useEffect(() => {
    if (delivered == null) return;
    const timer = setTimeout(() => setDelivered(undefined), 3200);
    return () => clearTimeout(timer);
  }, [delivered]);
  const panel = usePanel('settings:inspector');

  const loadAll = useCallback(async () => {
    const id = ++request.current;
    const results = await Promise.allSettled([
      !access.can_inspect_routes ? [] : hostApiClient.listRegisteredRoutes(),
      !access.can_inspect_events ? [] : hostApiClient.listEventCatalog(),
      !access.can_inspect_events ? [] : hostApiClient.listEventAudit(100),
    ]);
    if (id !== request.current) return;
    if (results.some(r => r.status === 'rejected')) panel.report('read','notice.eventRead');
    else panel.resolve('read');
    setRoutes(results[0].status === 'fulfilled' ? results[0].value : []);
    setCatalog(results[1].status === 'fulfilled' ? results[1].value : []);
    setLog(results[2].status === 'fulfilled' ? results[2].value : []);
  }, [access, panel]);

  useEffect(() => {
    void loadAll();
    return () => { request.current++; };
  }, [loadAll]);

  useEffect(() => {
    if (!liveEnabled || !access.can_inspect_events) return;
    return subscribeHostEvents(['*'], (frame) => {
      setLiveEvents((prev) => [frame, ...prev].slice(0, MAX_LIVE_EVENTS));
    });
  }, [liveEnabled, access]);

  const handlePublish = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    setDelivered(undefined);
    let payload: Record<string, unknown>;
    try {
      payload = JSON.parse(pubPayload);
      if (!payload || Array.isArray(payload) || typeof payload !== 'object') throw new TypeError();
    } catch {
      setInvalid(true);
      return;
    }
    setInvalid(false);
    try {
      const res = await hostApiClient.publishEvent({ topic: pubTopic.trim(), payload });
      setDelivered(res.delivered);
      await loadAll();
    } catch {
      panel.report('publish','notice.checkPublish');
    }
  };

  return (
    <div
      data-testid="host-event-route-inspector"
      style={{ display: 'flex', flexDirection: 'column', gap: 14 }}
    >
      <div
        style={{
          display: 'flex',
          justifyContent: 'space-between',
          alignItems: 'center',
          gap: 8,
          flexWrap: 'wrap',
        }}
      >
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, fontWeight: 600 }}>
          <Radio size={16} />
          {t('inspector.title')}
        </span>
        <div style={{ display: 'flex', gap: 6 }}>
          {access.can_inspect_events && <button
            type="button"
            className="btn ghost sm"
            onClick={() => setLiveEnabled((v) => !v)}
          >
            {liveEnabled ? <Pause size={12} /> : <Play size={12} />}
            {liveEnabled ? t('inspector.liveSse') : t('inspector.paused')}
          </button>}
          <button type="button" className="btn ghost sm" onClick={() => void loadAll()}>
            <RefreshCw size={12} />
            {t('common.refresh')}
          </button>
        </div>
      </div>

      <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
        {access.can_inspect_routes && <button
          type="button"
          className={`btn sm ${subTab === 'routes' ? 'primary' : 'ghost'}`}
          onClick={() => setSubTab('routes')}
        >
          <Route size={12} />
          {t('inspector.tab.routes', { count: routes.length })}
        </button>}
        {access.can_inspect_events && <button
          type="button"
          className={`btn sm ${subTab === 'catalog' ? 'primary' : 'ghost'}`}
          onClick={() => setSubTab('catalog')}
        >
          {t('inspector.tab.catalog', { count: catalog.length })}
        </button>}
        {access.can_inspect_events && <button
          type="button"
          className={`btn sm ${subTab === 'log' ? 'primary' : 'ghost'}`}
          onClick={() => setSubTab('log')}
        >
          {t('inspector.tab.log', { count: log.length + liveEvents.length })}
        </button>}
      </div>

      <InlineIssues panel={panel} reload={() => void loadAll()} />
      {delivered != null && <div className="host-issue" role="status">{t('notice.published',{count:delivered})}</div>}
      {invalid && <div className="host-issue" role="alert">{t('settings.invalidJson')}</div>}

      {access.can_publish_events && <form
        className="card"
        onSubmit={(e) => void handlePublish(e)}
        style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center' }}
      >
        <input
          aria-label={t('inspector.topicLabel')}
          className="text-input mono"
          style={{ width: 200 }}
          value={pubTopic}
          onChange={(e) => setPubTopic(e.target.value)}
          placeholder="topic.name"
        />
        <input
          aria-label={t('inspector.payloadLabel')}
          className="text-input mono"
          style={{ flex: 1, minWidth: 220 }}
          value={pubPayload}
          aria-invalid={invalid}
          onChange={(e) => { setPubPayload(e.target.value); setInvalid(false); }}
        />
        <button type="submit" className="btn primary sm">
          <Send size={12} />
          {t('inspector.publish')}
        </button>
      </form>}

      {subTab === 'routes' && (
        <div className="card" style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
          <div className="card-title">{t('inspector.routesTitle')}</div>
          {routes.map((r) => (
            <div
              key={`${r.plugin_id}:${r.method}:${r.full_path}`}
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                gap: 8,
                fontSize: 12,
                borderBottom: '1px solid var(--border-subtle)',
                paddingBottom: 4,
              }}
            >
              <span className="mono">
                <strong>{r.method}</strong> {r.full_path}
              </span>
              <div style={{ display: 'flex', gap: 4 }}>
                <span className="pill mono">{r.plugin_id}</span>
                {r.permission && <span className="pill">{r.permission}</span>}
              </div>
            </div>
          ))}
        </div>
      )}

      {access.can_inspect_events && subTab === 'catalog' && (
        <div className="card" style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
          <div className="card-title">{t('inspector.catalogTitle')}</div>
          {catalog.map((c, idx) => (
            <div
              key={`${c.owner_plugin}:${c.kind}:${c.topic}:${idx}`}
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                gap: 8,
                fontSize: 12,
                borderBottom: '1px solid var(--border-subtle)',
                paddingBottom: 4,
              }}
            >
              <div>
                <span className="mono" style={{ fontWeight: 600 }}>
                  {c.topic}
                </span>{' '}
                <span style={{ color: 'var(--text-muted)' }}>{c.description}</span>
              </div>
              <div style={{ display: 'flex', gap: 4 }}>
                <span className="pill">{c.kind}</span>
                <span className="pill mono">{c.owner_plugin}</span>
              </div>
            </div>
          ))}
        </div>
      )}

      {subTab === 'log' && (
        <div className="card" style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
          <div className="card-title">
            {liveEnabled ? t('inspector.logTitleLive') : t('inspector.logTitlePaused')}
          </div>
          {liveEvents.map((e) => (
            <div
              key={`live-${e.seq}-${e.event_id}`}
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                gap: 8,
                fontSize: 12,
                borderBottom: '1px solid var(--border-subtle)',
                paddingBottom: 4,
              }}
            >
              <span className="mono">
                [{t('inspector.liveTag', { seq: e.seq })}] [{e.source_plugin}] {e.topic}
              </span>
              <span className="pill ok">{e.tenant_id}</span>
            </div>
          ))}
          {log.map((e) => (
            <div
              key={e.seq}
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                gap: 8,
                fontSize: 12,
                borderBottom: '1px solid var(--border-subtle)',
                paddingBottom: 4,
              }}
            >
              <span className="mono">
                #{e.seq} [{e.source_plugin}] {e.topic} ({e.kind}) -&gt; {e.delivered_count}
              </span>
              <span className={e.error ? 'pill err' : 'pill ok'}>
                {e.error ? t('notice.deliveryFailed') : e.tenant_id}
              </span>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
