import React, { useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  Command,
  CornerDownLeft,
  Download,
  FileCode,
  GitBranch,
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
import { ChatStatusCards } from '@/components/ChatStatusCards';
import { MarkdownBody } from '@/components/MarkdownBody';
import { ToolCard } from '@/components/ToolCard';
import { apiClient } from '@/services/apiClient';
import { SlotHost } from '@/slots/SlotRegistry';
import { useSessionStore } from '@/stores/sessionStore';

import type { AttachmentMetaDto } from '@/generated/AttachmentMetaDto';
import type { PendingApprovalDto } from '@/generated/PendingApprovalDto';
import type { SessionEventDto } from '@/generated/SessionEventDto';
import type { SessionLineageDto } from '@/generated/SessionLineageDto';
import type { TodoItemDto } from '@/generated/TodoItemDto';
import type { WorkspaceFileEntryDto } from '@/generated/WorkspaceFileEntryDto';

export interface ChatWorkbenchProps {
  onSend: (message: string, attachmentIds?: string[]) => void;
  onSteer: (message: string) => void;
  onCancel: () => void;
  onFork: () => void;
  onResolveApproval?: (callId: string, decision: string, text?: string) => void;
  onChangePermissionPreset?: (preset: string) => void;
  onChangeExecutionMode?: (mode: 'execute' | 'plan') => void;
  onApprovePlan?: (approve: boolean, feedback?: string) => void;
  onSelectSession?: (sessionId: string) => void;
  onReloadWorkspace?: () => void;
  onOpenCommandPalette?: () => void;
}

interface SlashCommandSpec {
  cmd: string;
  description: string;
}

const SLASH_COMMANDS: SlashCommandSpec[] = [
  { cmd: '/plan', description: 'Switch active session to Plan Mode (read-only)' },
  { cmd: '/execute', description: 'Switch active session to Execute Mode' },
  { cmd: '/fork', description: 'Zero-copy fork current session' },
  { cmd: '/reload', description: 'Hot-reload skills, workflows, and AGENTS.md rules' },
  { cmd: '/export-md', description: 'Download Markdown transcript' },
  { cmd: '/export-jsonl', description: 'Download JSONL event log' },
  { cmd: '/clear', description: 'Clear composer input' },
];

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
  onSelectSession,
  onReloadWorkspace,
  onOpenCommandPalette,
}: ChatWorkbenchProps): React.JSX.Element {
  const [draft, setDraft] = useState('');
  const [stagedAttachments, setStagedAttachments] = useState<AttachmentMetaDto[]>([]);
  const [uploading, setUploading] = useState(false);
  const [uploadErr, setUploadErr] = useState<string | null>(null);
  const [lineageOpen, setLineageOpen] = useState(false);
  const [lineage, setLineage] = useState<SessionLineageDto | null>(null);
  const [atSuggestions, setAtSuggestions] = useState<WorkspaceFileEntryDto[]>([]);
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  const {
    activeSessionId,
    activeSummary,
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
        activeSummary: sid ? s.sessionSummaries[sid] : undefined,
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

  const atMatch = useMemo(() => {
    if (draft.trimStart().startsWith('/')) return null;
    const m = draft.match(/(?:^|\s)@([\w./-]*)$/);
    return m ? m[1] : null;
  }, [draft]);

  const slashSuggestions = useMemo(() => {
    const trimmed = draft.trimStart();
    if (!trimmed.startsWith('/') || trimmed.includes(' ')) return [];
    const lower = trimmed.toLowerCase();
    return SLASH_COMMANDS.filter((s) => s.cmd.startsWith(lower));
  }, [draft]);

  useEffect(() => {
    if (atMatch === null) {
      setAtSuggestions([]);
      return;
    }
    const timer = setTimeout(() => {
      void apiClient
        .searchWorkspaceFiles(atMatch, 10)
        .then(setAtSuggestions)
        .catch(() => setAtSuggestions([]));
    }, 100);
    return () => clearTimeout(timer);
  }, [atMatch]);

  useEffect(() => {
    setLineageOpen(false);
    setLineage(null);
  }, [activeSessionId]);

  const toggleLineage = async (): Promise<void> => {
    if (!activeSessionId) return;
    if (lineageOpen) {
      setLineageOpen(false);
      return;
    }
    setLineageOpen(true);
    try {
      const data = await apiClient.getSessionLineage(activeSessionId);
      setLineage(data);
    } catch {
      setLineage(null);
    }
  };

  const applyAtSuggestion = (path: string): void => {
    setDraft((prev) => prev.replace(/@[\w./-]*$/, `@${path} `));
    setAtSuggestions([]);
  };

  const executeSlashCommand = (cmd: string): boolean => {
    switch (cmd) {
      case '/plan':
        onChangeExecutionMode?.('plan');
        setDraft('');
        return true;
      case '/execute':
        onChangeExecutionMode?.('execute');
        setDraft('');
        return true;
      case '/fork':
        onFork();
        setDraft('');
        return true;
      case '/reload':
        if (onReloadWorkspace) {
          onReloadWorkspace();
        } else {
          void apiClient.reloadWorkspaceExtensions().catch(() => {});
        }
        setDraft('');
        return true;
      case '/export-md':
        if (activeSessionId && typeof window !== 'undefined') {
          window.open(apiClient.exportSessionUrl(activeSessionId, 'md'), '_blank');
        }
        setDraft('');
        return true;
      case '/export-jsonl':
        if (activeSessionId && typeof window !== 'undefined') {
          window.open(apiClient.exportSessionUrl(activeSessionId, 'jsonl'), '_blank');
        }
        setDraft('');
        return true;
      case '/clear':
        setDraft('');
        return true;
      default:
        return false;
    }
  };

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
    if (trimmed.startsWith('/') && executeSlashCommand(trimmed.toLowerCase())) {
      return;
    }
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
    setAtSuggestions([]);
  };

  return (
    <>
      <div className="topbar">
        <div className="topbar-left">
          <span className="mono" style={{ color: 'var(--text-secondary)' }}>
            {activeSummary?.title
              ? `${activeSummary.title} (${activeSessionId})`
              : (activeSessionId ?? 'no session selected')}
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
          <button
            type="button"
            className="btn"
            aria-label="Session lineage"
            disabled={!activeSessionId}
            onClick={() => void toggleLineage()}
            title="Inspect session fork tree (ancestors & children)"
          >
            <GitBranch size={13} />
            Lineage
          </button>
          {activeSessionId && (
            <>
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
              <a
                className="btn"
                href={apiClient.exportSessionUrl(activeSessionId, 'jsonl')}
                download={`${activeSessionId}.jsonl`}
                title="Export session event log as JSONL"
                style={{ textDecoration: 'none' }}
              >
                JSONL
              </a>
            </>
          )}
          {onOpenCommandPalette && (
            <button
              type="button"
              className="btn"
              onClick={onOpenCommandPalette}
              title="Open Command Palette (Cmd/Ctrl+K)"
            >
              <Command size={13} />K
            </button>
          )}
          <SlotHost name="header.actions" props={{ sessionId: activeSessionId }} />
        </div>
      </div>

      <div className="workspace-body">
        <ChatStatusCards
          lineageOpen={lineageOpen}
          lineage={lineage}
          onCloseLineage={() => setLineageOpen(false)}
          onSelectSession={onSelectSession}
          plan={plan}
          onApprovePlan={onApprovePlan}
          todos={todos}
        />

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
              Start a conversation with AGI Stack. Type `@` to reference workspace files, `/` for quick commands, or press `Cmd/Ctrl+K` for the command palette.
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
                <MarkdownBody text={ev.text ?? ''} />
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
              <MarkdownBody text={streaming.text || '...'} />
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
          {slashSuggestions.length > 0 && (
            <div className="composer-popover" data-testid="slash-popover">
              {slashSuggestions.map((item) => (
                <button
                  key={item.cmd}
                  type="button"
                  className="popover-row"
                  onClick={() => executeSlashCommand(item.cmd)}
                >
                  <span className="mono" style={{ color: '#a5b4fc' }}>
                    {item.cmd}
                  </span>
                  <span style={{ color: 'var(--text-secondary)' }}>{item.description}</span>
                </button>
              ))}
            </div>
          )}

          {atSuggestions.length > 0 && (
            <div className="composer-popover" data-testid="at-file-popover">
              {atSuggestions.map((file) => (
                <button
                  key={file.path}
                  type="button"
                  className="popover-row"
                  onClick={() => applyAtSuggestion(file.path)}
                >
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                    <FileCode size={12} style={{ color: 'var(--text-muted)' }} />
                    <span className="mono">{file.path}</span>
                  </span>
                  <span className="mono" style={{ color: 'var(--text-muted)', fontSize: 11 }}>
                    {file.size_bytes} B
                  </span>
                </button>
              ))}
            </div>
          )}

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
                    ? 'Plan Mode (read-only): ask AGI Stack to inspect files (@file) and submit a plan...'
                    : 'Ask AGI Stack to inspect files (@file), run /plan, or coordinate subagents...'
              }
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Tab' && atSuggestions.length > 0) {
                  e.preventDefault();
                  applyAtSuggestion(atSuggestions[0].path);
                } else if (e.key === 'Enter' && !e.shiftKey) {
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
