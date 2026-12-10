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
  onOpenPlanSidebar?: () => void;
  todos: TodoItemDto[];
  showTodos?: boolean;
}

export function ChatStatusCards({
  lineageOpen,
  lineage,
  onCloseLineage,
  onSelectSession,
  plan,
  onApprovePlan,
  onOpenPlanSidebar,
  todos,
  showTodos = true,
}: ChatStatusCardsProps): React.JSX.Element {
  const [planFeedback, setPlanFeedback] = useState('');
  const completedTodos = todos.filter((t) => t.status === 'completed').length;
  const todoPct = todos.length > 0 ? Math.round((completedTodos / todos.length) * 100) : 0;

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
              Close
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

      {plan && plan.status === 'pending_approval' && (
        <section className="plan-card" data-testid="plan-review-card">
          <div className="hitl-header">
            <span className="hitl-title-group">
              <span className="pill warn caps">pending approval</span>
              <FileText size={14} style={{ color: 'var(--warning-text)' }} />
              <strong>
                Plan Review v{plan.version}: {plan.title}
              </strong>
            </span>
            <span className="hitl-status">
              <span className="status-dot warn" />
              plan_gate
            </span>
          </div>
          <pre className="code-well" style={{ maxHeight: 240, overflowY: 'auto' }}>
            {plan.content_markdown}
          </pre>
          <div className="hitl-actions">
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
            {onOpenPlanSidebar && (
              <button type="button" className="btn ghost" onClick={onOpenPlanSidebar}>
                Inspect Plan in Sidebar
              </button>
            )}
          </div>
        </section>
      )}

      {showTodos && todos.length > 0 && (
        <section className="card checklist-card" data-testid="todo-checklist">
          <div className="card-title">
            <span className="card-title-left">
              <ClipboardList size={14} />
              Live Checklist
            </span>
            <span className="pill ok">
              {completedTodos}/{todos.length} done
            </span>
          </div>
          <div className="checklist-track" aria-hidden="true">
            <div className="checklist-fill" style={{ width: `${todoPct}%` }} />
          </div>
          <div className="checklist-items">
            {todos.map((item) => (
              <div
                key={item.id}
                className={`checklist-row ${item.status === 'completed' ? 'done' : ''}`}
              >
                <span>{item.content}</span>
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
        </section>
      )}
    </>
  );
}
