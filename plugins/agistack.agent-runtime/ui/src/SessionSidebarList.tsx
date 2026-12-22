import { useState } from 'react';
import { Pin } from 'lucide-react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import type { SessionSearchHitDto } from '@agistack/plugin-contracts/generated/SessionSearchHitDto';
import type { SessionSummaryDto } from '@agistack/plugin-contracts/generated/SessionSummaryDto';
import { SessionMenu as LocalMenu } from './SessionMenu';

import type { SessionRuntimeStatus } from './sessionStore';
import { translateLocal } from './locale';

interface SessionSidebarListProps {
  SessionMenu?:typeof LocalMenu;
  sessions: string[];
  sessionSummaries: Record<string, SessionSummaryDto>;
  sessionStatusById: Record<string, SessionRuntimeStatus>;
  activeSessionId: string | null;
  searchQuery: string;
  searchHits: SessionSearchHitDto[];
  onSelect: (sessionId: string) => void;
}

export function SessionSidebarList({
  SessionMenu = LocalMenu, sessions, sessionSummaries, sessionStatusById, activeSessionId, searchQuery, searchHits, onSelect,
}: SessionSidebarListProps) {
  const { t, locale } = useI18n();
  const [archived, setArchived] = useState(false);
  const query = searchQuery.trim().toLowerCase();
  const hits = new Map(searchHits.map(hit => [hit.session_id, hit.snippet]));
  const visible = sessions.filter(id => {
    const meta = sessionSummaries[id];
    return Boolean(meta?.archived) === archived && (!query || hits.has(id) ||
      id.toLowerCase().includes(query) || meta?.title?.toLowerCase().includes(query));
  }).sort((a,b) => Number(!!sessionSummaries[b]?.pinned) - Number(!!sessionSummaries[a]?.pinned));

  return <>
    <div className="segmented-control">
      {[false, true].map(value => <button type="button" key={String(value)}
        aria-pressed={archived === value} className={archived === value ? 'active' : ''}
        onClick={() => setArchived(value)}>
        {t(value ? 'session.archived' : 'session.active')}
      </button>)}
    </div>
    <div className="session-list">
      {visible.length === 0 && <span className="session-hit-snippet">{t('session.noResults')}</span>}
      {visible.map(id => {
        const meta = sessionSummaries[id];
        const status = sessionStatusById[id];
        const statusLabel =
          status === 'awaiting_approval'
            ? translateLocal('session.statusAwaitingApproval', locale, t)
            : status === 'running'
              ? translateLocal('session.statusRunning', locale, t)
              : status === 'error'
                ? translateLocal('session.statusError', locale, t)
                : null;
        return <div key={id} className="session-row" data-testid={`session-item-${id}`}>
          <button type="button" title={id} onClick={() => onSelect(id)}
            className={`session-item session-item-hit ${id === activeSessionId ? 'active' : ''}`}>
            <span className="session-row-title">
              {meta?.pinned && <Pin size={11} />} {meta?.title || id}
              {statusLabel && (
                <span
                  className={`status-dot ${status === 'error' ? 'err' : status === 'awaiting_approval' ? 'warn' : 'ok'}`}
                  title={statusLabel}
                  aria-label={statusLabel}
                  data-session-status={status}
                />
              )}
            </span>
            {query && hits.has(id) && <span className="session-hit-snippet">{hits.get(id)}</span>}
          </button>
          <SessionMenu id={id} />
        </div>;
      })}
    </div>
  </>;
}
