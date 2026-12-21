import React, { useCallback, useEffect, useState } from 'react';
import { Brain, Network, Plus, Search, Sparkles, Trash2 } from 'lucide-react';
import { usePluginScope } from '@agistack/plugin-ui-sdk';

import type { CreateMemoryRequest } from '@agistack/memory-graph-contracts/generated/CreateMemoryRequest';
import type { DistillSessionResponse } from '@agistack/plugin-contracts/generated/DistillSessionResponse';
import type { GraphSliceDto } from '@agistack/memory-graph-contracts/generated/GraphSliceDto';
import type { MemoryWriteDto } from '@agistack/memory-graph-contracts/generated/MemoryWriteDto';
import type { MemoryItemDto } from '@agistack/memory-graph-contracts/generated/MemoryItemDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

function distillationError(error: unknown): string {
  if (
    error && typeof error === 'object'
    && 'status' in error && error.status === 503
    && 'bodyText' in error && typeof error.bodyText === 'string'
  ) {
    try {
      if (JSON.parse(error.bodyText)?.code === 'agent_unavailable') {
        return 'Enable Agent Runtime to distill this session. Saved memories and graph data remain available.';
      }
    } catch {
      // Do not display the raw response body.
    }
  }
  return `Distillation failed: ${String(error)}`;
}

export function MemoryGraphPanel({ sdk }: { sdk: PluginUiSdk }): React.JSX.Element {
  const { routes } = sdk;
  const { sessionId: activeSessionId } = usePluginScope(sdk);
  const [memories, setMemories] = useState<MemoryItemDto[]>([]);
  const [graph, setGraph] = useState<GraphSliceDto | null>(null);
  const [query, setQuery] = useState('');
  const [title, setTitle] = useState('');
  const [content, setContent] = useState('');
  const [tags, setTags] = useState('');
  const [distilling, setDistilling] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [indexNotice, setIndexNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(
    async (search?: string) => {
      try {
        setError(null);
        const params = new URLSearchParams({ project_id: 'default' });
        if (search && search.trim()) params.set('q', search.trim());
        const [mems, g] = await Promise.all([
          routes.fetch<MemoryItemDto[]>(`/memories?${params.toString()}`),
          routes.fetch<GraphSliceDto>(`/graph?project_id=${encodeURIComponent('default')}`),
        ]);
        setMemories(mems);
        setGraph(g);
      } catch (err) {
        setError(String(err));
      }
    },
    [routes],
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
          project_id: 'default',
          title: title.trim(),
          content: content.trim(),
          tags: tags
            .split(',')
            .map((t) => t.trim())
            .filter(Boolean),
        } satisfies CreateMemoryRequest),
      });
      setIndexNotice(saved.index_status === 'embedding_failed' || saved.index_status === 'index_failed'
        ? 'Memory saved. The vector index could not be updated.'
        : saved.index_status === 'superseded' ? 'A newer change superseded this index update.' : null);
      setTitle('');
      setContent('');
      setTags('');
      await load(query);
    } catch (err) {
      setError(String(err));
    }
  };

  const handleDelete = async (id: string): Promise<void> => {
    try {
      await routes.fetch<{ deleted: boolean }>(`/memories/${encodeURIComponent(id)}`, {
        method: 'DELETE',
      });
      await load(query);
    } catch (err) {
      setError(String(err));
    }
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
      setIndexNotice(res.index_failures ? `${res.index_failures} vector index updates failed.` : null);
      setNotice(
        res.skipped
          ? `Distillation skipped: ${res.rationale}`
          : `Distilled ${res.memories_saved} memories & ${res.graph_edges_upserted} graph facts (${res.latency_ms}ms).`,
      );
      await load(query);
    } catch (err) {
      setError(distillationError(err));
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
            Save Memory (Hybrid Vector + FTS5)
          </span>
          <button
            type="button"
            className="btn sm"
            disabled={!activeSessionId || distilling}
            onClick={() => void handleDistill()}
          >
            <Sparkles size={12} />
            {distilling ? 'Distilling...' : 'Distill Active Session'}
          </button>
        </div>
        <form
          onSubmit={(e) => void handleCreate(e)}
          style={{ display: 'flex', flexDirection: 'column', gap: 10 }}
        >
          <input
            className="text-input"
            placeholder="Title"
            value={title}
            onChange={(e) => setTitle(e.target.value)}
          />
          <textarea
            className="text-area"
            rows={2}
            placeholder="Memory content..."
            value={content}
            onChange={(e) => setContent(e.target.value)}
          />
          <div style={{ display: 'flex', gap: 8 }}>
            <input
              className="text-input"
              style={{ flex: 1, minWidth: 0 }}
              placeholder="Tags (comma-separated)"
              value={tags}
              onChange={(e) => setTags(e.target.value)}
            />
            <button type="submit" className="btn primary" disabled={!title.trim() || !content.trim()}>
              <Plus size={14} />
              Save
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
            placeholder="Full-text search memories..."
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') void load(query);
            }}
          />
        </div>
        <button type="button" className="btn" onClick={() => void load(query)}>
          <Search size={13} />
          Search
        </button>
      </div>

      <div className="panel-grid-2">
        <section className="card">
          <div className="card-title">
            <span className="card-title-left">
              <Brain size={15} />
              Memories
            </span>
            <span className="count-badge">{memories.length}</span>
          </div>
          {memories.length === 0 ? (
            <div className="empty-state">No memories recorded yet.</div>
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
                    onClick={() => void handleDelete(m.id)}
                    aria-label={`Delete memory ${m.title}`}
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
              Knowledge Graph
            </span>
            <span className="pill violet">
              {graph ? `${graph.nodes.length} nodes · ${graph.edges.length} edges` : '0 nodes · 0 edges'}
            </span>
          </div>
          {!graph || graph.nodes.length === 0 ? (
            <div className="empty-state">No graph entities yet.</div>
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
                    Relation Edges Ledger
                  </div>
                  {graph.edges.map((e) => (
                    <div key={e.uuid} className="graph-edge-line">
                      <span style={{ color: 'var(--text-primary)' }}>{e.source_uuid}</span>{' '}
                      <span style={{ color: 'var(--violet)' }}>--[{e.relation_type}]--&gt;</span>{' '}
                      <span style={{ color: 'var(--success-text)' }}>{e.target_uuid}</span>: {e.fact}
                    </div>
                  ))}
                </div>
              )}
            </>
          )}
        </section>
      </div>
    </div>
  );
}
