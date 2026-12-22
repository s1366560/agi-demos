import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Activity, Cpu, RefreshCw, ShieldCheck, Sparkles } from 'lucide-react';
import { useI18n, usePluginScope } from '@agistack/plugin-ui-sdk';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { Button, Panel } from '@agistack/ui-primitives';
import type { CapabilitiesStatusDto, DistillSessionResponse } from '@agistack/plugin-contracts';
import type { ObservabilityRefreshDto } from '@agistack/observability-contracts/generated/ObservabilityRefreshDto';
import { lookupObservabilityMessage } from './locale';
import type { ObservabilityMessageKey } from './locale';

const VIEW_ID = 'agistack.observability:observability';

function loadFailure(stage: string, zh: boolean) {
  if (stage === 'audit') return zh ? '无法刷新审计记录。' : 'Audit records could not be refreshed.';
  if (stage === 'binding') {
    return zh
      ? '运行实例已切换，请刷新以查看当前数据。'
      : 'The runtime changed. Refresh to see current data.';
  }
  return zh
    ? '无法刷新运行统计和审计记录。'
    : 'Telemetry and audit records could not be refreshed.';
}

function distillationOutcome(result: DistillSessionResponse, zh: boolean) {
  const warning = result.index_failures
    ? zh
      ? `${result.index_failures} 项索引更新失败。`
      : `${result.index_failures} index update${result.index_failures === 1 ? '' : 's'} failed. `
    : '';
  const text = result.skipped
    ? zh
      ? '已跳过本次提炼。'
      : 'Distillation skipped.'
    : zh
      ? `已保存 ${result.memories_saved} 条记忆，更新 ${result.graph_edges_upserted} 条图谱关系（${result.latency_ms} 毫秒）。`
      : `Saved ${result.memories_saved} memories, upserted ${result.graph_edges_upserted} graph facts (${result.latency_ms}ms)`;
  return warning + text;
}

const AUDIT_KINDS: ReadonlyArray<{ id: string; key: ObservabilityMessageKey }> = [
  { id: 'all', key: 'obs.kind.all' },
  { id: 'model_route', key: 'obs.kind.model_route' },
  { id: 'supervisor_verdict', key: 'obs.kind.supervisor_verdict' },
  { id: 'memory_distill', key: 'obs.kind.memory_distill' },
  { id: 'workspace_switch', key: 'obs.kind.workspace_switch' },
  { id: 'capability', key: 'obs.kind.capability' },
];

