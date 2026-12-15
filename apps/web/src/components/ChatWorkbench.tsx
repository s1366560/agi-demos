import React, { useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  ArrowDown,
  Command,
  Download,
  GitBranch,
  GitFork,
  PanelLeft,
  PanelRight,
} from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { ApprovalCard } from '@/components/ApprovalCard';
import { ChatStatusCards } from '@/components/ChatStatusCards';
import { ComposerDock } from '@/components/composer/ComposerDock';
import { MarkdownBody } from '@/components/MarkdownBody';
import { useRecoveryStore } from '@/host/useRecoveryStore';
import { useAgentRuntime } from '@/plugins/agent-runtime/AgentRuntimeContext';
import { ToolReview } from '@/plugins/agent-runtime/ToolReview';
import { DeliveryNotice } from '@/plugins/agent-runtime/DeliveryNotice';
import { useI18n } from '@/i18n/localeRuntime';
import {
  useSessionStore,
  type PendingUserInput,
  type ResolvingApproval,
} from '@/plugins/agent-runtime/sessionStore';
import { resolvePluginRoutes } from '@/plugins/pluginRoutesFallback';
import { PLUGIN_IDS } from '@/services/httpBase';
import { SlotHost } from '@/slots/SlotRegistry';
import { RunningStatus, UserAttachments } from '@/timeline/MessagePrimitives';
import { assembleTimeline } from '@/timeline/timelineAssembler';
import { TimelineTurnView } from '@/timeline/TimelineTurnView';
import { TurnNavigator } from '@/timeline/TurnNavigator';
import { useChatScroll } from '@/timeline/useChatScroll';

import type { LlmNetworkErrorDto } from '@/generated/LlmNetworkErrorDto';
import type { AttachmentMetaDto } from '@/generated/AttachmentMetaDto';
import type { PendingApprovalDto } from '@/generated/PendingApprovalDto';
import type { SessionEventDto } from '@/generated/SessionEventDto';
import type { SessionLineageDto } from '@/generated/SessionLineageDto';
import type { TodoItemDto } from '@/generated/TodoItemDto';
import type { UploadAttachmentRequest } from '@/generated/UploadAttachmentRequest';
import type { PluginUiSdk } from '@/host/PluginUiSdk';

