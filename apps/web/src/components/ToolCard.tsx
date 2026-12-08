import React from 'react';
import { FileDiff, Layers, Search, Terminal, Wrench } from 'lucide-react';

import { SlotHost } from '@/slots/SlotRegistry';

import type { ToolCardDto } from '@/generated/ToolCardDto';

export interface ToolCardProps {
  card: ToolCardDto;
}

function statusBadgeClass(status: string, isError: boolean): string {
  if (isError || status === 'failed') return 'pill err';
  if (status === 'succeeded') return 'pill ok';
  return 'pill warn';
}

function DefaultToolCard({ card }: ToolCardProps): React.JSX.Element {
  const view = card.view;
  const badgeClass = statusBadgeClass(card.status, card.is_error);

  return (
    <div className={`tool-card ${card.is_error ? 'failed' : ''}`} data-testid={`tool-card-${card.call_id}`}>
      <div className="tool-card-header">
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
          {view?.card === 'diff' && <FileDiff size={14} />}
          {view?.card === 'terminal' && <Terminal size={14} />}
          {view?.card === 'search' && <Search size={14} />}
          {view?.card === 'mcp_app' && <Layers size={14} />}
          {(!view || view.card === 'generic') && <Wrench size={14} />}
          <span>{view?.title ?? card.name}</span>
        </span>
        <span className={badgeClass}>{card.status}</span>
      </div>

      {view?.card === 'diff' && (
        <div className="diff-stats">
          <span className="mono">{view.path}</span>
          <span className="diff-add">+{view.added_lines}</span>
          <span className="diff-del">-{view.removed_lines}</span>
        </div>
      )}

      {view?.card === 'terminal' && (
        <div className="mono" style={{ color: 'var(--text-secondary)' }}>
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

      <div className="mono" style={{ color: 'var(--text-muted)', fontSize: 11 }}>
        turn {card.turn} · step {card.step} · {card.name}
      </div>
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
