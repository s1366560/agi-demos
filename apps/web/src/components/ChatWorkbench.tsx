import React, { useRef, useState } from 'react';
import {
  AlertTriangle,
  CheckCircle2,
  ClipboardList,
  CornerDownLeft,
  Download,
  FileText,
  GitFork,
  Paperclip,
  Send,
  Shield,
  Square,
  X,
  Zap,
} from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { ApprovalCard } from '@/components/ApprovalCard';
import { ToolCard } from '@/components/ToolCard';
import { apiClient } from '@/services/apiClient';
import { SlotHost } from '@/slots/SlotRegistry';
import { useSessionStore } from '@/stores/sessionStore';

import type { AttachmentMetaDto } from '@/generated/AttachmentMetaDto';
import type { PendingApprovalDto } from '@/generated/PendingApprovalDto';
import type { SessionEventDto } from '@/generated/SessionEventDto';
import type { TodoItemDto } from '@/generated/TodoItemDto';

export interface ChatWorkbenchProps {
  onSend: (message: string, attachmentIds?: string[]) => void;
  onSteer: (message: string) => void;
  onCancel: () => void;
  onFork: () => void;
  onResolveApproval?: (callId: string, decision: string, text?: string) => void;
  onChangePermissionPreset?: (preset: string) => void;
  onChangeExecutionMode?: (mode: 'execute' | 'plan') => void;
  onApprovePlan?: (approve: boolean, feedback?: string) => void;
}

function isRenderableMessage(ev: SessionEventDto): boolean {
  return (
    ev.event_type === 'user_message' ||
    ev.event_type === 'assistant_message' ||
    ev.event_type === 'system_message'
  );
}

function readFileAsBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = typeof reader.result === 'string' ? reader.result : '';
      const idx = result.indexOf(',');
      resolve(idx >= 0 ? result.slice(idx + 1) : result);
    };
    reader.onerror = () => reject(reader.error ?? new Error('failed to read file'));
    reader.readAsDataURL(file);
  });
}

const EMPTY_EVENTS: SessionEventDto[] = [];
const EMPTY_APPROVALS: PendingApprovalDto[] = [];
const EMPTY_TODOS: TodoItemDto[] = [];
const EMPTY_ATTACHMENTS: AttachmentMetaDto[] = [];