export interface ChatWorkbenchProps {
  sdk?: PluginUiSdk;
  onSend: (message: string, attachmentIds?: string[]) => void | Promise<boolean | void>;
  onSteer: (message: string) => void | Promise<boolean | void>;
  onCancel: () => void;
  onFork: () => void;
  onResolveApproval?: (callId: string, decision: string, text?: string) => void | Promise<void>;
  onChangePermissionPreset?: (preset: string) => void;
  onChangeExecutionMode?: (mode: 'execute' | 'plan') => void;
  onApprovePlan?: (approve: boolean, feedback?: string) => void | Promise<void>;
  onSelectSession?: (sessionId: string) => void;
  onReloadWorkspace?: () => void;
  onOpenCommandPalette?: () => void;
  onOpenModelsSettings?: (error?: LlmNetworkErrorDto) => void;
  onOpenFile?: (path: string, line?: number) => void;
  onOpenChanges?: (path?: string) => void;
  onOpenPlanSidebar?: () => void;
  sidebarOpen?: boolean;
  onToggleSidebar?: () => void;
  rightbarOpen?: boolean;
  onToggleRightbar?: () => void;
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
const EMPTY_RESOLVING_APPROVALS: Record<string, ResolvingApproval> = {};
const EMPTY_TODOS: TodoItemDto[] = [];
const EMPTY_ATTACHMENTS: AttachmentMetaDto[] = [];
const EMPTY_PENDING_INPUTS: PendingUserInput[] = [];

export function ChatWorkbench({
  sdk,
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
  onOpenModelsSettings,
  onOpenFile,
  onOpenChanges,
  onOpenPlanSidebar,
  sidebarOpen = true,
  onToggleSidebar,
  rightbarOpen = false,
  onToggleRightbar,
}: ChatWorkbenchProps): React.JSX.Element {
  const { t, locale } = useI18n();
  const { restoreIssue, retryRestore } = useAgentRuntime();
  const routes = useMemo(() => resolvePluginRoutes(PLUGIN_IDS.AGENT_RUNTIME, sdk), [sdk]);
  const [draft, setDraftValue] = useState('');
  const [stagedAttachments, setStagedAttachments] = useState<AttachmentMetaDto[]>([]);
  const [uploading, setUploading] = useState(false);
  const [uploadErr, setUploadErr] = useState<string | null>(null);
  const [planBusy, setPlanBusy] = useState(false);
  const [lineageOpen, setLineageOpen] = useState(false);
  const [lineage, setLineage] = useState<SessionLineageDto | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const draftsBySessionRef = useRef<Map<string, string>>(new Map());
  const draftRef = useRef(draft);
  draftRef.current = draft;

  const {
    activeSessionId,
    activeSummary,
    events,
    snapshot,
    approvals,
    resolvingApprovals,
    executionMode,
    plan,
    todos,
    sessionAttachments,
    streaming,
    pendingInputs,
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
        resolvingApprovals: sid
          ? (s.resolvingApprovalsBySession[sid] ?? EMPTY_RESOLVING_APPROVALS)
          : EMPTY_RESOLVING_APPROVALS,
        executionMode: sid ? (s.modeBySession[sid] ?? 'execute') : 'execute',
        plan: sid ? (s.planBySession[sid] ?? null) : null,
        todos: sid ? (s.todosBySession[sid] ?? EMPTY_TODOS) : EMPTY_TODOS,
        sessionAttachments: sid
          ? (s.attachmentsBySession[sid] ?? EMPTY_ATTACHMENTS)
          : EMPTY_ATTACHMENTS,
        streaming: sid ? s.streamingBySession[sid] : undefined,
        pendingInputs: sid
          ? (s.pendingInputsBySession[sid] ?? EMPTY_PENDING_INPUTS)
          : EMPTY_PENDING_INPUTS,
        presets: s.presets,
        selectedPresetId: s.selectedPresetId,
        permissionPreset: s.permissionPreset,
        setSelectedPresetId: s.setSelectedPresetId,
        setSessionAttachments: s.setSessionAttachments,
      };
    }),
  );

  const local = useRecoveryStore(PLUGIN_IDS.AGENT_RUNTIME, activeSessionId ?? '');
  const draftVersion = useRef(0);
  const setDraft = (text: string) => {
    draftVersion.current++;
    setDraftValue(text);
    void local.saveDraft(text);
  };
  const prevSessionIdRef = useRef<string | null>(activeSessionId);

  const isStreaming = Boolean(streaming?.active);
  const resolvingIds = useMemo(
    () => new Set(Object.keys(resolvingApprovals)),
    [resolvingApprovals],
  );
  const effectiveApprovals = useMemo(
    () => approvals.filter((ap) => !resolvingIds.has(ap.call_id)),
    [approvals, resolvingIds],
  );
  const unresolvedHitlCalls = useMemo(
    () => (snapshot?.pending_hitl_calls ?? []).filter((cid) => !resolvingIds.has(cid)),
    [resolvingIds, snapshot?.pending_hitl_calls],
  );
  const hasResolvingApprovals = resolvingIds.size > 0;
  const awaitingHuman =
    effectiveApprovals.length > 0 ||
    unresolvedHitlCalls.length > 0 ||
    (snapshot?.last_turn_end_reason === 'awaiting_human' && !hasResolvingApprovals);

  const turnPendingInputs = useMemo(
    () => pendingInputs.filter((p) => p.placement === 'turn' && !p.deferred),
    [pendingInputs],
  );
  const steeringPendingInputs = useMemo(
    () => pendingInputs.filter((p) => p.placement === 'steering' && !p.deferred),
    [pendingInputs],
  );

  const timelineTurns = useMemo(
    () => assembleTimeline(events, streaming, snapshot, turnPendingInputs, resolvingApprovals),
    [events, resolvingApprovals, snapshot, streaming, turnPendingInputs],
  );

  const attachmentMetaById = useMemo(() => {
    const map = new Map<string, AttachmentMetaDto>();
    for (const att of sessionAttachments) {
      map.set(att.id, att);
    }
    return map;
  }, [sessionAttachments]);

  const lastTurn = timelineTurns[timelineTurns.length - 1];
  const isTurnActivelyRunning =
    !awaitingHuman &&
    (isStreaming ||
      hasResolvingApprovals ||
      lastTurn?.status === 'running' ||
      turnPendingInputs.length > 0);
  const runningPhase: 'working' | 'thinking' =
    streaming?.active && streaming.thinking.trim().length > 0 && !streaming.text
      ? 'thinking'
      : 'working';
  const runningStartedAtMs = streaming?.startedAtMs ?? lastTurn?.startedAtMs;

  const streamingToolChars = streaming?.toolCallDeltas
    ? Object.values(streaming.toolCallDeltas).reduce((sum, v) => sum + v.length, 0)
    : 0;
  const contentSignal =
    events.length * 1_000_000 +
    (streaming?.text.length ?? 0) +
    (streaming?.thinking.length ?? 0) +
    streamingToolChars +
    pendingInputs.length * 100 +
    effectiveApprovals.length * 50 +
    resolvingIds.size * 25;

  const {
    scrollContainerRef,
    isFollowing,
    showScrollBottom,
    activeTurn,
    scrollToBottom,
    scrollToTurn,
  } = useChatScroll({
    sessionId: activeSessionId,
    turnCount: timelineTurns.length,
    contentSignal,
    isStreaming: isTurnActivelyRunning,
  });

  const hasPendingPlan = Boolean(plan && plan.status === 'pending_approval');
  const isWelcomeEmpty =
    timelineTurns.length === 0 &&
    !streaming?.active &&
    pendingInputs.length === 0 &&
    !awaitingHuman &&
    !hasResolvingApprovals &&
    !hasPendingPlan &&
    !lineageOpen &&
    todos.length === 0 &&
    (snapshot?.tool_cards.length ?? 0) === 0;

  useEffect(() => {
    const prev = prevSessionIdRef.current;
    if (prev !== activeSessionId) {
      if (prev) {
        draftsBySessionRef.current.set(prev, draftRef.current);
      }
      prevSessionIdRef.current = activeSessionId;
      setDraftValue(activeSessionId ? (draftsBySessionRef.current.get(activeSessionId) ?? '') : '');
      setStagedAttachments([]);
      setUploadErr(null);
      setPlanBusy(false);
      setLineageOpen(false);
      setLineage(null);
    }
    let active = true;
    const version = draftVersion.current;
    if (activeSessionId && !draftsBySessionRef.current.has(activeSessionId)) {
      void local.load().then(saved => {
        if (active && version === draftVersion.current && saved.draft) setDraftValue(saved.draft);
      });
    }
    return () => { active = false; };
  }, [activeSessionId, local]);

  const toggleLineage = async (): Promise<void> => {
    if (!activeSessionId) return;
    if (lineageOpen) {
      setLineageOpen(false);
      return;
    }
    setLineageOpen(true);
    try {
      const data = await routes.fetch<SessionLineageDto>(
        `/sessions/${encodeURIComponent(activeSessionId)}/lineage`,
      );
      setLineage(data);
    } catch {
      setLineage(null);
    }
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
        onReloadWorkspace?.();
        setDraft('');
        return true;
      case '/export-md':
        if (activeSessionId && typeof window !== 'undefined') {
          window.open(
            routes.url(`/sessions/${encodeURIComponent(activeSessionId)}/export?format=md`),
            '_blank',
          );
        }
        setDraft('');
        return true;
      case '/export-jsonl':
        if (activeSessionId && typeof window !== 'undefined') {
          window.open(
            routes.url(`/sessions/${encodeURIComponent(activeSessionId)}/export?format=jsonl`),
            '_blank',
          );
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
        const payload: UploadAttachmentRequest = {
          session_id: activeSessionId,
          filename: file.name,
          mime_type: file.type || 'application/octet-stream',
          data_base64: b64,
        };
        const meta = await routes.fetch<AttachmentMetaDto>(
          `/sessions/${encodeURIComponent(activeSessionId)}/attachments`,
          { method: 'POST', body: JSON.stringify(payload) },
        );
        uploaded.push(meta);
      }
      setStagedAttachments((prev) => [...prev, ...uploaded]);
      setSessionAttachments(activeSessionId, [...sessionAttachments, ...uploaded]);
    } catch (err) {
      setUploadErr(`Attachment upload failed: ${String(err)}`);
    } finally {
      setUploading(false);
    }
  };

  const sending = useRef(false);
  const submit = async () => {
    if (sending.current) return;
    const trimmed = draft.trim();
    if (!trimmed && stagedAttachments.length === 0) return;
    if (trimmed.startsWith('/') && executeSlashCommand(trimmed.toLowerCase())) {
      if (activeSessionId) draftsBySessionRef.current.delete(activeSessionId);
      return;
    }
    const version = draftVersion.current;
    sending.current = true;
    try {
      const result = isTurnActivelyRunning && trimmed && !stagedAttachments.length
        ? onSteer(trimmed)
        : stagedAttachments.length ? onSend(trimmed, stagedAttachments.map(a => a.id)) : onSend(trimmed);
      if (result && await result === false) return;
    } catch {
      setUploadErr(locale === 'zh-CN' ? '发送失败，已保留输入。' : 'Send failed. Your draft is preserved.');
      return;
    } finally { sending.current = false; }
    if (prevSessionIdRef.current !== activeSessionId) {
      if (activeSessionId && draftsBySessionRef.current.get(activeSessionId) === draft)
        draftsBySessionRef.current.delete(activeSessionId);
      return;
    }
    if (stagedAttachments.length) setStagedAttachments(prev => prev.filter(a => !stagedAttachments.includes(a)));
    if (draftVersion.current !== version) return;
    // Persist the pending payload and consume its matching draft in one transaction.
    draftVersion.current++;
    setDraftValue('');
    if (activeSessionId) draftsBySessionRef.current.delete(activeSessionId);
    scrollToBottom('smooth');
  };

  const handleStarterSelect = (prompt: string): void => {
    setDraft(prompt);
    textareaRef.current?.focus();
  };

  const handleRetryTurn = (prompt: string, attachmentIds?: string[]): void => {
    const trimmed = prompt.trim();
    if ((!trimmed && !attachmentIds?.length) || isTurnActivelyRunning) return;
    if (attachmentIds?.length) onSend(trimmed, attachmentIds);
    else onSend(trimmed);
    scrollToBottom('smooth');
  };

  const handleEditPrompt = (prompt: string): void => {
    setDraft(prompt);
    textareaRef.current?.focus();
  };

  const handleApprovePlanAction = (approve: boolean, feedback?: string): void => {
    if (!onApprovePlan || planBusy) return;
    const result = onApprovePlan(approve, feedback);
    if (result && typeof (result as Promise<unknown>).finally === 'function') {
      setPlanBusy(true);
      void (result as Promise<unknown>).finally(() => {
        setPlanBusy(false);
      });
    }
  };

  const starterPrompts = [
    { label: t('timeline.starter.diff.label'), prompt: t('timeline.starter.diff.prompt') },
    { label: t('timeline.starter.plan.label'), prompt: t('timeline.starter.plan.prompt') },
    { label: t('timeline.starter.test.label'), prompt: t('timeline.starter.test.prompt') },
    { label: t('timeline.starter.memory.label'), prompt: t('timeline.starter.memory.prompt') },
  ];

  const sessionChipLabel = activeSummary?.title
    ? `${activeSummary.title} (${activeSessionId})`
    : (activeSessionId ?? 'Local Workspace');

  const composerElement = (
    <SlotHost
      name="conversation.composer"
      props={{ sessionId: activeSessionId, isStreaming: isTurnActivelyRunning }}
    >
      <div className={`composer-takeover-stack ${isWelcomeEmpty ? 'centered' : ''}`}>
        {effectiveApprovals.length > 0 && (
          <div className="composer-gate-wrap">
            {effectiveApprovals.map((ap) => (
              <ApprovalCard
                key={ap.call_id}
                approval={ap}
                busy={Boolean(resolvingApprovals[ap.call_id])}
                onResolve={(callId, decision, text) =>
                  onResolveApproval?.(callId, decision, text)
                }
              />
            ))}
          </div>
        )}

        {awaitingHuman && effectiveApprovals.length === 0 && (
          <div className="composer-gate-wrap">
            <div className="hitl-banner" role="alert" data-testid="hitl-fallback-banner">
              <div className="hitl-header">
                <div className="hitl-title-group">
                  <AlertTriangle size={15} style={{ color: 'var(--warning-text)' }} />
                  <strong>
                    {t('hitl.fallbackTitle', {
                      calls: unresolvedHitlCalls.join(', ') || 'hitl',
                    })}
                  </strong>
                </div>
                <span className="hitl-status">
                  <span className="status-dot warn" />
                  {t('hitl.awaitingHuman')}
                </span>
              </div>
              <div className="hitl-reason">{t('hitl.fallbackHint')}</div>
            </div>
          </div>
        )}

        {hasPendingPlan && (
          <div className="composer-gate-wrap">
            <ChatStatusCards
              lineageOpen={false}
              lineage={null}
              onCloseLineage={() => {}}
              plan={plan}
              planBusy={planBusy}
              onApprovePlan={handleApprovePlanAction}
              onOpenPlanSidebar={onOpenPlanSidebar}
              todos={EMPTY_TODOS}
              showTodos={false}
            />
          </div>
        )}

        <ComposerDock
          activeSessionId={activeSessionId}
          draft={draft}
          onDraftChange={setDraft}
          isStreaming={isTurnActivelyRunning}
          isWelcomeEmpty={isWelcomeEmpty}
          executionMode={executionMode}
          permissionPreset={permissionPreset}
          presets={presets}
          selectedPresetId={selectedPresetId}
          onSelectPreset={setSelectedPresetId}
          onChangePermissionPreset={onChangePermissionPreset}
          onChangeExecutionMode={onChangeExecutionMode}
          onOpenModelsSettings={onOpenModelsSettings}
          stagedAttachments={stagedAttachments}
          uploading={uploading}
          uploadErr={uploadErr}
          onAttachFiles={handleAttachFiles}
          onRemoveAttachment={(id) =>
            setStagedAttachments((prev) => prev.filter((item) => item.id !== id))
          }
          todos={todos}
          snapshot={snapshot}
          onExecuteCommand={executeSlashCommand}
          onSubmit={submit}
          onCancel={onCancel}
          textareaRef={textareaRef}
        />
      </div>
    </SlotHost>
  );

  return (
    <div className="chat-workbench">
      {restoreIssue && <div className="host-banner-strip" role="alert">
        <span>{restoreIssue === 'creation'
          ? (locale === 'zh-CN' ? '尚未确认会话是否创建。请先查询会话列表。' : 'Session creation unconfirmed. Check the session list.')
          : (locale === 'zh-CN' ? '会话未能完整加载，已保留现有内容。' : 'Could not fully restore sessions. Existing content is preserved.')}</span>
        <button type="button" className="btn sm" onClick={retryRestore}>{t('auth.retry')}</button>
      </div>}
      <header className="chat-topbar">
        <div className="chat-topbar-left">
          {!sidebarOpen && onToggleSidebar && (
            <button
              type="button"
              className="btn ghost icon-only"
              onClick={onToggleSidebar}
              aria-label={t('shell.openSidebar')}
              title={t('shell.openSidebar')}
            >
              <PanelLeft size={16} />
            </button>
          )}
          <span className="session-title-chip" title={sessionChipLabel}>
            {sessionChipLabel}
          </span>
        </div>

        <div className="chat-topbar-right">
          <div className="mode-toggle" role="group" aria-label="Execution mode">
            <button
              type="button"
              className={executionMode === 'execute' ? 'active' : ''}
              onClick={() => onChangeExecutionMode?.('execute')}
            >
              {t('composer.mode.execute')}
            </button>
            <button
              type="button"
              className={executionMode === 'plan' ? 'active' : ''}
              onClick={() => onChangeExecutionMode?.('plan')}
            >
              {t('composer.mode.plan')}
            </button>
          </div>

          <button
            type="button"
            className="btn ghost icon-only"
            onClick={() => void toggleLineage()}
            disabled={!activeSessionId}
            aria-label={t('timeline.lineage')}
            title={t('timeline.lineage')}
          >
            <GitBranch size={14} />
          </button>

          <button
            type="button"
            className="btn ghost icon-only"
            onClick={onFork}
            disabled={!activeSessionId}
            aria-label={t('timeline.forkTurn')}
            title={t('timeline.forkTurn')}
          >
            <GitFork size={14} />
          </button>

          {activeSessionId && (
            <a
              className="btn ghost icon-only"
              href={routes.url(`/sessions/${encodeURIComponent(activeSessionId)}/export?format=md`)}
              target="_blank"
              rel="noreferrer"
              aria-label={t('timeline.exportMd')}
              title={t('timeline.exportMd')}
            >
              <Download size={14} />
            </a>
          )}

          <SlotHost name="header.actions" props={{}} />
          {onOpenCommandPalette && (
            <button
              type="button"
              className="btn ghost icon-only"
              onClick={onOpenCommandPalette}
              aria-label={t('shell.commandPalette')}
              title={`${t('shell.commandPalette')} (Cmd/Ctrl+K)`}
            >
              <Command size={14} />
            </button>
          )}

          {onToggleRightbar && (
            <button
              type="button"
              className={`btn ghost icon-only ${rightbarOpen ? 'active-chrome' : ''}`}
              onClick={onToggleRightbar}
              aria-label={t('shell.openRightSidebar')}
              title={`${t('shell.openRightSidebar')} (Cmd/Ctrl+Alt+B)`}
              data-testid="toggle-rightbar-btn"
            >
              <PanelRight size={15} />
            </button>
          )}
        </div>
      </header>

      {isWelcomeEmpty ? (
        <div className="welcome-stage">
          <div className="welcome-inner">
            <h1 className="welcome-heading">{t('timeline.welcomeHeading')}</h1>
            <p className="welcome-subtitle">{t('timeline.welcomeSubtitle')}</p>
            {composerElement}
            <div className="starter-grid">
              {starterPrompts.map((item) => (
                <button
                  key={item.label}
                  type="button"
                  className="starter-chip"
                  onClick={() => handleStarterSelect(item.prompt)}
                >
                  {item.label}
                </button>
              ))}
            </div>
          </div>
        </div>
      ) : (
        <div className="chat-active-shell">
          <div className="chat-scroll-stage">
            <div
              ref={scrollContainerRef}
              className="chat-scroll-pane"
              data-following={isFollowing ? 'true' : undefined}
            >
              <div className="chat-column">
                {lineageOpen && (
                  <ChatStatusCards
                    lineageOpen={lineageOpen}
                    lineage={lineage}
                    onCloseLineage={() => setLineageOpen(false)}
                    onSelectSession={onSelectSession}
                    plan={null}
                    todos={EMPTY_TODOS}
                    showTodos={false}
                  />
                )}

                <div
                  key={activeSessionId ?? 'no-session'}
                  className="timeline-list"
                  data-testid="agent-timeline"
                >
                  {timelineTurns.map((turn, idx) => (
                    <TimelineTurnView
                      key={`turn-${turn.turn}`}
                      turn={turn}
                      toolReview={turn.uncertainTool && activeSessionId && turn.userMessages[0]?.operationId
                        ? <ToolReview key={turn.userMessages[0].operationId} routes={routes}
                            sessionId={activeSessionId} operationId={turn.userMessages[0].operationId} />
                        : undefined}
                      isLatestTurn={idx === timelineTurns.length - 1}
                      attachmentMetaById={attachmentMetaById}
                      onOpenFile={onOpenFile}
                      onOpenChanges={onOpenChanges}
                      onFork={onFork}
                      onRetry={handleRetryTurn}
                      onOpenModelsSettings={onOpenModelsSettings}
                      onEditPrompt={handleEditPrompt}
                    />
                  ))}
                </div>

                {activeSessionId && pendingInputs.filter(item => item.deferred).map(input =>
                  <DeliveryNotice key={input.id} input={input} sid={activeSessionId} routes={routes}
                    restore={text => setDraft(draft ? draft + '\n' + text : text)} />)}
                <RunningStatus
                  active={isTurnActivelyRunning}
                  startedAtMs={runningStartedAtMs}
                  phase={runningPhase}
                />

                {steeringPendingInputs.map((item) => (
                  <div
                    key={item.id}
                    className="user-turn-row steering pending"
                    data-testid={`pending-steer-${item.id}`}
                  >
                    <UserAttachments
                      imageIds={item.attachmentIds}
                      attachmentMetaById={attachmentMetaById}
                    />
                    <article className="message-card user">
                      <MarkdownBody text={item.text} onOpenFile={onOpenFile} />
                    </article>
                    <span className="pending-input-hint">{t('timeline.sending')}</span>
                  </div>
                ))}
              </div>
            </div>

            <TurnNavigator
              turns={timelineTurns}
              activeTurn={activeTurn}
              onJumpToTurn={scrollToTurn}
            />

            {showScrollBottom && (
              <button
                type="button"
                className="scroll-bottom-btn"
                onClick={() => scrollToBottom('smooth')}
                aria-label={t('timeline.scrollToBottom')}
              >
                <ArrowDown size={14} />
                <span>{t('timeline.scrollToBottom')}</span>
              </button>
            )}
          </div>

          {composerElement}
        </div>
      )}
    </div>
  );
}
