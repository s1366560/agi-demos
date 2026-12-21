import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Activity, Cpu, RefreshCw, ShieldCheck, Sparkles } from 'lucide-react';
import { usePluginScope, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { Button, Panel } from '@agistack/ui-primitives';
import type { CapabilitiesStatusDto, DistillSessionResponse } from '@agistack/plugin-contracts';
import type { AuditEntryDto } from '@agistack/observability-contracts/generated/AuditEntryDto';
import type { ObservabilityRefreshDto } from '@agistack/observability-contracts/generated/ObservabilityRefreshDto';
import type { TelemetrySummaryDto } from '@agistack/observability-contracts/generated/TelemetrySummaryDto';

const AUDIT_KINDS = [
  { id: 'all', label: 'All' },
  { id: 'model_route', label: 'Model Route' },
  { id: 'supervisor_verdict', label: 'Supervisor' },
  { id: 'memory_distill', label: 'Memory Distill' },
  { id: 'workspace_switch', label: 'Workspace' },
  { id: 'capability', label: 'Capabilities' },
] as const;

export function ObservabilityPanel({ sdk }: { sdk: PluginUiSdk }): React.JSX.Element {
  const { routes, commands } = sdk;
  const { sessionId: activeSessionId, capabilityGeneration } = usePluginScope(sdk);
  const canDistill = commands.available('memory.distill');
  const [binding, setBinding] = useState<string | null>(null);
  const [telemetry, setTelemetry] = useState<TelemetrySummaryDto | null>(null);
  const [averageTurns, setAverageTurns] = useState<number | null>(null);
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
            ? commands.execute<CapabilitiesStatusDto>('capabilities.status').catch(() => null) : null,
        ]);
        if (signal.aborted) return;
        setBinding(snapshot.source_instance ? `v${snapshot.version} · Agent #${snapshot.source_instance}` : null);
        if (snapshot.failed_stage) setError(`Refresh failed during ${snapshot.failed_stage}`);
        setTelemetry(snapshot.summary);
        setAverageTurns(snapshot.average_turns_per_session ?? null);
        setCapabilities(cap);
        setAuditEntries(snapshot.audit);
      } catch (err) {
        if (!signal.aborted) setError(String(err));
      } finally {
        if (!signal.aborted) setLoading(false);
      }
    },
    [routes, commands],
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
      setError(`Memory distillation failed: ${String(err)}`);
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
          Observability, KV-Cache Telemetry &amp; Agent-First Audit Ledger
          {binding && <small data-testid="audit-binding">{binding}</small>}
        </span>
        <Button
          type="button"
          className="btn"
          disabled={loading}
          onClick={() => void load(kindFilter)}
        >
          <RefreshCw size={13} />
          {loading ? 'Refreshing...' : 'Refresh'}
        </Button>
      </div>

      <div className="panel-grid">
        <div className="card">
          <div className="card-title">KV-Cache Hit Rate</div>
          <div className="mono" data-testid="kv-cache-rate" style={{ fontSize: 26, fontWeight: 700 }}>
            {cacheHitPct}%
          </div>
          <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
            cached {telemetry?.cached_tokens ?? 0} · cache write {telemetry?.cache_write_tokens ?? 0}
          </div>
        </div>

        <div className="card">
          <div className="card-title">Token Consumption</div>
          <div className="mono" style={{ fontSize: 22, fontWeight: 700 }}>
            {((telemetry?.prompt_tokens ?? 0) + (telemetry?.completion_tokens ?? 0)).toLocaleString()}
          </div>
          <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
            prompt {(telemetry?.prompt_tokens ?? 0).toLocaleString()} · completion{' '}
            {(telemetry?.completion_tokens ?? 0).toLocaleString()}
          </div>
        </div>

        <div className="card">
          <div className="card-title">Sessions &amp; Turns</div>
          <div className="mono" style={{ fontSize: 22, fontWeight: 700 }}>
            {telemetry?.total_sessions ?? 0} / {telemetry?.total_turns ?? 0}
          </div>
          <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
            {averageTurns !== null && <span>{averageTurns.toFixed(2)} turns per session · </span>}
            {telemetry?.audit_events_count ?? 0} audited decisions recorded
          </div>
        </div>
      </div>

      {capabilities && (
        <div className="card">
          <div className="card-title">
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <Cpu size={15} />
              Runtime Capabilities &amp; Sandbox Matrix
            </span>
            <span className="pill">{capabilities.sandbox_backend} sandbox</span>
          </div>
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
            <span className={capabilities.lsp_active ? 'pill ok' : 'pill'}>
              LSP: {capabilities.lsp_active ? (capabilities.lsp_language ?? 'active') : 'idle'}
            </span>
            <span className={capabilities.docker_available ? 'pill ok' : 'pill'}>
              Docker: {capabilities.docker_available ? 'available' : 'unavailable'}
            </span>
            <span className={capabilities.vector_index_enabled ? 'pill ok' : 'pill'}>
              Hybrid Vector Index: {capabilities.vector_index_enabled ? 'enabled' : 'off'}
            </span>
            <span className={capabilities.browser_mounted ? 'pill ok' : 'pill'}>
              Browser Adapter: {capabilities.browser_mounted ? 'mounted' : 'off'}
            </span>
            <span className={capabilities.cua_mounted ? 'pill ok' : 'pill'}>
              Desktop CUA: {capabilities.cua_mounted ? 'mounted' : 'off'}
            </span>
          </div>
          {capabilities.detected_languages.length > 0 && (
            <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
              Workspace LSP probes: {capabilities.detected_languages.join(' · ')}
            </div>
          )}
        </div>
      )}

      {canDistill && (
        <div className="card">
          <div className="card-title">
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <Sparkles size={15} />
              Agent-First Session Memory Distillation
            </span>
            <Button
              type="button"
              className="btn primary"
              disabled={!activeSessionId || distilling}
              onClick={() => void handleDistill()}
            >
              <Sparkles size={13} />
              {distilling ? 'Distilling...' : 'Distill Active Session'}
            </Button>
          </div>
          <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
            Invokes the active model with structured `memory_save`, `graph_upsert`, and
            `skip_distillation` tools to distill durable facts from session{' '}
            <span className="mono">{activeSessionId ?? '(none)'}</span> with full audit logging.
          </div>
          {distillResult && distillResult.session_id === activeSessionId && (
            <div
              data-testid="distill-outcome"
              className={distillResult.skipped ? 'pill' : 'pill ok'}
              style={{ alignSelf: 'flex-start' }}
            >
              {distillResult.index_failures ? `${distillResult.index_failures} index updates failed. ` : ''}
              {distillResult.skipped
                ? `Skipped (${distillResult.latency_ms}ms): ${distillResult.rationale}`
                : `Saved ${distillResult.memories_saved} memories, upserted ${distillResult.graph_edges_upserted} graph facts (${distillResult.latency_ms}ms)`}
            </div>
          )}
        </div>
      )}

      <div className="card">
        <div className="card-title">
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
            <ShieldCheck size={15} />
            Agent-First Decision Audit Ledger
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
              {k.label}
            </Button>
          ))}
        </div>

        {auditEntries.length === 0 ? (
          <div style={{ color: 'var(--text-muted)', fontSize: 12 }}>
            No audited decisions recorded for this filter yet.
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