export function ChatWorkbench({
  onSend,
  onSteer,
  onCancel,
  onFork,
  onResolveApproval,
  onChangePermissionPreset,
  onChangeExecutionMode,
  onApprovePlan,
}: ChatWorkbenchProps): React.JSX.Element {
  const [draft, setDraft] = useState('');
  const [planFeedback, setPlanFeedback] = useState('');
  const [stagedAttachments, setStagedAttachments] = useState<AttachmentMetaDto[]>([]);
  const [uploading, setUploading] = useState(false);
  const [uploadErr, setUploadErr] = useState<string | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  const {
    activeSessionId,
    events,
    snapshot,
    approvals,
    executionMode,
    plan,
    todos,
    sessionAttachments,
    streaming,
    presets,
    selectedPresetId,
    permissionPreset,
    setSelectedPresetId,
    setSessionAttachments,
  } = useSessionStore(
    useShallow((s) => {
      const sid = s.activeSessionId;
      return {
        activeSessionId: sid,
        events: sid ? (s.eventsBySession[sid] ?? EMPTY_EVENTS) : EMPTY_EVENTS,
        snapshot: sid ? s.snapshotsBySession[sid] : undefined,
        approvals: sid ? (s.approvalsBySession[sid] ?? EMPTY_APPROVALS) : EMPTY_APPROVALS,
        executionMode: sid ? (s.modeBySession[sid] ?? 'execute') : 'execute',
        plan: sid ? (s.planBySession[sid] ?? null) : null,
        todos: sid ? (s.todosBySession[sid] ?? EMPTY_TODOS) : EMPTY_TODOS,
        sessionAttachments: sid
          ? (s.attachmentsBySession[sid] ?? EMPTY_ATTACHMENTS)
          : EMPTY_ATTACHMENTS,
        streaming: sid ? s.streamingBySession[sid] : undefined,
        presets: s.presets,
        selectedPresetId: s.selectedPresetId,
        permissionPreset: s.permissionPreset,
        setSelectedPresetId: s.setSelectedPresetId,
        setSessionAttachments: s.setSessionAttachments,
      };
    }),
  );

  const isStreaming = Boolean(streaming?.active);
  const awaitingHuman =
    snapshot?.last_turn_end_reason === 'awaiting_human' ||
    (snapshot?.pending_hitl_calls.length ?? 0) > 0 ||
    approvals.length > 0;

  const completedTodos = todos.filter((t) => t.status === 'completed').length;

  const handleAttachFiles = async (files: FileList | null): Promise<void> => {
    if (!files || files.length === 0 || !activeSessionId) return;
    setUploading(true);
    setUploadErr(null);
    try {
      const uploaded: AttachmentMetaDto[] = [];
      for (const file of Array.from(files)) {
        const b64 = await readFileAsBase64(file);
        const meta = await apiClient.uploadAttachment({
          session_id: activeSessionId,
          filename: file.name,
          mime_type: file.type || 'application/octet-stream',
          data_base64: b64,
        });
        uploaded.push(meta);
      }
      setStagedAttachments((prev) => [...prev, ...uploaded]);
      setSessionAttachments(activeSessionId, [...sessionAttachments, ...uploaded]);
    } catch (err) {
      setUploadErr(`Attachment upload failed: ${String(err)}`);
    } finally {
      setUploading(false);
      if (fileInputRef.current) fileInputRef.current.value = '';
    }
  };

  const submit = (): void => {
    const trimmed = draft.trim();
    if (!trimmed) return;
    if (isStreaming) {
      onSteer(trimmed);
    } else if (stagedAttachments.length > 0) {
      onSend(
        trimmed,
        stagedAttachments.map((a) => a.id),
      );
      setStagedAttachments([]);
    } else {
      onSend(trimmed);
    }
    setDraft('');
  };

  return (
    <>
      <div className="topbar">
        <div className="topbar-left">
          <span className="mono" style={{ color: 'var(--text-secondary)' }}>
            {activeSessionId ?? 'no session selected'}
          </span>
          {snapshot && (
            <div className="usage-bar">
              <span>turn {snapshot.current_turn}</span>
              <span>in {snapshot.total_usage.prompt_tokens}</span>
              <span>out {snapshot.total_usage.completion_tokens}</span>
              <span>cache_r {snapshot.total_usage.cached_tokens}</span>
              <span>cache_w {snapshot.total_usage.cache_write_tokens}</span>
            </div>
          )}
        </div>

        <div className="topbar-right">
          <div
            role="group"
            aria-label="Execution mode"
            style={{
              display: 'inline-flex',
              borderRadius: 6,
              border: '1px solid var(--border-strong)',
              overflow: 'hidden',
            }}
          >
            <button
              type="button"
              className="btn"
              style={{
                border: 'none',
                borderRadius: 0,
                padding: '5px 9px',
                fontSize: 12,
                background: executionMode === 'execute' ? 'var(--accent)' : 'transparent',
                color: executionMode === 'execute' ? '#fff' : 'var(--text-secondary)',
              }}
              onClick={() => onChangeExecutionMode?.('execute')}
            >
              Execute
            </button>
            <button
              type="button"
              className="btn"
              style={{
                border: 'none',
                borderRadius: 0,
                padding: '5px 9px',
                fontSize: 12,
                background: executionMode === 'plan' ? 'var(--warning)' : 'transparent',
                color: executionMode === 'plan' ? '#0b0f17' : 'var(--text-secondary)',
              }}
              onClick={() => onChangeExecutionMode?.('plan')}
            >
              Plan
            </button>
          </div>

          <label
            style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}
            title="Live tool execution permission tier"
          >
            <Shield size={14} style={{ color: 'var(--text-muted)' }} />
            <select
              aria-label="Permission preset"
              className="select-input"
              value={permissionPreset}
              onChange={(e) => onChangePermissionPreset?.(e.target.value)}
            >
              <option value="read_only">Read Only</option>
              <option value="workspace_write">Workspace Write</option>
              <option value="full_access">Full Access</option>
            </select>
          </label>
          {presets.length > 0 && (
            <select
              aria-label="Agent preset"
              className="select-input"
              value={selectedPresetId ?? ''}
              onChange={(e) => setSelectedPresetId(e.target.value || null)}
            >
              {presets.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.display_name} ({p.model})
                </option>
              ))}
            </select>
          )}
          <button
            type="button"
            className="btn"
            disabled={!activeSessionId}
            onClick={onFork}
            title="Zero-copy fork current session"
          >
            <GitFork size={14} />
            Fork
          </button>
          {activeSessionId && (
            <a
              className="btn"
              href={apiClient.exportSessionUrl(activeSessionId, 'md')}
              download={`${activeSessionId}.md`}
              title="Export session transcript as Markdown"
              style={{ textDecoration: 'none' }}
            >
              <Download size={13} />
              MD
            </a>
          )}
          <SlotHost name="header.actions" props={{ sessionId: activeSessionId }} />
        </div>
      </div>

      <div className="workspace-body">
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

        {approvals.length > 0 ? (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
            {approvals.map((item) => (
              <ApprovalCard
                key={item.call_id}
                approval={item}
                onResolve={(callId, decision, text) =>
                  onResolveApproval?.(callId, decision, text)
                }
              />
            ))}
          </div>
        ) : (
          awaitingHuman && (
            <div className="hitl-banner" role="alert">
              <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
                <AlertTriangle size={16} />
                <span>
                  Session paused awaiting human decision
                  {snapshot && snapshot.pending_hitl_calls.length > 0
                    ? ` (${snapshot.pending_hitl_calls.join(', ')})`
                    : ''}. Send a response below to resume.
                </span>
              </span>
            </div>
          )
        )}

        <div className="message-list">
          {events.filter(isRenderableMessage).length === 0 && !streaming && (
            <div className="empty-state">
              Start a conversation with AGI Stack. Messages, tool cards, plans, todos, and local attachments stream directly from the unified Rust harness.
            </div>
          )}

          {events.filter(isRenderableMessage).map((ev) => {
            const isUser = ev.event_type === 'user_message';
            return (
              <div key={ev.seq} className={`message-card ${isUser ? 'user' : ''}`}>
                <div className="message-role">
                  <span>{ev.event_type.replace('_message', '')}</span>
                  <span className="mono">#{ev.seq}</span>
                </div>
                <div className="message-body">{ev.text ?? ''}</div>
              </div>
            );
          })}

          {streaming && (streaming.text || streaming.thinking || streaming.active) && (
            <div className="message-card streaming" data-testid="streaming-message">
              <div className="message-role">
                <span>assistant (streaming)</span>
                <span className="mono">
                  turn {streaming.turn} · step {streaming.step}
                </span>
              </div>
              {streaming.thinking && <div className="thinking-box">{streaming.thinking}</div>}
              <div className="message-body">{streaming.text || '...'}</div>
            </div>
          )}
        </div>

        {snapshot && snapshot.tool_cards.length > 0 && (
          <div className="tool-grid">
            {snapshot.tool_cards.map((card) => (
              <ToolCard key={card.call_id} card={card} />
            ))}
          </div>
        )}
      </div>

      <SlotHost name="chat.composer_wrap" props={{ sessionId: activeSessionId, isStreaming }}>
        <div className="composer">
          {uploadErr && (
            <div className="pill err" style={{ marginBottom: 6 }}>
              {uploadErr}
            </div>
          )}
          {stagedAttachments.length > 0 && (
            <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap', marginBottom: 8 }}>
              {stagedAttachments.map((att) => (
                <span
                  key={att.id}
                  className="pill ok"
                  style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}
                >
                  {att.mime_type.startsWith('image/') && (
                    <img
                      src={att.url}
                      alt={att.filename}
                      style={{ width: 18, height: 18, borderRadius: 3, objectFit: 'cover' }}
                    />
                  )}
                  <span>{att.filename}</span>
                  <button
                    type="button"
                    aria-label={`Remove ${att.filename}`}
                    style={{
                      background: 'transparent',
                      border: 'none',
                      padding: 0,
                      cursor: 'pointer',
                      display: 'inline-flex',
                    }}
                    onClick={() =>
                      setStagedAttachments((prev) => prev.filter((x) => x.id !== att.id))
                    }
                  >
                    <X size={11} />
                  </button>
                </span>
              ))}
            </div>
          )}
          <div className="composer-inner">
            <input
              ref={fileInputRef}
              type="file"
              aria-label="Attach local file"
              multiple
              style={{ display: 'none' }}
              onChange={(e) => void handleAttachFiles(e.target.files)}
            />
            <button
              type="button"
              className="btn"
              disabled={!activeSessionId || uploading}
              onClick={() => fileInputRef.current?.click()}
              title="Attach local image or file (stored locally in data_dir/blobs)"
            >
              <Paperclip size={14} />
            </button>
            <textarea
              className="text-area composer-input"
              placeholder={
                isStreaming
                  ? 'Type mid-turn steer guidance (applied on next step)...'
                  : executionMode === 'plan'
                    ? 'Plan Mode (read-only): ask AGI Stack to inspect files and submit an implementation plan...'
                    : 'Ask AGI Stack to inspect files, run tools, search memory, or coordinate subagents...'
              }
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !e.shiftKey) {
                  e.preventDefault();
                  submit();
                }
              }}
            />
            {isStreaming && (
              <button
                type="button"
                className="btn danger"
                onClick={onCancel}
                title="Cancel active turn"
              >
                <Square size={14} />
                Stop
              </button>
            )}
            <button
              type="button"
              className="btn primary"
              disabled={!draft.trim()}
              onClick={submit}
            >
              {isStreaming ? (
                <>
                  <Zap size={14} />
                  Steer
                </>
              ) : (
                <>
                  <Send size={14} />
                  Send
                  <CornerDownLeft size={12} />
                </>
              )}
            </button>
          </div>
        </div>
      </SlotHost>
    </>
  );
}
