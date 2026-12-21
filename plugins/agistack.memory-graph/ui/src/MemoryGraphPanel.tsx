import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Brain, Network, Plus, Search, Sparkles, Trash2 } from 'lucide-react';
import { usePluginScope } from '@agistack/plugin-ui-sdk';

import type { CreateMemoryRequest } from '@agistack/memory-graph-contracts/generated/CreateMemoryRequest';
import type { DistillSessionResponse } from '@agistack/plugin-contracts/generated/DistillSessionResponse';
import type { GraphSliceDto } from '@agistack/memory-graph-contracts/generated/GraphSliceDto';
import type { MemoryWriteDto } from '@agistack/memory-graph-contracts/generated/MemoryWriteDto';
import type { MemoryItemDto } from '@agistack/memory-graph-contracts/generated/MemoryItemDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

const VIEW_ID = 'agistack.memory-graph:memory';
type Mutation = 'save' | 'delete' | 'distill';
type Outcome = { tone: 'ok' | 'warn' | 'err'; text: string; needsCheck?: boolean };

function agentUnavailable(error: unknown): boolean {
  if (
    error && typeof error === 'object'
    && 'status' in error && error.status === 503
    && 'bodyText' in error && typeof error.bodyText === 'string'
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
  const { routes, ui } = sdk;
  const { sessionId: activeSessionId, locale } = usePluginScope(sdk);
  const zh = locale.startsWith('zh');
  const [memories, setMemories] = useState<MemoryItemDto[]>([]);
  const [graph, setGraph] = useState<GraphSliceDto | null>(null);
  const [query, setQuery] = useState('');
  const [title, setTitle] = useState('');
  const [content, setContent] = useState('');
  const [tags, setTags] = useState('');
  const [busy, setBusy] = useState<Mutation | null>(null);
  const [outcome, setOutcome] = useState<Outcome | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const writesDisabled = !!busy || !!outcome?.needsCheck;
  const pending = useRef<AbortController | null>(null);
  const generation = useRef(0);

  const load = useCallback(
    async (search = '', source: 'auto' | 'search' | 'check' = 'auto') => {
      pending.current?.abort();
      const request = new AbortController();
      pending.current = request;
      const { signal } = request;
      try {
        const params = new URLSearchParams({ project_id: 'default' });
        if (search.trim()) params.set('q', search.trim());
        const [mems, g] = await Promise.all([
          routes.fetch<MemoryItemDto[]>(`/memories?${params.toString()}`, { signal }),
          routes.fetch<GraphSliceDto>('/graph?project_id=default', { signal }),
        ]);
        if (signal.aborted) return;
        setMemories(mems);
        setGraph(g);
        setLoadError(null);
        if (source === 'check') setOutcome(previous => previous?.needsCheck ? null : previous);
        ui.withdrawNotice?.('memory-load', 'resolved');
      } catch (error) {
        if (signal.aborted) return;
        const denied = error && typeof error === 'object' && 'status' in error
          && (error.status === 401 || error.status === 403);
        if (denied) {
          setMemories([]);
          setGraph(null);
          ui.withdrawNotice?.('memory-load', 'removed');
          setLoadError(zh ? '当前无法访问记忆和知识图谱。' : 'Access to memories and the graph is unavailable.');
          return;
        }
        const title = zh ? '无法刷新记忆和知识图谱。' : 'Memories and the graph could not be refreshed.';
        setLoadError(title);
        if (source === 'auto') ui.publishNotice?.({
          id: 'memory-load', title, viewId: VIEW_ID, suppressWhenVisible: true,
          action: { label: zh ? '查看记忆' : 'View memories', run: () => ui.navigate(VIEW_ID) },
        });
      }
    },
    [routes, ui, zh],
  );

  useEffect(() => {
    setBusy(null);
    setOutcome(null);
    setMemories([]);
    setGraph(null);
    setLoadError(null);
    setQuery('');
    setTitle('');
    setContent('');
    setTags('');
    return () => { generation.current++; };
  }, [sdk, activeSessionId]);

  useEffect(() => {
    void load();
    return () => pending.current?.abort();
  }, [load, activeSessionId, sdk]);

  async function write(kind: Mutation, perform: () => Promise<Outcome>) {
    if (writesDisabled) return;
    const started = generation.current;
    const current = () => generation.current === started && sdk.scope.getSnapshot().sessionId === activeSessionId;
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
        save: zh ? '未能确认是否已保存。请先刷新记忆列表。' : 'Save could not be confirmed. Refresh the list before saving again.',
        delete: zh ? '未能确认是否已删除。请先刷新记忆列表。' : 'Deletion could not be confirmed. Refresh the list before deleting again.',
        distill: unavailable
          ? zh ? '请启用 Agent Runtime 后再提炼。已保存的记忆和图谱仍可查看。'
            : 'Enable Agent Runtime to distill this session. Saved memories and graph data remain available.'
          : zh ? '未能确认提炼结果。请先刷新并核对记忆和图谱。'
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
          project_id: 'default',
          title: title.trim(),
          content: content.trim(),
          tags: tags.split(',').map((t) => t.trim()).filter(Boolean),
        } satisfies CreateMemoryRequest),
      });
      if (saved.index_status === 'embedding_failed' || saved.index_status === 'index_failed') {
        return { tone: 'warn', text: zh ? '记忆已保存，但向量索引更新失败。' : 'Memory saved. The vector index could not be updated.' };
      }
      if (saved.index_status === 'superseded') {
        return { tone: 'warn', text: zh ? '记忆已保存。新的更改已取代本次索引更新。' : 'Memory saved. A newer change superseded this index update.' };
      }
      return { tone: 'ok', text: zh ? '记忆已保存。' : 'Memory saved.' };
    });
  }

  function handleDelete(id: string) {
    void write('delete', async () => {
      const result = await routes.fetch<{ deleted: boolean }>(`/memories/${encodeURIComponent(id)}`, {
        method: 'DELETE',
      });
      if (!result.deleted) return { tone: 'warn', text: zh ? '未找到这条记忆。' : 'Memory not found.' };
      return { tone: 'ok', text: zh ? '记忆已删除。' : 'Memory deleted.' };
    });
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
        ? zh ? '已跳过本次提炼。' : 'Distillation skipped.'
        : zh ? `已提炼 ${res.memories_saved} 条记忆和 ${res.graph_edges_upserted} 条图谱关系（${res.latency_ms} 毫秒）。`
          : `Distilled ${res.memories_saved} memories & ${res.graph_edges_upserted} graph facts (${res.latency_ms}ms).`;
      const warning = res.index_failures
        ? zh ? `${res.index_failures} 项向量索引更新失败。` : ` ${res.index_failures} vector index updates failed.`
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
          {loadError && <span role="status" className="pill warn">{loadError}</span>}
          <button type="button" className="btn sm" disabled={!!busy} onClick={() => {
            if (outcome?.needsCheck) setQuery('');
            void load(outcome?.needsCheck ? '' : query, 'check');
          }}>
            {zh ? '刷新' : 'Refresh'}
          </button>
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
            disabled={!activeSessionId || writesDisabled}
            onClick={handleDistill}
          >
            <Sparkles size={12} />
            {busy === 'distill' ? zh ? '提炼中…' : 'Distilling...' : zh ? '提炼当前会话' : 'Distill Active Session'}
          </button>
        </div>
        <form onSubmit={handleCreate}>
          <fieldset disabled={writesDisabled} style={{ minWidth: 0, display: 'flex', flexDirection: 'column', gap: 10, padding: 0, border: 0, margin: 0 }}>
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
            placeholder="Full-text search memories..."
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') void load(query, 'search');
            }}
          />
        </div>
        <button type="button" className="btn" disabled={!!busy} onClick={() => void load(query, 'search')}>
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
            !loadError && <div className="empty-state">No memories recorded yet.</div>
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
                    onClick={() => handleDelete(m.id)}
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
            !loadError && <div className="empty-state">No graph entities yet.</div>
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
