import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { Brain, Network, Plus, Search, Sparkles, Trash2 } from 'lucide-react';
import { useI18n, usePluginScope, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { ConfirmDialog } from '@agistack/ui-primitives';

import type { CreateMemoryRequest } from '@agistack/memory-graph-contracts/generated/CreateMemoryRequest';
import type { DistillSessionResponse } from '@agistack/plugin-contracts/generated/DistillSessionResponse';
import type { GraphSliceDto } from '@agistack/memory-graph-contracts/generated/GraphSliceDto';
import type { MemoryWriteDto } from '@agistack/memory-graph-contracts/generated/MemoryWriteDto';
import type { MemoryItemDto } from '@agistack/memory-graph-contracts/generated/MemoryItemDto';
import { lookupMemoryGraphMessage, type MemoryGraphMessageKey } from './locale';

type Translator = (key: MemoryGraphMessageKey, params?: Record<string, string | number>) => string;

function distillationError(error: unknown, tr: Translator): string {
  if (
    error && typeof error === 'object'
    && 'status' in error && error.status === 503
    && 'bodyText' in error && typeof error.bodyText === 'string'
  ) {
    try {
      if (JSON.parse(error.bodyText)?.code === 'agent_unavailable') {
        return tr('memory.distillAgentUnavailable');
      }
    } catch {
      // Do not display the raw response body.
    }
  }
  return tr('memory.distillFailed', { error: String(error) });
}

export function MemoryGraphPanel({ sdk }: { sdk: PluginUiSdk }): React.JSX.Element {
  const { routes, auth } = sdk;
  const { sessionId: activeSessionId } = usePluginScope(sdk);
  const i18n = useI18n();
  const tr = useCallback<Translator>(
    (key, params) => {
      const hostVal = i18n.t(key, params);
      if (hostVal !== key) return hostVal;
      return lookupMemoryGraphMessage(i18n.locale, key, params);
    },
    [i18n],
  );
  const resolvedProjectId = auth.getPrincipal()?.tenant_id?.trim() || '';
  const [memories, setMemories] = useState<MemoryItemDto[]>([]);
  const [graph, setGraph] = useState<GraphSliceDto | null>(null);
  const [query, setQuery] = useState('');
  const [title, setTitle] = useState('');
  const [content, setContent] = useState('');
  const [tags, setTags] = useState('');
  const [distilling, setDistilling] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [pendingDelete, setPendingDelete] = useState<MemoryItemDto | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [indexNotice, setIndexNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const nodeById = useMemo(
    () => new Map((graph?.nodes ?? []).map((n) => [n.uuid, n])),
    [graph],
  );

  const load = useCallback(
    async (search?: string) => {
      try {
        setError(null);
        const memParams = new URLSearchParams();
        if (resolvedProjectId) memParams.set('project_id', resolvedProjectId);
        if (search && search.trim()) memParams.set('q', search.trim());
        const memQuery = memParams.toString();

        const graphParams = new URLSearchParams();
        if (resolvedProjectId) graphParams.set('project_id', resolvedProjectId);
        const graphQuery = graphParams.toString();

        const [mems, g] = await Promise.all([
          routes.fetch<MemoryItemDto[]>(memQuery ? `/memories?${memQuery}` : '/memories'),
          routes.fetch<GraphSliceDto>(graphQuery ? `/graph?${graphQuery}` : '/graph'),
        ]);
        setMemories(mems);
        setGraph(g);
      } catch (err) {
        setError(String(err));
      }
    },
    [routes, resolvedProjectId],
  );

  useEffect(() => {
    void load();
  }, [load]);

  const handleCreate = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (!title.trim() || !content.trim()) return;
    try {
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
      setIndexNotice(
        saved.index_status === 'embedding_failed' || saved.index_status === 'index_failed'
          ? tr('memory.indexUpdateFailed')
          : saved.index_status === 'superseded'
            ? tr('memory.indexSuperseded')
            : null,
      );
      setTitle('');
      setContent('');
      setTags('');
      await load(query);
    } catch (err) {
      setError(String(err));
    }
  };

  const handleDelete = async (id: string): Promise<void> => {
    setDeleting(true);
    try {
      await routes.fetch<{ deleted: boolean }>(`/memories/${encodeURIComponent(id)}`, {
        method: 'DELETE',
      });
      await load(query);
    } catch (err) {
      setError(String(err));
    } finally {
      setDeleting(false);
    }
  };

  const handleConfirmDelete = (): void => {
    const target = pendingDelete;
    setPendingDelete(null);
    if (target) void handleDelete(target.id);
  };

  const handleDistill = async (): Promise<void> => {
    if (!activeSessionId) return;
    setDistilling(true);
    setNotice(null);
    try {
      setError(null);
      const res = await routes.fetch<DistillSessionResponse>(
        `/distill/${encodeURIComponent(activeSessionId)}`,
        { method: 'POST' },
      );
      setIndexNotice(
        res.index_failures ? tr('memory.distillIndexFailures', { count: res.index_failures }) : null,
      );
      setNotice(
        res.skipped
          ? tr('memory.distillSkipped', { rationale: res.rationale })
          : tr('memory.distillSuccess', {
              memories: res.memories_saved,
              edges: res.graph_edges_upserted,
              latency: res.latency_ms,
            }),
      );
      await load(query);
    } catch (err) {
      setError(distillationError(err, tr));
    } finally {
      setDistilling(false);
    }
  };

  return (
    <div className="panel-stack">
      {indexNotice && <span role="status" className="pill warn">{indexNotice}</span>}
      {notice && (
        <div>
          <span className="pill ok">{notice}</span>
        </div>
      )}
      {error && (
        <div>
          <span role="alert" className="pill err">{error}</span>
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
            disabled={!activeSessionId || distilling}
            onClick={() => void handleDistill()}
          >
            <Sparkles size={12} />
            {distilling ? tr('memory.distilling') : tr('memory.distillActiveSession')}
          </button>
        </div>
        <form
          onSubmit={(e) => void handleCreate(e)}
          style={{ display: 'flex', flexDirection: 'column', gap: 10 }}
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
            <button type="submit" className="btn primary">
              <Plus size={14} />
              {tr('memory.save')}
            </button>
          </div>
        </form>
      </section>

      <div style={{ display: 'flex', gap: 8 }}>
        <div className="sidebar-search" style={{ flex: 1 }}>
          <Search size={13} className="sidebar-search-icon" />
          <input
            className="text-input"
            style={{ width: '100%', paddingLeft: 32 }}
            placeholder={tr('memory.searchPlaceholder')}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') void load(query);
            }}
          />
        </div>
        <button type="button" className="btn" onClick={() => void load(query)}>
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
            <div className="empty-state">{tr('memory.noMemories')}</div>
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
                    disabled={deleting}
                    onClick={() => setPendingDelete(m)}
                    aria-label={tr('memory.deleteAriaLabel', { title: m.title })}
                  >
                    <Trash2 size={12} />
                  </button>
                </div>
                <div style={{ color: 'var(--text-secondary)', fontSize: 13 }}>{m.content}</div>
                {m.tags.length > 0 && (
                  <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
                    {m.tags.map((t) => (
                      <span key={t} className="pill">
                        {t}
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
            <div className="empty-state">{tr('memory.noGraphEntities')}</div>
          ) : (
            <>
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                {graph.nodes.map((n) => (
                  <div key={n.uuid} className="graph-node-row">
                    <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8, minWidth: 0 }}>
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
        busy={deleting}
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
