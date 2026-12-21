import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Activity, Cpu, RefreshCw, ShieldCheck, Sparkles } from 'lucide-react';
import { useI18n, usePluginScope, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { Button, Panel } from '@agistack/ui-primitives';
import type { CapabilitiesStatusDto, DistillSessionResponse } from '@agistack/plugin-contracts';
import type { AuditEntryDto } from '@agistack/observability-contracts/generated/AuditEntryDto';
import type { ObservabilityRefreshDto } from '@agistack/observability-contracts/generated/ObservabilityRefreshDto';
import type { TelemetrySummaryDto } from '@agistack/observability-contracts/generated/TelemetrySummaryDto';
import { lookupObservabilityMessage, type ObservabilityMessageKey } from './locale';

const AUDIT_KINDS: ReadonlyArray<{ id: string; key: ObservabilityMessageKey }> = [
  { id: 'all', key: 'obs.kind.all' },
  { id: 'model_route', key: 'obs.kind.model_route' },
  { id: 'supervisor_verdict', key: 'obs.kind.supervisor_verdict' },
  { id: 'memory_distill', key: 'obs.kind.memory_distill' },
  { id: 'workspace_switch', key: 'obs.kind.workspace_switch' },
  { id: 'capability', key: 'obs.kind.capability' },
];

export function ObservabilityPanel({ sdk }: { sdk: PluginUiSdk }): React.JSX.Element {
  const { routes, commands } = sdk;
  const { sessionId: activeSessionId, capabilityGeneration } = usePluginScope(sdk);
  const i18n = useI18n();
  const tr = useCallback(
    (key: ObservabilityMessageKey, params?: Record<string, string | number>): string => {
      const hostVal = i18n.t(key, params);
      if (hostVal !== key) return hostVal;
      return lookupObservabilityMessage(i18n.locale, key, params);
    },
    [i18n],
  );
  const canDistill = commands.available('memory.distill');
  const [binding, setBinding] = useState<string | null>(null);
  const [telemetry, setTelemetry] = useState<TelemetrySummaryDto | null>(null);
  const [capabilities, setCapabilities] = useState<CapabilitiesStatusDto | null>(null);
  const [auditEntries, setAuditEntries] = useState<AuditEntryDto[]>([]);
  const [kindFilter, setKindFilter] = useState<string>('all');
  const [loading, setLoading] = useState(false);
  const [distilling, setDistilling] = useState(false);
  const [distillResult, setDistillResult] = useState<DistillSessionResponse | null>(null);
  const [error, setError] = useState<string | null>(null);

  const pending = useRef<AbortController | null>(null);
  const load = useCallback(
    async (selectedKind: string) => {
      pending.current?.abort();
      const request = new AbortController();
      const { signal } = request;
      pending.current = request;
      setLoading(true);
      try {
        setError(null);
        const auditParams = new URLSearchParams({ include_audit: 'true', limit: '100' });
        if (selectedKind !== 'all') auditParams.set('kind', selectedKind);
        const [snapshot, cap] = await Promise.all([
          routes.fetch<ObservabilityRefreshDto>(`/summary?${auditParams.toString()}`, { signal }),
          commands.available('capabilities.status')
            ? commands.execute<CapabilitiesStatusDto>('capabilities.status').catch(() => null)
            : null,
        ]);
        if (signal.aborted) return;
        setBinding(
          snapshot.source_instance
            ? tr('obs.binding', { version: snapshot.version, instance: snapshot.source_instance })
            : null,
        );
        if (snapshot.failed_stage) {
          setError(tr('obs.refreshFailedStage', { stage: snapshot.failed_stage }));
        }
        setTelemetry(snapshot.summary);
        setCapabilities(cap);
        setAuditEntries(snapshot.audit);
      } catch (err) {
        if (!signal.aborted) setError(String(err));
      } finally {
        if (!signal.aborted) setLoading(false);
      }
    },
    [routes, commands, tr],
  );

  useEffect(() => {
    void load(kindFilter);
    return () => pending.current?.abort();
  }, [kindFilter, load, capabilityGeneration]);

  const handleDistill = async (): Promise<void> => {
    if (!activeSessionId || !canDistill) return;
    setDistilling(true);
    try {
      setError(null);
      const res = await commands.execute<DistillSessionResponse>('memory.distill');
      if (activeSessionId === sdk.scope.getSnapshot().sessionId) setDistillResult(res);
      await load(kindFilter);
    } catch (err) {
      setError(tr('obs.distillFailed', { error: String(err) }));
    } finally {
      setDistilling(false);
    }
  };

  const cacheHitPct = telemetry ? (telemetry.kv_cache_hit_rate * 100).toFixed(1) : '0.0';

  return (
    <Panel className="workspace-body" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
      {error && <div className="pill err">{error}</div>}

      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}>
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, fontWeight: 600 }}>
          <Activity size={16} />
          {tr('obs.title')}
          {binding && <small data-testid="audit-binding">{binding}</small>}
        </span>
        <Button
          type="button"
          className="btn"
          disabled={loading}
          onClick={() => void load(kindFilter)}
        >
          <RefreshCw size={13} />
          {loading ? tr('obs.refreshing') : tr('obs.refresh')}
        </Button>
      </div>

      <div className="panel-grid">
        <div className="card">
          <div className="card-title">{tr('obs.kvCacheTitle')}</div>
          <div className="mono" data-testid="kv-cache-rate" style={{ fontSize: 26, fontWeight: 700 }}>
            {cacheHitPct}%
          </div>
          <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
            {tr('obs.kvCacheDetail', {
              cached: telemetry?.cached_tokens ?? 0,
              written: telemetry?.cache_write_tokens ?? 0,
            })}
          </div>
        </div>

        <div className="card">
          <div className="card-title">{tr('obs.tokensTitle')}</div>
          <div className="mono" style={{ fontSize: 22, fontWeight: 700 }}>
            {((telemetry?.prompt_tokens ?? 0) + (telemetry?.completion_tokens ?? 0)).toLocaleString()}
          </div>
          <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
            {tr('obs.tokensDetail', {
              prompt: (telemetry?.prompt_tokens ?? 0).toLocaleString(),
              completion: (telemetry?.completion_tokens ?? 0).toLocaleString(),
            })}
          </div>
        </div>

        <div className="card">
          <div className="card-title">{tr('obs.sessionsTurnsTitle')}</div>
          <div className="mono" style={{ fontSize: 22, fontWeight: 700 }}>
            {telemetry?.total_sessions ?? 0} / {telemetry?.total_turns ?? 0}
          </div>
          <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
            {tr('obs.auditedDecisions', { count: telemetry?.audit_events_count ?? 0 })}
          </div>
        </div>
      </div>

      {capabilities && (
        <div className="card">
          <div className="card-title">
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <Cpu size={15} />
              {tr('obs.capabilitiesTitle')}
            </span>
            <span className="pill">{tr('obs.sandboxBadge', { backend: capabilities.sandbox_backend })}</span>
          </div>
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
            <span className={capabilities.lsp_active ? 'pill ok' : 'pill'}>
              {tr('obs.lspStatus', {
                state: capabilities.lsp_active ? (capabilities.lsp_language ?? tr('obs.stateActive')) : tr('obs.stateIdle'),
              })}
            </span>
            <span className={capabilities.docker_available ? 'pill ok' : 'pill'}>
              {tr('obs.dockerStatus', {
                state: capabilities.docker_available ? tr('obs.stateAvailable') : tr('obs.stateUnavailable'),
              })}
            </span>
            <span className={capabilities.vector_index_enabled ? 'pill ok' : 'pill'}>
              {tr('obs.vectorStatus', {
                state: capabilities.vector_index_enabled ? tr('obs.stateEnabled') : tr('obs.stateOff'),
              })}
            </span>
            <span className={capabilities.browser_mounted ? 'pill ok' : 'pill'}>
              {tr('obs.browserStatus', {
                state: capabilities.browser_mounted ? tr('obs.stateMounted') : tr('obs.stateOff'),
              })}
            </span>
            <span className={capabilities.cua_mounted ? 'pill ok' : 'pill'}>
              {tr('obs.cuaStatus', {
                state: capabilities.cua_mounted ? tr('obs.stateMounted') : tr('obs.stateOff'),
              })}
            </span>
          </div>
          {capabilities.detected_languages.length > 0 && (
            <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
              {tr('obs.lspProbes', { languages: capabilities.detected_languages.join(' · ') })}
            </div>
          )}
        </div>
      )}

      {canDistill && (
        <div className="card">
          <div className="card-title">
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <Sparkles size={15} />
              {tr('obs.distillTitle')}
            </span>
            <Button
              type="button"
              className="btn primary"
              disabled={!activeSessionId || distilling}
              onClick={() => void handleDistill()}
            >
              <Sparkles size={13} />
              {distilling ? tr('obs.distilling') : tr('obs.distillAction')}
            </Button>
          </div>
          <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
            {tr('obs.distillDescriptionPrefix')}{' '}
            <span className="mono">{activeSessionId ?? tr('obs.noneSession')}</span>{' '}
            {tr('obs.distillDescriptionSuffix')}
          </div>
          {distillResult && distillResult.session_id === activeSessionId && (
            <div
              data-testid="distill-outcome"
              className={distillResult.skipped ? 'pill' : 'pill ok'}
              style={{ alignSelf: 'flex-start' }}
            >
              {distillResult.index_failures
                ? tr('obs.distillIndexFailures', { count: distillResult.index_failures })
                : ''}
              {distillResult.skipped
                ? tr('obs.distillSkipped', {
                    latency: distillResult.latency_ms,
                    rationale: distillResult.rationale,
                  })
                : tr('obs.distillSaved', {
                    memories: distillResult.memories_saved,
                    edges: distillResult.graph_edges_upserted,
                    latency: distillResult.latency_ms,
                  })}
            </div>
          )}
        </div>
      )}

      <div className="card">
        <div className="card-title">
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
            <ShieldCheck size={15} />
            {tr('obs.auditTitle')}
          </span>
          <span className="pill">{auditEntries.length}</span>
        </div>

        <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
          {AUDIT_KINDS.map((k) => (
            <Button
              key={k.id}
              type="button"
              className={`btn ${kindFilter === k.id ? 'primary' : ''}`}
              style={{ padding: '3px 9px', fontSize: 12 }}
              onClick={() => setKindFilter(k.id)}
            >
              {tr(k.key)}
            </Button>
          ))}
        </div>

        {auditEntries.length === 0 ? (
          <div style={{ color: 'var(--text-muted)', fontSize: 12 }}>
            {tr('obs.auditEmpty')}
          </div>
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            {auditEntries.map((entry) => (
              <div
                key={entry.id}
                style={{
                  padding: 10,
                  borderRadius: 8,
                  background: 'var(--bg-elevated)',
                  border: '1px solid var(--border-subtle)',
                  display: 'flex',
                  flexDirection: 'column',
                  gap: 4,
                }}
              >
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                  <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                    <span className="pill">{entry.kind}</span>
                    <span className="pill ok">{entry.verdict}</span>
                    <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                      {entry.agent_id} · {entry.tool_name}
                    </span>
                  </div>
                  <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                    {entry.latency_ms}ms · {new Date(entry.created_at_ms).toLocaleTimeString()}
                  </span>
                </div>
                {entry.rationale && (
                  <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                    {entry.rationale}
                  </div>
                )}
              </div>
            ))}
          </div>
        )}
      </div>
    </Panel>
  );
}
