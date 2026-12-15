import React from 'react';
import { GitBranch, X } from 'lucide-react';

import { useI18n } from '@agistack/plugin-ui-sdk';

import type { SessionLineageDto } from '@agistack/plugin-contracts/generated/SessionLineageDto';

export interface ChatStatusCardsProps {
  lineageOpen: boolean;
  lineage: SessionLineageDto | null;
  onCloseLineage: () => void;
  onSelectSession?: (sessionId: string) => void;
}

export function ChatStatusCards({
  lineageOpen,
  lineage,
  onCloseLineage,
  onSelectSession,
}: ChatStatusCardsProps): React.JSX.Element {
  const { t } = useI18n();
  return (
    <>
      {lineageOpen && (
        <section className="card" data-testid="lineage-popover" style={{ padding: 14 }}>
          <div className="card-title">
            <span className="card-title-left">
              <GitBranch size={14} />
              Session Fork Lineage
            </span>
            <button type="button" className="btn ghost sm" onClick={onCloseLineage}>
              <X size={12} />
              {t('common.close')}
            </button>
          </div>
          {!lineage ? (
            <div style={{ fontSize: 12.5, color: 'var(--text-muted)' }}>
              Loading session lineage...
            </div>
          ) : (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8, fontSize: 12.5 }}>
              <div style={{ display: 'flex', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                <span style={{ color: 'var(--text-muted)' }}>Ancestors:</span>
                {lineage.ancestors.length === 0 ? (
                  <span className="mono">root session</span>
                ) : (
                  lineage.ancestors.map((anc) => (
                    <button
                      key={anc}
                      type="button"
                      className="btn sm"
                      onClick={() => onSelectSession?.(anc)}
                    >
                      {anc}
                    </button>
                  ))
                )}
              </div>
              <div style={{ display: 'flex', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
                <span style={{ color: 'var(--text-muted)' }}>Forked Children:</span>
                {lineage.children.length === 0 ? (
                  <span className="mono">none</span>
                ) : (
                  lineage.children.map((ch) => (
                    <button
                      key={ch}
                      type="button"
                      className="btn sm"
                      onClick={() => onSelectSession?.(ch)}
                    >
                      {ch}
                    </button>
                  ))
                )}
              </div>
            </div>
          )}
        </section>
      )}

    </>
  );
}