export function ObservabilityPanel({ sdk }: { sdk: PluginUiSdk }): React.JSX.Element {
  const { routes, commands, ui } = sdk;
  const { sessionId: activeSessionId, capabilityGeneration, locale: scopeLocale } =
    usePluginScope(sdk);
  const i18n = useI18n();
  const activeLocale = scopeLocale || i18n.locale;
  const zh = activeLocale.startsWith('zh');
  const tr = useCallback(
    (key: ObservabilityMessageKey, params?: Record<string, string | number>): string => {
      const hostVal = i18n.t(key, params);
      if (hostVal !== key) return hostVal;
      return lookupObservabilityMessage(activeLocale, key, params);
    },
    [i18n, activeLocale],
  );

  const canDistill = commands.available('memory.distill');
  const [report, setReport] = useState<ObservabilityRefreshDto | null>(null);
  const [capabilities, setCapabilities] = useState<CapabilitiesStatusDto | null>(null);
  const telemetry = report?.summary;
  const averageTurns = report?.average_turns_per_session ?? null;
  const auditEntries = report?.audit ?? [];
  const binding = report?.source_instance
    ? tr('obs.binding', { version: report.version, instance: report.source_instance })
    : null;
  const [kindFilter, setKindFilter] = useState<string>('all');
  const [loading, setLoading] = useState(false);
  const [distilling, setDistilling] = useState(false);
  const [distillResult, setDistillResult] = useState<DistillSessionResponse | null>(null);
  const [distillError, setDistillError] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const generation = useRef(0);
  const pending = useRef<AbortController | null>(null);
  const load = useCallback(
    async (selectedKind: string, source: 'auto' | 'filter' | 'refresh' = 'auto') => {
      pending.current?.abort();
      const request = new AbortController();
      const { signal } = request;
      pending.current = request;
      setLoading(true);
      function reportFailure(stage: string) {
        const title = loadFailure(stage, zh);
        setError(title);
        if (source === 'auto') {
          ui.publishNotice?.({
            id: 'audit-load',
            title,
            viewId: VIEW_ID,
            suppressWhenVisible: true,
            action: { id: 'open_record',  label: zh ? '查看审计' : 'View audit', run: () => ui.navigate(VIEW_ID) },
          });
        }
      }
      try {
        const auditParams = new URLSearchParams({ include_audit: 'true', limit: '100' });
        if (selectedKind !== 'all') auditParams.set('kind', selectedKind);
        const [snapshot, cap] = await Promise.all([
          routes.fetch<ObservabilityRefreshDto>(`/summary?${auditParams.toString()}`, { signal }),
          commands.available('capabilities.status')
            ? commands.execute<CapabilitiesStatusDto>('capabilities.status').catch(() => null)
            : null,
        ]);
        if (signal.aborted) return;
        setReport(snapshot);
        if (snapshot.failed_stage) {
          reportFailure(snapshot.failed_stage);
        } else {
          setError(null);
          if (source === 'refresh') setDistillError(false);
          ui.withdrawNotice?.('audit-load', 'resolved');
        }
        setCapabilities(cap);
      } catch (err) {
        if (signal.aborted) return;
        setReport(null);
        setCapabilities(null);
        if (
          err &&
          typeof err === 'object' &&
          'status' in err &&
          (err.status === 401 || err.status === 403)
        ) {
          ui.withdrawNotice?.('audit-load', 'removed');
          setError(
            zh
              ? '当前无法访问运行统计和审计记录。'
              : 'Access to telemetry and audit records is unavailable.',
          );
        } else {
          reportFailure('summary');
        }
      } finally {
        if (!signal.aborted) setLoading(false);
      }
    },
    [routes, commands, ui, zh],
  );

  useEffect(() => {
    setReport(null);
    setCapabilities(null);
    setError(null);
    setDistilling(false);
    setDistillResult(null);
    setDistillError(false);
    return () => {
      generation.current++;
    };
  }, [sdk, activeSessionId]);

  const lastFilter = useRef(kindFilter);
  useEffect(() => {
    const passive = lastFilter.current === kindFilter;
    lastFilter.current = kindFilter;
    void load(kindFilter, passive ? 'auto' : 'filter');
    return () => pending.current?.abort();
  }, [kindFilter, load, capabilityGeneration, activeSessionId, sdk]);

  const handleDistill = async (): Promise<void> => {
    if (!activeSessionId || !canDistill || distilling || distillError) return;
    const started = generation.current;
    const current = () =>
      started === generation.current && sdk.scope.getSnapshot().sessionId === activeSessionId;
    setDistilling(true);
    setDistillResult(null);
    setDistillError(false);
    try {
      const result = await commands.execute<DistillSessionResponse>('memory.distill');
      if (!current()) return;
      if (result.session_id !== activeSessionId) {
        setDistillError(true);
        return;
      }
      setDistillResult(result);
      await load(kindFilter);
    } catch {
      if (current()) setDistillError(true);
    } finally {
      if (current()) setDistilling(false);
    }
  };

  const cacheHitPct = telemetry ? (telemetry.kv_cache_hit_rate * 100).toFixed(1) : '0.0';

  return (
    <Panel className="workspace-body" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
      {error && (
        <div role="status" className="pill warn">
          {error}
        </div>
      )}

      <div
        style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}
      >
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, fontWeight: 600 }}>
          <Activity size={16} />
          {tr('obs.title')}
          {binding && <small data-testid="audit-binding">{binding}</small>}
        </span>
        <Button
          type="button"
          className="btn"
          disabled={loading || distilling}
          onClick={() => void load(kindFilter, 'refresh')}
        >
          <RefreshCw size={13} />
          {loading ? tr('obs.refreshing') : tr('obs.refresh')}
        </Button>
      </div>

      {(!error || telemetry) && (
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
              {averageTurns !== null && <span>{averageTurns.toFixed(2)} turns per session · </span>}
              {tr('obs.auditedDecisions', { count: telemetry?.audit_events_count ?? 0 })}
            </div>
          </div>
        </div>
      )}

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
                state: capabilities.lsp_active
                  ? (capabilities.lsp_language ?? tr('obs.stateActive'))
                  : tr('obs.stateIdle'),
              })}
            </span>
            <span className={capabilities.docker_available ? 'pill ok' : 'pill'}>
              {tr('obs.dockerStatus', {
                state: capabilities.docker_available
                  ? tr('obs.stateAvailable')
                  : tr('obs.stateUnavailable'),
              })}
            </span>
            <span className={capabilities.vector_index_enabled ? 'pill ok' : 'pill'}>
              {tr('obs.vectorStatus', {
                state: capabilities.vector_index_enabled
                  ? tr('obs.stateEnabled')
                  : tr('obs.stateOff'),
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
              disabled={!activeSessionId || distilling || distillError}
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
          {distillError && (
            <div role="alert" className="pill err">
              {zh
                ? '未能确认提炼结果。请先刷新并核对记忆和审计记录。'
                : 'Distillation could not be confirmed. Refresh and check memories and audit records before trying again.'}
            </div>
          )}
          {distillResult && distillResult.session_id === activeSessionId && (
            <div
              data-testid="distill-outcome"
              role="status"
              className={
                distillResult.index_failures ? 'pill warn' : distillResult.skipped ? 'pill' : 'pill ok'
              }
              style={{ alignSelf: 'flex-start' }}
            >
              {distillationOutcome(distillResult, zh)}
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
              disabled={distilling}
              onClick={() => setKindFilter(k.id)}
            >
              {tr(k.key)}
            </Button>
          ))}
        </div>

        {auditEntries.length === 0 ? (
          !error && (
            <div style={{ color: 'var(--text-muted)', fontSize: 12 }}>{tr('obs.auditEmpty')}</div>
          )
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
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 8,
                    flexWrap: 'wrap',
                  }}
                >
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
