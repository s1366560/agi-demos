import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Brain, Network, Plus, Search, Sparkles, Trash2 } from 'lucide-react';
import { useI18n, usePluginScope } from '@agistack/plugin-ui-sdk';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { ConfirmDialog } from '@agistack/ui-primitives';

import type { CreateMemoryRequest } from '@agistack/memory-graph-contracts/generated/CreateMemoryRequest';
import type { DistillSessionResponse } from '@agistack/plugin-contracts/generated/DistillSessionResponse';
import type { GraphSliceDto } from '@agistack/memory-graph-contracts/generated/GraphSliceDto';
import type { MemoryWriteDto } from '@agistack/memory-graph-contracts/generated/MemoryWriteDto';
import type { MemoryItemDto } from '@agistack/memory-graph-contracts/generated/MemoryItemDto';
import { lookupMemoryGraphMessage } from './locale';
import type { MemoryGraphMessageKey } from './locale';

type Translator = (key: MemoryGraphMessageKey, params?: Record<string, string | number>) => string;

const VIEW_ID = 'agistack.memory-graph:memory';
type Mutation = 'save' | 'delete' | 'distill';
type Outcome = { tone: 'ok' | 'warn' | 'err'; text: string; needsCheck?: boolean };

function agentUnavailable(error: unknown): boolean {
  if (
    error &&
    typeof error === 'object' &&
    'status' in error &&
    error.status === 503 &&
    'bodyText' in error &&
    typeof error.bodyText === 'string'
  ) {
    try {
      return JSON.parse(error.bodyText)?.code === 'agent_unavailable';
    } catch {
      // Do not display the raw response body.
    }
  }
  return false;
}

