import React, { useCallback, useEffect, useState } from 'react';
import { Network, Plus, Search, Sparkles, Trash2 } from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { apiClient } from '@/services/apiClient';
import { useSessionStore } from '@/stores/sessionStore';

import type { GraphSliceDto } from '@/generated/GraphSliceDto';
import type { MemoryItemDto } from '@/generated/MemoryItemDto';

export function MemoryGraphPanel(): React.JSX.Element {
  const { activeSessionId } = useSessionStore(
    useShallow((s) => ({
      activeSessionId: s.activeSessionId,
    })),
  );
  const [memories, setMemories] = useState<MemoryItemDto[]>([]);
  const [graph, setGraph] = useState<GraphSliceDto | null>(null);
  const [query, setQuery] = useState('');
  const [title, setTitle] = useState('');
  const [content, setContent] = useState('');
  const [tags, setTags] = useState('');
  const [distilling, setDistilling] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async (search?: string) => {
    try {
      setError(null);
      const [mems, g] = await Promise.all([
        apiClient.listMemories('default', search),
        apiClient.getGraphSlice('default'),
      ]);
      setMemories(mems);
      setGraph(g);
    } catch (err) {
      setError(String(err));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const handleCreate = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (!title.trim() || !content.trim()) return;
    try {
      await apiClient.createMemory({
        project_id: 'default',
        title: title.trim(),
        content: content.trim(),
        tags: tags
          .split(',')
          .map((t) => t.trim())
          .filter(Boolean),
      });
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
      await apiClient.deleteMemory(id);
      await load(query);
    } catch (err) {
      setError(String(err));
    }
  };

  const handleDistill = async (): Promise<void> => {
    if (!activeSessionId) return;
    setDistilling(true);
    try {
      setError(null);
      const res = await apiClient.distillSession(activeSessionId);
      setNotice(
        res.skipped
          ? `Distillation skipped: ${res.rationale}`
          : `Distilled ${res.memories_saved} memories & ${res.graph_edges_upserted} graph facts (${res.latency_ms}ms).`,
      );
      await load(query);
    } catch (err) {
      setError(`Distillation failed: ${String(err)}`);
    } finally {
      setDistilling(false);
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
      {notice && <div className="pill ok">{notice}</div>}
      {error && <div className="pill err">{error}</div>}

      <div className="card">
        <div className="card-title">
          <span>Save Memory (Hybrid Vector + FTS5)</span>
          <button
            type="button"
            className="btn"
            style={{ padding: '4px 9px', fontSize: 12 }}
            disabled={!activeSessionId || distilling}
            onClick={() => void handleDistill()}
          >
            <Sparkles size={12} />
            {distilling ? 'Distilling...' : 'Distill Active Session'}
          </button>
        </div>
        <form onSubmit={(e) => void handleCreate(e)} style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
          <input
            className="text-input"
            placeholder="Title"
            value={title}
            onChange={(e) => setTitle(e.target.value)}
          />
          <textarea
            className="text-area"
            rows={3}
            placeholder="Memory content..."
            value={content}
            onChange={(e) => setContent(e.target.value)}
          />
          <div style={{ display: 'flex', gap: 8 }}>
            <input
              className="text-input"
              style={{ flex: 1 }}
              placeholder="Tags (comma-separated)"
              value={tags}
              onChange={(e) => setTags(e.target.value)}
            />
            <button type="submit" className="btn primary">
              <Plus size={14} />
              Save
            </button>
          </div>
        </form>
      </div>

      <div style={{ display: 'flex', gap: 8 }}>
        <input
          className="text-input"
          style={{ flex: 1 }}
          placeholder="Full-text search memories..."
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') void load(query);
          }}
        />
        <button type="button" className="btn" onClick={() => void load(query)}>
          <Search size={14} />
          Search
        </button>
      </div>

      <div className="panel-grid">
        <div className="card">
          <div className="card-title">
            <span>Memories</span>
            <span className="pill">{memories.length}</span>
          </div>
          {memories.length === 0 ? (
            <div style={{ color: 'var(--text-muted)' }}>No memories recorded yet.</div>
          ) : (
            memories.map((m) => (
              <div
                key={m.id}
                style={{
                  padding: 10,
                  borderRadius: 8,
                  background: 'var(--bg-elevated)',
                  border: '1px solid var(--border-subtle)',
                  display: 'flex',
                  flexDirection: 'column',
                  gap: 6,
                }}
              >
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                  <strong>{m.title}</strong>
                  <button
                    type="button"
                    className="btn danger"
                    style={{ padding: '4px 8px' }}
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
              </div>
            ))
          )}
        </div>

        <div className="card">
          <div className="card-title">
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <Network size={15} />
              Knowledge Graph
            </span>
            <span className="pill">
              {graph ? `${graph.nodes.length} nodes · ${graph.edges.length} edges` : '0'}
            </span>
          </div>
          {!graph || graph.nodes.length === 0 ? (
            <div style={{ color: 'var(--text-muted)' }}>No graph entities yet.</div>
          ) : (
            <>
              {graph.nodes.map((n) => (
                <div key={n.uuid} style={{ padding: 8, background: 'var(--bg-elevated)', borderRadius: 6 }}>
                  <div>
                    <strong>{n.name}</strong> <span className="pill">{n.entity_type}</span>
                  </div>
                  {n.summary && (
                    <div style={{ color: 'var(--text-secondary)', fontSize: 12 }}>{n.summary}</div>
                  )}
                </div>
              ))}
              {graph.edges.map((e) => (
                <div key={e.uuid} className="mono" style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                  {e.source_uuid} --[{e.relation_type}]--&gt; {e.target_uuid}: {e.fact}
                </div>
              ))}
            </>
          )}
        </div>
      </div>
    </div>
  );
}
