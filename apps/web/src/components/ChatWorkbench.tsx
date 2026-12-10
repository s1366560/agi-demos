import React, { useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  ArrowUp,
  Bot,
  Command,
  Download,
  FileCode,
  GitBranch,
  GitFork,
  PanelLeft,
  Paperclip,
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
  sidebarOpen?: boolean;
  onToggleSidebar?: () => void;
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

const STARTER_PROMPTS = [
  {
    label: 'Inspect workspace Git diff',
    prompt: 'Inspect the current workspace Git diff and summarize the key changes.',
  },
  {
    label: 'Draft an implementation plan',
    prompt: 'Analyze the repository architecture and draft a concise implementation plan.',
  },
  {
    label: 'Run workspace cargo test',
    prompt: 'Run cargo test across the workspace and report any failing tests.',
  },
  {
    label: 'Search persistent memory',
    prompt: 'Search persistent project memories and knowledge graph facts for recent context.',
  },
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
  sidebarOpen = true,
  onToggleSidebar,
}: ChatWorkbenchProps): React.JSX.Element {
  const [draft, setDraft] = useState('');
  const [stagedAttachments, setStagedAttachments] = useState<AttachmentMetaDto[]>([]);
  const [uploading, setUploading] = useState(false);
  const [uploadErr, setUploadErr] = useState<string | null>(null);
  const [lineageOpen, setLineageOpen] = useState(false);
  const [lineage, setLineage] = useState<SessionLineageDto | null>(null);
  const [atSuggestions, setAtSuggestions] = useState<WorkspaceFileEntryDto[]>([]);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);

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

  const renderableMessages = events.filter(isRenderableMessage);
  const hasPendingPlan = Boolean(plan && plan.status === 'pending_approval');
  const isWelcomeEmpty =
    renderableMessages.length === 0 &&
    !streaming &&
    !awaitingHuman &&
    !hasPendingPlan &&
    !lineageOpen &&
    todos.length === 0 &&
    (snapshot?.tool_cards.length ?? 0) === 0;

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
    textareaRef.current?.focus();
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

  const handleStarterSelect = (prompt: string): void => {
    setDraft(prompt);
    textareaRef.current?.focus();
  };

  const sessionChipLabel = activeSummary?.title
    ? `${activeSummary.title} (${activeSessionId})`
    : (activeSessionId ?? 'Local Workspace');

  const composerDock = (
    <SlotHost name="chat.composer_wrap" props={{ sessionId: activeSessionId, isStreaming }}>
      <footer className={`composer-dock ${isWelcomeEmpty ? 'centered' : ''}`}>
        {slashSuggestions.length > 0 && (
          <div className="composer-popover" data-testid="slash-popover">
            {slashSuggestions.map((item) => (
              <button
                key={item.cmd}
                type="button"
                className="popover-row"
                onClick={() => executeSlashCommand(item.cmd)}
              >
                <span className="mono" style={{ color: 'var(--text-primary)', fontWeight: 600 }}>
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

        <div className="composer-pill">
          {uploadErr && <div className="pill err">{uploadErr}</div>}

          {stagedAttachments.length > 0 && (
            <div className="composer-attachments">
              {stagedAttachments.map((att) => (
                <span key={att.id} className="pill neutral">
                  {att.mime_type.startsWith('image/') && (
                    <img
                      src={att.url}
                      alt={att.filename}
                      style={{ width: 16, height: 16, borderRadius: 4, objectFit: 'cover' }}
                    />
                  )}
                  <span>{att.filename}</span>
                  <button
                    type="button"
                    aria-label={`Remove ${att.filename}`}
                    className="terminal-tab-close"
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

          <textarea
            ref={textareaRef}
            className="composer-textarea"
            rows={isWelcomeEmpty ? 2 : 1}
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

          <div className="composer-actions">
            <div className="composer-actions-left">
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
                className="btn ghost icon-only"
                disabled={!activeSessionId || uploading}
                onClick={() => fileInputRef.current?.click()}
                title="Attach local image or file (stored locally in data_dir/blobs)"
                aria-label="Attach file"
              >
                <Paperclip size={15} />
              </button>
              <SlotHost name="composer.toolbar" props={{ sessionId: activeSessionId }} />
              {executionMode === 'plan' && (
                <span className="pill warn">Plan Mode (read-only)</span>
              )}
            </div>

            <div className="composer-actions-right">
              {isStreaming && (
                <button
                  type="button"
                  className="btn danger sm"
                  onClick={onCancel}
                  title="Cancel active turn"
                >
                  <Square size={12} />
                  Stop
                </button>
              )}
              <button
                type="button"
                className="btn primary composer-send-btn"
                disabled={!draft.trim()}
                onClick={submit}
              >
                {isStreaming ? (
                  <>
                    <Zap size={13} />
                    Steer
                  </>
                ) : (
                  <>
                    <ArrowUp size={14} />
                    Send
                  </>
                )}
              </button>
            </div>
          </div>
        </div>
      </footer>
    </SlotHost>
  );

  return (
    <>
      <header className="topbar borderless">
        <div className="topbar-left">
          {!sidebarOpen && onToggleSidebar && (
            <button
              type="button"
              className="btn ghost icon-only"
              onClick={onToggleSidebar}
              aria-label="Open sidebar"
              title="Open sidebar"
            >
              <PanelLeft size={16} />
            </button>
          )}

          {presets.length > 0 ? (
            <select
              aria-label="Agent preset"
              className="model-select"
              value={selectedPresetId ?? ''}
              onChange={(e) => setSelectedPresetId(e.target.value || null)}
            >
              {presets.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.display_name} ({p.model})
                </option>
              ))}
            </select>
          ) : (
            <span className="topbar-title">AGI Stack</span>
          )}

          <span className="topbar-session-id" title={sessionChipLabel}>
            {sessionChipLabel}
          </span>

          {snapshot && (
            <div className="usage-bar">
              <span className="usage-bar-turn">turn {snapshot.current_turn}</span>
              <span>in {snapshot.total_usage.prompt_tokens}</span>
              <span>out {snapshot.total_usage.completion_tokens}</span>
              <span className="usage-bar-cache">cache_r {snapshot.total_usage.cached_tokens}</span>
              <span>cache_w {snapshot.total_usage.cache_write_tokens}</span>
            </div>
          )}
        </div>

        <div className="topbar-right">
          <div role="group" aria-label="Execution mode" className="mode-switch">
            <button
              type="button"
              className={`mode-switch-btn ${executionMode === 'execute' ? 'execute-active' : ''}`}
              onClick={() => onChangeExecutionMode?.('execute')}
            >
              Execute
            </button>
            <button
              type="button"
              className={`mode-switch-btn ${executionMode === 'plan' ? 'plan-active' : ''}`}
              onClick={() => onChangeExecutionMode?.('plan')}
            >
              Plan
            </button>
          </div>

          <label className="perm-select-wrap" title="Live tool execution permission tier">
            <Shield size={13} style={{ color: 'var(--success-text)', flexShrink: 0 }} />
            <select
              aria-label="Permission preset"
              className="select-input perm-select"
              value={permissionPreset}
              onChange={(e) => onChangePermissionPreset?.(e.target.value)}
            >
              <option value="read_only">Read Only</option>
              <option value="workspace_write">Workspace Write</option>
              <option value="full_access">Full Access</option>
            </select>
          </label>

          <button
            type="button"
            className="btn ghost sm"
            disabled={!activeSessionId}
            onClick={onFork}
            title="Zero-copy fork current session"
          >
            <GitFork size={13} />
            Fork
          </button>

          <button
            type="button"
            className="btn ghost sm"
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
                className="btn ghost sm"
                href={apiClient.exportSessionUrl(activeSessionId, 'md')}
                download={`${activeSessionId}.md`}
                title="Export session transcript as Markdown"
              >
                <Download size={13} />
                MD
              </a>
              <a
                className="btn ghost sm"
                href={apiClient.exportSessionUrl(activeSessionId, 'jsonl')}
                download={`${activeSessionId}.jsonl`}
                title="Export session event log as JSONL"
              >
                JSONL
              </a>
            </>
          )}

          {onOpenCommandPalette && (
            <button
              type="button"
              className="btn ghost sm"
              onClick={onOpenCommandPalette}
              title="Open Command Palette (Cmd/Ctrl+K)"
            >
              <Command size={12} />K
            </button>
          )}

          <SlotHost name="header.actions" props={{ sessionId: activeSessionId }} />
        </div>
      </header>

      {isWelcomeEmpty ? (
        <div className="workspace-body welcome-mode">
          <div className="welcome-stage">
            <div className="welcome-header">
              <h1 className="welcome-heading">What can we build together?</h1>
              <p className="welcome-subtitle">
                Type `@` to reference workspace files, `/` for commands, or `Cmd/Ctrl+K` for quick
                actions
              </p>
            </div>
            {composerDock}
            <div className="starter-pills" aria-label="Starter prompts">
              {STARTER_PROMPTS.map((item) => (
                <button
                  key={item.label}
                  type="button"
                  className="starter-pill"
                  onClick={() => handleStarterSelect(item.prompt)}
                >
                  {item.label}
                </button>
              ))}
            </div>
          </div>
        </div>
      ) : (
        <>
          <div className="workspace-body">
            <div className="workbench-column">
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
                    <div className="hitl-header">
                      <span className="hitl-title-group">
                        <span className="pill warn caps">awaiting human</span>
                        <AlertTriangle size={15} style={{ color: 'var(--warning-text)' }} />
                        <span>
                          Session paused awaiting human decision
                          {snapshot && snapshot.pending_hitl_calls.length > 0
                            ? ` (${snapshot.pending_hitl_calls.join(', ')})`
                            : ''}
                          . Send a response below to resume.
                        </span>
                      </span>
                    </div>
                  </div>
                )
              )}

              <div className="message-list">
                {renderableMessages.map((ev) => {
                  const isUser = ev.event_type === 'user_message';
                  if (isUser) {
                    return (
                      <article key={ev.seq} className="message-card user">
                        <MarkdownBody text={ev.text ?? ''} />
                      </article>
                    );
                  }
                  return (
                    <article key={ev.seq} className="message-card assistant">
                      <span className="assistant-avatar" aria-hidden="true">
                        <Bot size={15} />
                      </span>
                      <div className="assistant-content">
                        <div className="message-meta">
                          <span>{ev.event_type.replace('_message', '')}</span>
                          <span className="mono">#{ev.seq}</span>
                        </div>
                        <MarkdownBody text={ev.text ?? ''} />
                      </div>
                    </article>
                  );
                })}

                {streaming && (streaming.text || streaming.thinking || streaming.active) && (
                  <article className="message-card assistant" data-testid="streaming-message">
                    <span className="assistant-avatar" aria-hidden="true">
                      <Bot size={15} />
                    </span>
                    <div className="assistant-content">
                      <div className="message-meta">
                        <span>assistant · streaming</span>
                        <span className="mono">
                          turn {streaming.turn} · step {streaming.step}
                        </span>
                      </div>
                      {streaming.thinking && (
                        <div className="thinking-box">{streaming.thinking}</div>
                      )}
                      <MarkdownBody text={streaming.text || '...'} />
                    </div>
                  </article>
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
          </div>

          {composerDock}
        </>
      )}
    </>
  );
}
