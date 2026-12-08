import React, { useState } from 'react';
import { Check, Pencil, Trash2, X } from 'lucide-react';

import type { SessionSearchHitDto } from '@/generated/SessionSearchHitDto';
import type { SessionSummaryDto } from '@/generated/SessionSummaryDto';

export interface SessionSidebarListProps {
  sessions: string[];
  sessionSummaries: Record<string, SessionSummaryDto>;
  activeSessionId: string | null;
  searchQuery: string;
  searchHits: SessionSearchHitDto[];
  onSelect: (sessionId: string) => void;
  onRename: (sessionId: string, title: string) => Promise<void>;
  onDelete: (sessionId: string) => Promise<void>;
}

export function SessionSidebarList({
  sessions,
  sessionSummaries,
  activeSessionId,
  searchQuery,
  searchHits,
  onSelect,
  onRename,
  onDelete,
}: SessionSidebarListProps): React.JSX.Element {
  const [editingSessionId, setEditingSessionId] = useState<string | null>(null);
  const [editingTitle, setEditingTitle] = useState('');

  const submitRename = async (sid: string): Promise<void> => {
    const trimmed = editingTitle.trim();
    if (!trimmed) {
      setEditingSessionId(null);
      return;
    }
    await onRename(sid, trimmed);
    setEditingSessionId(null);
  };

  return (
    <div className="session-list">
      {searchQuery.trim() ? (
        searchHits.length === 0 ? (
          <div style={{ padding: '6px 10px', fontSize: 12, color: 'var(--text-muted)' }}>
            No FTS matches
          </div>
        ) : (
          searchHits.map((hit, idx) => (
            <button
              key={`${hit.session_id}-${hit.seq}-${idx}`}
              type="button"
              className={`session-item ${hit.session_id === activeSessionId ? 'active' : ''}`}
              style={{ flexDirection: 'column', alignItems: 'flex-start', gap: 2 }}
              onClick={() => onSelect(hit.session_id)}
            >
              <span className="mono" style={{ fontSize: 11 }}>
                {hit.session_id} #{hit.seq}
              </span>
              <span
                style={{
                  fontSize: 11,
                  color: 'var(--text-muted)',
                  overflow: 'hidden',
                  textOverflow: 'ellipsis',
                  maxWidth: '100%',
                }}
              >
                {hit.snippet}
              </span>
            </button>
          ))
        )
      ) : (
        sessions.map((sid) => {
          const meta = sessionSummaries[sid];
          const displayName = meta?.title?.trim() ? meta.title : sid;
          const isEditing = editingSessionId === sid;
          return (
            <div key={sid} className="session-row">
              {isEditing ? (
                <form
                  style={{ display: 'flex', alignItems: 'center', gap: 4, flex: 1 }}
                  onSubmit={(e) => {
                    e.preventDefault();
                    void submitRename(sid);
                  }}
                >
                  <input
                    aria-label={`Rename session ${sid}`}
                    className="text-input"
                    style={{ flex: 1, minWidth: 0, padding: '3px 6px', fontSize: 12 }}
                    value={editingTitle}
                    onChange={(e) => setEditingTitle(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Escape') setEditingSessionId(null);
                    }}
                    autoFocus
                  />
                  <button type="submit" className="session-action-btn" aria-label="Save title">
                    <Check size={12} />
                  </button>
                  <button
                    type="button"
                    className="session-action-btn"
                    aria-label="Cancel rename"
                    onClick={() => setEditingSessionId(null)}
                  >
                    <X size={12} />
                  </button>
                </form>
              ) : (
                <>
                  <button
                    type="button"
                    className={`session-item ${sid === activeSessionId ? 'active' : ''}`}
                    title={meta?.parent_session_id ? `Forked from ${meta.parent_session_id}` : sid}
                    onClick={() => onSelect(sid)}
                  >
                    <span
                      className={meta?.title ? '' : 'mono'}
                      style={{
                        overflow: 'hidden',
                        textOverflow: 'ellipsis',
                        whiteSpace: 'nowrap',
                      }}
                    >
                      {displayName}
                    </span>
                  </button>
                  <button
                    type="button"
                    className="session-action-btn"
                    aria-label={`Edit title for ${sid}`}
                    title="Rename session"
                    onClick={() => {
                      setEditingSessionId(sid);
                      setEditingTitle(meta?.title ?? '');
                    }}
                  >
                    <Pencil size={11} />
                  </button>
                  <button
                    type="button"
                    className="session-action-btn"
                    aria-label={`Delete session ${sid}`}
                    title="Delete session"
                    onClick={() => void onDelete(sid)}
                  >
                    <Trash2 size={11} />
                  </button>
                </>
              )}
            </div>
          );
        })
      )}
    </div>
  );
}