export function MemoryGraphPanel({ sdk }: { sdk: PluginUiSdk }): React.JSX.Element {
  const { routes, auth, ui } = sdk;
  const { sessionId: activeSessionId, locale: scopeLocale } = usePluginScope(sdk);
  const i18n = useI18n();
  const activeLocale = scopeLocale || i18n.locale;
  const zh = activeLocale.startsWith('zh');
  const tr = useCallback<Translator>(
    (key, params) => {
      const hostVal = i18n.t(key, params);
      if (hostVal !== key) return hostVal;
      return lookupMemoryGraphMessage(activeLocale, key, params);
    },
    [i18n, activeLocale],
  );
  const resolvedProjectId = auth.getPrincipal()?.tenant_id?.trim() || '';

  const [memories, setMemories] = useState<MemoryItemDto[]>([]);
  const [graph, setGraph] = useState<GraphSliceDto | null>(null);
  const [query, setQuery] = useState('');
  const [title, setTitle] = useState('');
  const [content, setContent] = useState('');
  const [tags, setTags] = useState('');
  const [pendingDelete, setPendingDelete] = useState<MemoryItemDto | null>(null);
  const [busy, setBusy] = useState<Mutation | null>(null);
  const [outcome, setOutcome] = useState<Outcome | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const writesDisabled = !!busy || !!outcome?.needsCheck;
  const pending = useRef<AbortController | null>(null);
  const generation = useRef(0);

  const nodeById = useMemo(
    () => new Map((graph?.nodes ?? []).map((n) => [n.uuid, n])),
    [graph],
  );

  const load = useCallback(
    async (search = '', source: 'auto' | 'search' | 'check' = 'auto') => {
      pending.current?.abort();
      const request = new AbortController();
      pending.current = request;
      const { signal } = request;
      try {
        const memParams = new URLSearchParams();
        if (resolvedProjectId) memParams.set('project_id', resolvedProjectId);
        if (search.trim()) memParams.set('q', search.trim());
        const memQuery = memParams.toString();

        const graphParams = new URLSearchParams();
        if (resolvedProjectId) graphParams.set('project_id', resolvedProjectId);
        const graphQuery = graphParams.toString();

        const [mems, g] = await Promise.all([
          routes.fetch<MemoryItemDto[]>(memQuery ? `/memories?${memQuery}` : '/memories', {
            signal,
          }),
          routes.fetch<GraphSliceDto>(graphQuery ? `/graph?${graphQuery}` : '/graph', { signal }),
        ]);
        if (signal.aborted) return;
        setMemories(mems);
        setGraph(g);
        setLoadError(null);
        if (source === 'check') setOutcome((previous) => (previous?.needsCheck ? null : previous));
        ui.withdrawNotice?.('memory-load', 'resolved');
      } catch (error) {
        if (signal.aborted) return;
        const denied =
          error &&
          typeof error === 'object' &&
          'status' in error &&
          (error.status === 401 || error.status === 403);
        if (denied) {
          setMemories([]);
          setGraph(null);
          ui.withdrawNotice?.('memory-load', 'removed');
          setLoadError(
            zh
              ? '当前无法访问记忆和知识图谱。'
              : 'Access to memories and the graph is unavailable.',
          );
          return;
        }
        const message = zh
          ? '无法刷新记忆和知识图谱。'
          : 'Memories and the graph could not be refreshed.';
        setLoadError(message);
        if (source === 'auto') {
          ui.publishNotice?.({
            id: 'memory-load',
            title: message,
            viewId: VIEW_ID,
            suppressWhenVisible: true,
            action: { id: 'open_record',  label: zh ? '查看记忆' : 'View memories', run: () => ui.navigate(VIEW_ID) },
          });
        }
      }
    },
    [routes, resolvedProjectId, ui, zh],
  );

  useEffect(() => {
    setBusy(null);
    setOutcome(null);
    setMemories([]);
    setGraph(null);
    setLoadError(null);
    setPendingDelete(null);
    setQuery('');
    setTitle('');
    setContent('');
    setTags('');
    return () => {
      generation.current++;
    };
  }, [sdk, activeSessionId]);

  useEffect(() => {
    void load();
    return () => pending.current?.abort();
  }, [load, activeSessionId, sdk]);

  async function write(kind: Mutation, perform: () => Promise<Outcome>) {
    if (writesDisabled) return;
    const started = generation.current;
    const current = () =>
      generation.current === started && sdk.scope.getSnapshot().sessionId === activeSessionId;
    setBusy(kind);
    setOutcome(null);
    try {
      const result = await perform();
      if (!current()) return;
      setOutcome(result);
      if (kind === 'save') {
        setTitle('');
        setContent('');
        setTags('');
      }
      await load(query);
    } catch (error) {
      if (!current()) return;
      const unavailable = kind === 'distill' && agentUnavailable(error);
      const messages = {
        save: zh
          ? '未能确认是否已保存。请先刷新记忆列表。'
          : 'Save could not be confirmed. Refresh the list before saving again.',
        delete: zh
          ? '未能确认是否已删除。请先刷新记忆列表。'
          : 'Deletion could not be confirmed. Refresh the list before deleting again.',
        distill: unavailable
          ? tr('memory.distillAgentUnavailable')
          : zh
            ? '未能确认提炼结果。请先刷新并核对记忆和图谱。'
            : 'Distillation could not be confirmed. Refresh and check memories and graph facts before trying again.',
      };
      setOutcome({ tone: 'err', text: messages[kind], needsCheck: !unavailable });
    } finally {
      if (current()) setBusy(null);
    }
  }

  function handleCreate(e: React.FormEvent) {
    e.preventDefault();
    if (!title.trim() || !content.trim()) return;
    void write('save', async () => {
      const saved = await routes.fetch<MemoryWriteDto>('/memories', {
        method: 'POST',
        body: JSON.stringify({
          project_id: resolvedProjectId || graph?.project_id || '',
          title: title.trim(),
          content: content.trim(),
          tags: tags
            .split(',')
            .map((t) => t.trim())
            .filter(Boolean),
        } satisfies CreateMemoryRequest),
      });
      if (saved.index_status === 'embedding_failed' || saved.index_status === 'index_failed') {
        return {
          tone: 'warn',
          text: zh
            ? '记忆已保存，但向量索引更新失败。'
            : 'Memory saved. The vector index could not be updated.',
        };
      }
      if (saved.index_status === 'superseded') {
        return {
          tone: 'warn',
          text: zh
            ? '记忆已保存。新的更改已取代本次索引更新。'
            : 'Memory saved. A newer change superseded this index update.',
        };
      }
      return { tone: 'ok', text: zh ? '记忆已保存。' : 'Memory saved.' };
    });
  }

  function handleDelete(id: string) {
    void write('delete', async () => {
      const result = await routes.fetch<{ deleted: boolean }>(
        `/memories/${encodeURIComponent(id)}`,
        {
          method: 'DELETE',
        },
      );
      if (!result.deleted) {
        return { tone: 'warn', text: zh ? '未找到这条记忆。' : 'Memory not found.' };
      }
      return { tone: 'ok', text: zh ? '记忆已删除。' : 'Memory deleted.' };
    });
  }

  function handleConfirmDelete() {
    const target = pendingDelete;
    setPendingDelete(null);
    if (target) handleDelete(target.id);
  }

  function handleDistill() {
    if (!activeSessionId) return;
    void write('distill', async () => {
      const res = await routes.fetch<DistillSessionResponse>(
        `/distill/${encodeURIComponent(activeSessionId)}`,
        { method: 'POST' },
      );
      if (res.session_id && res.session_id !== activeSessionId) throw new Error();
      const summary = res.skipped
        ? zh
          ? '已跳过本次提炼。'
          : 'Distillation skipped.'
        : zh
          ? `已提炼 ${res.memories_saved} 条记忆和 ${res.graph_edges_upserted} 条图谱关系（${res.latency_ms} 毫秒）。`
          : `Distilled ${res.memories_saved} memories & ${res.graph_edges_upserted} graph facts (${res.latency_ms}ms).`;
      const warning = res.index_failures
        ? zh
          ? `${res.index_failures} 项向量索引更新失败。`
          : ` ${res.index_failures} vector index updates failed.`
        : '';
      return { tone: warning ? 'warn' : 'ok', text: summary + warning };
    });
  }

  return (
    <div className="panel-stack">
      {outcome && (
        <div role={outcome.tone === 'err' ? 'alert' : 'status'} className={`pill ${outcome.tone}`}>
          {outcome.text}
        </div>
      )}
      {(loadError || outcome?.needsCheck) && (
        <div>
          {loadError && (
            <span role="status" className="pill warn">
              {loadError}
            </span>
          )}
          <button
            type="button"
            className="btn sm"
            disabled={!!busy}
            onClick={() => {
              if (outcome?.needsCheck) setQuery('');
              void load(outcome?.needsCheck ? '' : query, 'check');
            }}
          >
            {zh ? '刷新' : 'Refresh'}
          </button>
        </div>
      )}

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <Brain size={15} />
            {tr('memory.saveCardTitle')}
          </span>
          <button
            type="button"
            className="btn sm"
            disabled={!activeSessionId || writesDisabled}
            onClick={handleDistill}
          >
            <Sparkles size={12} />
            {busy === 'distill' ? tr('memory.distilling') : tr('memory.distillActiveSession')}
          </button>
        </div>
        <form onSubmit={handleCreate}>
          <fieldset
            disabled={writesDisabled}
            style={{
              minWidth: 0,
              display: 'flex',
              flexDirection: 'column',
              gap: 10,
              padding: 0,
              border: 0,
              margin: 0,
            }}
          >
            <input
              className="text-input"
              placeholder={tr('memory.titlePlaceholder')}
              value={title}
              onChange={(e) => setTitle(e.target.value)}
            />
            <textarea
              className="text-area"
              rows={2}
              placeholder={tr('memory.contentPlaceholder')}
              value={content}
              onChange={(e) => setContent(e.target.value)}
            />
            <div style={{ display: 'flex', gap: 8 }}>
              <input
                className="text-input"
                style={{ flex: 1, minWidth: 0 }}
                placeholder={tr('memory.tagsPlaceholder')}
                value={tags}
                onChange={(e) => setTags(e.target.value)}
              />
              <button
                type="submit"
                className="btn primary"
                disabled={!title.trim() || !content.trim()}
              >
                <Plus size={14} />
                {tr('memory.save')}
              </button>
            </div>
          </fieldset>
        </form>
      </section>

      <div style={{ display: 'flex', gap: 8 }}>
        <div className="sidebar-search" style={{ flex: 1 }}>
          <Search size={13} className="sidebar-search-icon" />
          <input
            className="text-input"
            style={{ width: '100%', paddingLeft: 32 }}
            disabled={!!busy}
            placeholder={tr('memory.searchPlaceholder')}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') void load(query, 'search');
            }}
          />
        </div>
        <button
          type="button"
          className="btn"
          disabled={!!busy}
          onClick={() => void load(query, 'search')}
        >
          <Search size={13} />
          {tr('memory.search')}
        </button>
      </div>

      <div className="panel-grid-2">
        <section className="card">
          <div className="card-title">
            <span className="card-title-left">
              <Brain size={15} />
              {tr('memory.memoriesTitle')}
            </span>
            <span className="count-badge">{memories.length}</span>
          </div>
          {memories.length === 0 ? (
            !loadError && <div className="empty-state">{tr('memory.noMemories')}</div>
          ) : (
            memories.map((m) => (
              <article key={m.id} className="sub-card">
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 8,
                  }}
                >
                  <strong>{m.title}</strong>
                  <button
                    type="button"
                    className="btn sm danger"
                    disabled={writesDisabled}
                    onClick={() => setPendingDelete(m)}
                    aria-label={tr('memory.deleteAriaLabel', { title: m.title })}
                  >
                    <Trash2 size={12} />
                  </button>
                </div>
                <div style={{ color: 'var(--text-secondary)', fontSize: 13 }}>{m.content}</div>
                {m.tags.length > 0 && (
                  <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
                    {m.tags.map((tag) => (
                      <span key={tag} className="pill">
                        {tag}
                      </span>
                    ))}
                  </div>
                )}
              </article>
            ))
          )}
        </section>

        <section className="card">
          <div className="card-title">
            <span className="card-title-left">
              <Network size={15} />
              {tr('memory.graphTitle')}
            </span>
            <span className="pill violet">
              {tr('memory.graphCounts', {
                nodes: graph?.nodes.length ?? 0,
                edges: graph?.edges.length ?? 0,
              })}
            </span>
          </div>
          {!graph || graph.nodes.length === 0 ? (
            !loadError && <div className="empty-state">{tr('memory.noGraphEntities')}</div>
          ) : (
            <>
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                {graph.nodes.map((n) => (
                  <div key={n.uuid} className="graph-node-row">
                    <div
                      style={{ display: 'inline-flex', alignItems: 'center', gap: 8, minWidth: 0 }}
                    >
                      <strong className="mono" style={{ color: 'var(--text-primary)' }}>
                        {n.name}
                      </strong>
                      <span className="pill violet">{n.entity_type}</span>
                    </div>
                    {n.summary && (
                      <span
                        style={{
                          color: 'var(--text-secondary)',
                          fontSize: 12,
                          overflow: 'hidden',
                          textOverflow: 'ellipsis',
                          whiteSpace: 'nowrap',
                        }}
                      >
                        {n.summary}
                      </span>
                    )}
                  </div>
                ))}
              </div>
              {graph.edges.length > 0 && (
                <div className="graph-edges-ledger">
                  <div className="form-label" style={{ color: 'var(--text-muted)' }}>
                    {tr('memory.edgesLedgerTitle')}
                  </div>
                  {graph.edges.map((e) => {
                    const sourceName = nodeById.get(e.source_uuid)?.name ?? e.source_uuid;
                    const targetName = nodeById.get(e.target_uuid)?.name ?? e.target_uuid;
                    return (
                      <div key={e.uuid} className="graph-edge-line">
                        <span style={{ color: 'var(--text-primary)' }} title={e.source_uuid}>
                          {sourceName}
                        </span>{' '}
                        <span style={{ color: 'var(--violet)' }}>--[{e.relation_type}]--&gt;</span>{' '}
                        <span style={{ color: 'var(--success-text)' }} title={e.target_uuid}>
                          {targetName}
                        </span>
                        : {e.fact}
                      </div>
                    );
                  })}
                </div>
              )}
            </>
          )}
        </section>
      </div>

      <ConfirmDialog
        open={pendingDelete !== null}
        destructive
        busy={busy === 'delete'}
        title={tr('memory.confirmDeleteTitle')}
        description={
          pendingDelete
            ? tr('memory.confirmDeleteDescription', { title: pendingDelete.title })
            : undefined
        }
        confirmLabel={tr('memory.confirmDeleteAction')}
        cancelLabel={tr('memory.cancel')}
        onConfirm={handleConfirmDelete}
        onCancel={() => setPendingDelete(null)}
      />
    </div>
  );
}
