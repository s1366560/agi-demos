import React, { useState } from 'react';
import { ChevronDown, ChevronRight, FileDiff, Layers, Search, Terminal, Wrench } from 'lucide-react';

import { SlotHost } from '@agistack/plugin-ui-sdk';

import type { ToolCardDto } from '@agistack/plugin-contracts/generated/ToolCardDto';

export interface ToolCardProps {
  card: ToolCardDto;
}

function statusBadgeClass(status: string, isError: boolean): string {
  if (isError || status === 'failed') return 'pill err';
  if (status === 'succeeded') return 'pill ok';
  return 'pill warn';
}

function DefaultToolCard({ card }: ToolCardProps): React.JSX.Element {
  const [expanded, setExpanded] = useState(false);
  const view = card.view;
  const badgeClass = statusBadgeClass(card.status, card.is_error);

  return (
    <div
      className={`tool-card ${card.is_error ? 'failed' : ''}`}
      data-testid={`tool-card-${card.call_id}`}
    >
      <div className="tool-card-header">
        <span className="tool-card-title">
          {view?.card === 'diff' && <FileDiff size={14} style={{ color: 'var(--success-text)' }} />}
          {view?.card === 'terminal' && <Terminal size={14} style={{ color: 'var(--text-secondary)' }} />}
          {view?.card === 'search' && <Search size={14} style={{ color: 'var(--text-secondary)' }} />}
          {view?.card === 'mcp_app' && <Layers size={14} style={{ color: 'var(--violet)' }} />}
          {(!view || view.card === 'generic') && (
            <Wrench size={14} style={{ color: 'var(--text-secondary)' }} />
          )}
          <span>{view?.title ?? card.name}</span>
        </span>
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
          <span className={badgeClass}>{card.status}</span>
          <button
            type="button"
            className="session-action-btn"
            aria-label={expanded ? `Hide details for ${card.name}` : `Inspect details for ${card.name}`}
            aria-expanded={expanded}
            onClick={() => setExpanded((v) => !v)}
          >
            {expanded ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
          </button>
        </span>
      </div>

      {view?.card === 'diff' && (
        <div className="diff-stats">
          <span
            className="mono"
            style={{ color: 'var(--text-secondary)', overflow: 'hidden', textOverflow: 'ellipsis' }}
          >
            {view.path}
          </span>
          <span className="diff-add">+{view.added_lines}</span>
          <span className="diff-del">-{view.removed_lines}</span>
        </div>
      )}

      {view?.card === 'terminal' && (
        <div
          className="mono"
          style={{ color: 'var(--text-secondary)', overflow: 'hidden', textOverflow: 'ellipsis' }}
        >
          $ {view.command}
          {view.exit_code !== null && ` (exit ${view.exit_code})`}
        </div>
      )}

      {view?.card === 'search' && (
        <div className="mono" style={{ color: 'var(--text-secondary)' }}>
          query: &quot;{view.query}&quot; · {view.hit_count} hits
        </div>
      )}

      {view?.card === 'mcp_app' && (
        <div className="mono" style={{ color: 'var(--text-secondary)' }}>
          mcp app: {view.app_id}
        </div>
      )}

      {view?.card === 'generic' && view.summary && (
        <div style={{ color: 'var(--text-secondary)', fontSize: 12 }}>{view.summary}</div>
      )}

      <div className="tool-card-footer">
        turn {card.turn} · step {card.step} · {card.name}
      </div>

      {expanded && (
        <pre
          className="code-well"
          data-testid={`tool-card-details-${card.call_id}`}
          style={{ fontSize: 11.5, maxHeight: 200, overflowY: 'auto' }}
        >
          {JSON.stringify(
            {
              call_id: card.call_id,
              name: card.name,
              status: card.status,
              is_error: card.is_error,
              view: card.view ?? null,
            },
            null,
            2,
          )}
        </pre>
      )}
    </div>
  );
}

export function ToolCard({ card }: ToolCardProps): React.JSX.Element {
  return (
    <SlotHost
      name="chat.tool_card"
      matchKey={card.view?.card ?? card.name}
      props={{ card }}
      fallback={<DefaultToolCard card={card} />}
    />
  );
}
