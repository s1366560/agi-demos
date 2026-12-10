import React, { useCallback, useEffect, useState } from 'react';
import { Radio, RefreshCw, Route, Send } from 'lucide-react';

import { apiClient } from '@/services/apiClient';

import type { EventAuditDto } from '@/generated/EventAuditDto';
import type { EventCatalogDto } from '@/generated/EventCatalogDto';
import type { RegisteredRouteDto } from '@/generated/RegisteredRouteDto';

/**
 * Pure Host Event Bus & Dynamic Route Inspector (Responsibilities #3 & #4).
 */
export function HostEventRouteInspector(): React.JSX.Element {
  const [subTab, setSubTab] = useState<'routes' | 'catalog' | 'log'>('routes');
  const [routes, setRoutes] = useState<RegisteredRouteDto[]>([]);
  const [catalog, setCatalog] = useState<EventCatalogDto[]>([]);
  const [log, setLog] = useState<EventAuditDto[]>([]);
  const [pubTopic, setPubTopic] = useState('custom.ping');
  const [pubPayload, setPubPayload] = useState('{"hello":"world"}');
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const loadAll = useCallback(async () => {
    try {
      setError(null);
      const [r, c, l] = await Promise.all([
        apiClient.listRegisteredRoutes().catch(() => [] as RegisteredRouteDto[]),
        apiClient.listEventCatalog().catch(() => [] as EventCatalogDto[]),
        apiClient.listEventAudit(100).catch(() => [] as EventAuditDto[]),
      ]);
      setRoutes(r);
      setCatalog(c);
      setLog(l);
    } catch (err) {
      setError(String(err));
    }
  }, []);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  const handlePublish = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    try {
      setError(null);
      const parsed = JSON.parse(pubPayload) as Record<string, unknown>;
      const res = await apiClient.publishEvent({ topic: pubTopic.trim(), payload: parsed });
      setNotice(`Published '${res.topic}' (delivered to ${res.delivered} subscriber(s))`);
      await loadAll();
    } catch (err) {
      setError(String(err));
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
          Host Event Bus &amp; Dynamic Route Registry
        </span>
        <button type="button" className="btn ghost sm" onClick={() => void loadAll()}>
          <RefreshCw size={12} />
          Refresh
        </button>
      </div>

      <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
        <button
          type="button"
          className={`btn sm ${subTab === 'routes' ? 'primary' : 'ghost'}`}
          onClick={() => setSubTab('routes')}
        >
          <Route size={12} />
          Plugin Routes ({routes.length})
        </button>
        <button
          type="button"
          className={`btn sm ${subTab === 'catalog' ? 'primary' : 'ghost'}`}
          onClick={() => setSubTab('catalog')}
        >
          Event Topic Catalog ({catalog.length})
        </button>
        <button
          type="button"
          className={`btn sm ${subTab === 'log' ? 'primary' : 'ghost'}`}
          onClick={() => setSubTab('log')}
        >
          Event Audit Stream ({log.length})
        </button>
      </div>

      {error && <div className="pill err">{error}</div>}
      {notice && <div className="pill ok">{notice}</div>}

      <form
        className="card"
        onSubmit={(e) => void handlePublish(e)}
        style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center' }}
      >
        <input
          aria-label="Event topic to publish"
          className="text-input mono"
          style={{ width: 200 }}
          value={pubTopic}
          onChange={(e) => setPubTopic(e.target.value)}
          placeholder="topic.name"
        />
        <input
          aria-label="Event JSON payload"
          className="text-input mono"
          style={{ flex: 1, minWidth: 220 }}
          value={pubPayload}
          onChange={(e) => setPubPayload(e.target.value)}
        />
        <button type="submit" className="btn primary sm">
          <Send size={12} />
          Publish Event
        </button>
      </form>

      {subTab === 'routes' && (
        <div className="card" style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
          <div className="card-title">Live Isolated Plugin Routes (/api/v1/p/&#123;plugin_id&#125;/*)</div>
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

      {subTab === 'catalog' && (
        <div className="card" style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
          <div className="card-title">Active Event Bus Topic Catalog</div>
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
          <div className="card-title">Recent Event Bus Audit Log</div>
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
                {e.error ? e.error : e.tenant_id}
              </span>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
