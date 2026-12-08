import React, { useState } from 'react';
import { CheckCircle2, ClipboardList, FileText, GitBranch, X } from 'lucide-react';

import type { PlanDocumentDto } from '@/generated/PlanDocumentDto';
import type { SessionLineageDto } from '@/generated/SessionLineageDto';
import type { TodoItemDto } from '@/generated/TodoItemDto';

export interface ChatStatusCardsProps {
  lineageOpen: boolean;
  lineage: SessionLineageDto | null;
  onCloseLineage: () => void;
  onSelectSession?: (sessionId: string) => void;
  plan: PlanDocumentDto | null;
  onApprovePlan?: (approve: boolean, feedback?: string) => void;
  todos: TodoItemDto[];
}

export function ChatStatusCards({
  lineageOpen,
  lineage,
  onCloseLineage,
  onSelectSession,
  plan,
  onApprovePlan,
  todos,
}: ChatStatusCardsProps): React.JSX.Element {
  const [planFeedback, setPlanFeedback] = useState('');
  const completedTodos = todos.filter((t) => t.status === 'completed').length;

  return (
    <>
      {lineageOpen && (
        <div className="card" data-testid="lineage-popover" style={{ padding: 12 }}>
          <div className="card-title">
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <GitBranch size={14} />
              Session Fork Lineage
            </span>
            <button
              type="button"
              className="btn"
              style={{ padding: '2px 7px', fontSize: 11 }}
              onClick={onCloseLineage}
            >
              <X size={11} />
              Close
            </button>
          </div>
          {!lineage ? (
            <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              Loading session lineage...
            </div>
          ) : (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 6, fontSize: 12 }}>
              <div>
                <span style={{ color: 'var(--text-muted)' }}>Ancestors: </span>
                {lineage.ancestors.length === 0 ? (
                  <span className="mono">root session</span>
                ) : (
                  lineage.ancestors.map((anc) => (
                    <button
                      key={anc}
                      type="button"
                      className="btn"
                      style={{ padding: '2px 7px', fontSize: 11, marginRight: 6 }}
                      onClick={() => onSelectSession?.(anc)}
                    >
                      {anc}
                    </button>
                  ))
                )}
              </div>
              <div>
                <span style={{ color: 'var(--text-muted)' }}>Forked Children: </span>
                {lineage.children.length === 0 ? (
                  <span className="mono">none</span>
                ) : (
                  lineage.children.map((ch) => (
                    <button
                      key={ch}
                      type="button"
                      className="btn"
                      style={{ padding: '2px 7px', fontSize: 11, marginRight: 6 }}
                      onClick={() => onSelectSession?.(ch)}
                    >
                      {ch}
                    </button>
                  ))
                )}
              </div>
            </div>
          )}
        </div>
      )}

      {plan && plan.status === 'pending_approval' && (
        <div className="card" style={{ borderColor: 'var(--warning)' }} data-testid="plan-review-card">
          <div className="card-title">
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <FileText size={15} />
              Plan Review v{plan.version}: {plan.title}
            </span>
            <span className="pill warn">pending approval</span>
          </div>
          <pre
            className="mono"
            style={{
              margin: 0,
              padding: 10,
              borderRadius: 6,
              background: 'var(--bg-canvas)',
              fontSize: 12,
              whiteSpace: 'pre-wrap',
              maxHeight: 240,
              overflowY: 'auto',
            }}
          >
            {plan.content_markdown}
          </pre>
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center' }}>
            <input
              aria-label="Plan feedback"
              className="text-input"
              style={{ flex: 1, minWidth: 180 }}
              placeholder="Optional feedback or revision notes..."
              value={planFeedback}
              onChange={(e) => setPlanFeedback(e.target.value)}
            />
            <button
              type="button"
              className="btn primary"
              onClick={() => {
                onApprovePlan?.(true, planFeedback.trim() || undefined);
                setPlanFeedback('');
              }}
            >
              <CheckCircle2 size={14} />
              Approve &amp; Execute
            </button>
            <button
              type="button"
              className="btn danger"
              onClick={() => {
                onApprovePlan?.(false, planFeedback.trim() || undefined);
                setPlanFeedback('');
              }}
            >
              Request Revision
            </button>
          </div>
        </div>
      )}

      {todos.length > 0 && (
        <div className="card" data-testid="todo-checklist" style={{ padding: 12 }}>
          <div className="card-title" style={{ marginBottom: 6 }}>
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <ClipboardList size={14} />
              Live Checklist
            </span>
            <span className="pill ok">
              {completedTodos}/{todos.length} done
            </span>
          </div>
          <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            {todos.map((item) => (
              <div
                key={item.id}
                style={{
                  display: 'flex',
                  justifyContent: 'space-between',
                  alignItems: 'center',
                  fontSize: 12,
                  padding: '4px 8px',
                  borderRadius: 6,
                  background: 'var(--bg-elevated)',
                }}
              >
                <span
                  style={{
                    textDecoration: item.status === 'completed' ? 'line-through' : 'none',
                    color:
                      item.status === 'completed' ? 'var(--text-muted)' : 'var(--text-primary)',
                  }}
                >
                  {item.content}
                </span>
                <span
                  className={
                    item.status === 'completed'
                      ? 'pill ok'
                      : item.status === 'in_progress'
                        ? 'pill warn'
                        : 'pill'
                  }
                >
                  {item.status}
                </span>
              </div>
            ))}
          </div>
        </div>
      )}
    </>
  );
}
