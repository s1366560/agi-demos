import type { UploadStaged } from './useWorkspaceDraft';
import { useAgentPorts } from './ports';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  ArrowDown,
  Command,
  Download,
  GitBranch,
  GitFork,
  PanelLeft,
  PanelRight,
  PanelBottom,
} from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { ApprovalCard } from './ApprovalCard';
import { useAskUserUiState, type ResolveApprovalHandler } from './useAskUserUiState';
import { ChatStatusCards } from './ChatStatusCards';
import { ComposerDock } from './composer/ComposerDock';
import { ComposerGate } from './composer/ComposerGate';
import { MarkdownBody } from '@agistack/ui-primitives';
import { useComposerDraft } from './composer/useComposerDraft';
import { ActionPopover } from './ActionPopover';
import { useAgentRuntime } from './AgentRuntimeContext';
import { useVisibleReviews } from './useReviewNotifications';
import { ToolReview } from './ToolReview';
import { TurnProgress } from './ResumeTurn';
import { ReviewProgress, SupervisionPanel } from './SupervisionPanel';
import { reviewHistory } from './supervision';
import { DeliveryNotice } from './DeliveryNotice';
import { download } from './media';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { translateLocal } from './locale';
import {
  sessionPreset,
  useSessionStore,
  type PendingUserInput,
  type ResolvingApproval,
} from './sessionStore';
import { SlotHost } from '@agistack/plugin-ui-sdk';
import { RunningStatus, UserAttachments } from './timeline/MessagePrimitives';
import { IncrementalTimelineAssembler } from './timeline/incrementalTimeline';
import { TimelineHistoryLoader } from './timeline/TimelineHistoryLoader';
import { TimelineTurnView } from './timeline/TimelineTurnView';
import { TurnNavigator } from './timeline/TurnNavigator';
import { useChatScroll } from './timeline/useChatScroll';
import type { TimelineTurn } from './timeline/timelineAssembler';

import type { LlmNetworkErrorDto } from '@agistack/plugin-contracts/generated/LlmNetworkErrorDto';
import type { AttachmentMetaDto } from '@agistack/plugin-contracts/generated/AttachmentMetaDto';
import type { PendingApprovalDto } from '@agistack/plugin-contracts/generated/PendingApprovalDto';
import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { SessionLineageDto } from '@agistack/plugin-contracts/generated/SessionLineageDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

export interface ChatWorkbenchProps {
  sdk: PluginUiSdk;
  notificationButton?: React.ReactNode;
  storageWarning?: React.ReactNode;
  onSend: (message: string, attachmentIds?: string[], upload?: UploadStaged) => void | Promise<boolean | void>;
  onSteer: (message: string, turn?: number) => void | Promise<boolean | void>;
  onCancel: (turn?: number) => void;
  onFork: (atSeq?: number) => void;
  onResolveApproval?: ResolveApprovalHandler;
  onOpenPermissionsSettings?: () => void;
  onChangeExecutionMode?: (mode: 'execute' | 'plan') => void;
  onApprovePlan?: (approve: boolean, feedback?: string) => void | Promise<void>;
  onSelectSession?: (sessionId: string) => void;
  onReloadWorkspace?: () => void;
  onOpenCommandPalette?: () => void;
  onOpenModelsSettings?: (error?: LlmNetworkErrorDto) => void;
  onOpenFile?: (path: string, line?: number) => void;
  onOpenChanges?: (path?: string) => void;
  sidebarOpen?: boolean;
  onToggleSidebar?: () => void;
  rightbarOpen?: boolean;
  onToggleRightbar?: () => void;
  onToggleBottom?: () => void;
}

const EMPTY_EVENTS: SessionEventDto[] = [];
const EMPTY_APPROVALS: PendingApprovalDto[] = [];
const EMPTY_RESOLVING_APPROVALS: Record<string, ResolvingApproval> = {};
const EMPTY_ATTACHMENTS: AttachmentMetaDto[] = [];
const EMPTY_PENDING_INPUTS: PendingUserInput[] = [];

export function ChatWorkbench({
  sdk,
  notificationButton,
  storageWarning,
  onSend,
  onSteer,
  onCancel,
  onFork,
  onResolveApproval,
  onOpenPermissionsSettings,
  onChangeExecutionMode: changeModeOverride,
  onApprovePlan,
  onSelectSession,
  onReloadWorkspace,
  onOpenCommandPalette,
  onOpenModelsSettings,
  onOpenFile,
  onOpenChanges,
  sidebarOpen = true,
  onToggleSidebar,
  rightbarOpen = false,
  onToggleRightbar,
  onToggleBottom,
}: ChatWorkbenchProps): React.JSX.Element {
  const { t, locale } = useI18n();
  const { reviews: reviewInbox, waitingForSession, restoreIssue, retryRestore, handleLoadOlderEvents, localSession, editDraft } = useAgentRuntime();
  const routes = sdk.routes;
  const { mode: savedMode, pendingApproval: hasPendingPlan, todoCount, changeMode, PlanReviewCard, workspace, media } = useAgentPorts();
  const executionMode = localSession?.mode ?? savedMode;
  const onChangeExecutionMode = localSession && changeMode
    ? (mode:'execute'|'plan') => editDraft?.({mode}) : changeModeOverride ?? changeMode;
  const [lineageOpen, setLineageOpen] = useState(false);
  const [lineage, setLineage] = useState<SessionLineageDto | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const lineageRequest = useRef(0);

  const {
    activeSessionId,
    activeSummary,
    events,
    hasMoreEvents,
    oldestEventSeq,
    loadingOlderEvents,
    snapshot,
    approvals,
    resolvingApprovals,
    sessionAttachments,
    streaming,
    pendingInputs,
    presets,
    selectedPresetId: recordedPreset,
    permissionPreset,
    setSelectedPresetId,
  } = useSessionStore(
    useShallow((s) => {
      const sid = s.activeSessionId;
      return {
        activeSessionId: sid,
        activeSummary: sid ? s.sessionSummaries[sid] : undefined,
        events: sid ? (s.eventsBySession[sid] ?? EMPTY_EVENTS) : EMPTY_EVENTS,
        hasMoreEvents: sid ? Boolean(s.hasMoreEventsBySession[sid]) : false,
        oldestEventSeq: sid ? (s.oldestEventSeqBySession[sid] ?? null) : null,
        loadingOlderEvents: sid ? Boolean(s.loadingOlderEventsBySession[sid]) : false,
        snapshot: sid ? s.snapshotsBySession[sid] : undefined,
        approvals: sid ? (s.approvalsBySession[sid] ?? EMPTY_APPROVALS) : EMPTY_APPROVALS,
        resolvingApprovals: sid
          ? (s.resolvingApprovalsBySession[sid] ?? EMPTY_RESOLVING_APPROVALS)
          : EMPTY_RESOLVING_APPROVALS,
        sessionAttachments: sid
          ? (s.attachmentsBySession[sid] ?? EMPTY_ATTACHMENTS)
          : EMPTY_ATTACHMENTS,
        streaming: sid ? s.streamingBySession[sid] : undefined,
        pendingInputs: sid
          ? (s.pendingInputsBySession[sid] ?? EMPTY_PENDING_INPUTS)
          : EMPTY_PENDING_INPUTS,
        presets: s.presets,
        selectedPresetId: sessionPreset(s),
        permissionPreset: s.permissionPreset,
        setSelectedPresetId: s.setSelectedPresetId,
      };
    }),
  );

  const {
    text: draft, staged: stagedAttachments, uploading, sending, error: uploadErr,
    setDraft, attachFiles, removeAttachment, send, uploadStaged,
  } = useComposerDraft(activeSessionId, routes, locale, localSession?.id);
  const selectedPresetId = localSession ? localSession.preset : recordedPreset;
  const recordedAvailability = activeSummary?.agent_preset === selectedPresetId
    ? activeSummary.agent_preset_available : undefined;
  const unavailablePreset = !!selectedPresetId && !(recordedAvailability ?? presets.some(
    p => p.id === selectedPresetId || p.name === selectedPresetId,
  ));

  const isStreaming = Boolean(streaming?.active);
  const resolvingIds = useMemo(
    () => new Set(Object.keys(resolvingApprovals)),
    [resolvingApprovals],
  );
  const askUserUi = useAskUserUiState(
    activeSessionId,
    approvals,
    resolvingIds,
    events.length,
    locale,
    onResolveApproval,
  );
  const effectiveApprovals = askUserUi.visibleApprovals;
  const unresolvedHitlCalls = useMemo(
    () => (snapshot?.pending_hitl_calls ?? []).filter((cid) => !resolvingIds.has(cid)),
    [resolvingIds, snapshot?.pending_hitl_calls],
  );
  const hasResolvingApprovals = resolvingIds.size > 0;
  const turnPendingInputs = useMemo(
    () => pendingInputs.filter((p) => p.placement === 'turn' && !p.deferred),
    [pendingInputs],
  );
  const steeringPendingInputs = useMemo(
    () => pendingInputs.filter((p) => p.placement === 'steering' && !p.deferred),
    [pendingInputs],
  );

  const timelineAssemblerRef = useRef<IncrementalTimelineAssembler | null>(null);
  if (!timelineAssemblerRef.current) {
    timelineAssemblerRef.current = new IncrementalTimelineAssembler();
  }

  const timelineTurns = useMemo(
    () =>
      timelineAssemblerRef.current!.assemble(
        activeSessionId ?? '__none__',
        events,
        streaming,
        snapshot,
        turnPendingInputs,
        resolvingApprovals,
      ),
    [activeSessionId, events, resolvingApprovals, snapshot, streaming, turnPendingInputs],
  );

  const toolReviews = useVisibleReviews(reviewInbox, activeSessionId, timelineTurns, routes);
  const attachmentMetaById = useMemo(() => {
    const map = new Map<string, AttachmentMetaDto>();
    for (const att of sessionAttachments) {
      map.set(att.id, att);
    }
    return map;
  }, [sessionAttachments]);

  const lastTurn = timelineTurns[timelineTurns.length - 1];
  const {bindings, reviews} = useMemo(() => reviewHistory(events), [events]);
  const operationFor = (turn: typeof lastTurn) => bindings.get(turn.turn) ?? turn.userMessages[0]?.operationId;
  const currentTurn = Math.max(snapshot?.current_turn ?? 0, lastTurn?.turn ?? 0);
  const review = reviews.get(currentTurn);
  const operationId = bindings.get(currentTurn) ??
    (lastTurn?.turn === currentTurn ? lastTurn.userMessages[0]?.operationId : undefined);
  // Ending supervision commits a successor receipt without adding a new turn.
  // The original snapshot still says awaiting_human after a reload.
  const reviewKey = JSON.stringify([activeSessionId, currentTurn, operationId]);
  const [settled, setSettled] = useState<{ key: string; status: 'completed' | 'cancelled' }>();
  const settledStatus = settled?.key === reviewKey ? settled.status : undefined;
  useEffect(() => { setSettled(undefined); }, [reviewKey]);
  const checking = review?.phase === 'checking' && lastTurn?.status === 'running';
  const awaitingHuman =
    effectiveApprovals.length > 0 ||
    unresolvedHitlCalls.length > 0 ||
    (!settledStatus && !checking && !hasResolvingApprovals && (lastTurn?.status === 'awaiting_human' ||
      (snapshot?.current_turn === currentTurn && snapshot.last_turn_end_reason === 'awaiting_human')));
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
  const [remoteUpdates,setRemoteUpdates] = useState(0);
  const onRemoteReply = useCallback(() => setRemoteUpdates(n => n + 1), []);
  const contentSignal =
    remoteUpdates +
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
    preparePrependAnchor,
  } = useChatScroll({
    sessionId: activeSessionId,
    turnCount: timelineTurns.length + pendingInputs.filter(item => item.deferred).length,
    contentSignal,
    isStreaming: isTurnActivelyRunning,
    oldestEventSeq,
  });

  const onLoadOlderEvents = useCallback(() => {
    void handleLoadOlderEvents(activeSessionId ?? undefined, preparePrependAnchor);
  }, [activeSessionId, handleLoadOlderEvents, preparePrependAnchor]);

  const isWelcomeEmpty =
    timelineTurns.length === 0 &&
    !streaming?.active &&
    pendingInputs.length === 0 &&
    !awaitingHuman &&
    !hasResolvingApprovals &&
    !hasPendingPlan &&
    !lineageOpen &&
    todoCount === 0 &&
    (snapshot?.tool_cards.length ?? 0) === 0;

  useEffect(() => {
    ++lineageRequest.current;
    setLineageOpen(false);
    setLineage(null);
  }, [activeSessionId]);

  const toggleLineage = async (): Promise<void> => {
    if (!activeSessionId) return;
    const request = ++lineageRequest.current;
    if (lineageOpen) {
      setLineageOpen(false);
      return;
    }
    setLineageOpen(true);
    try {
      const data = await routes.fetch<SessionLineageDto>(
        `/sessions/${encodeURIComponent(activeSessionId)}/lineage`,
      );
      if (request === lineageRequest.current) setLineage(data);
    } catch {
      if (request === lineageRequest.current) setLineage(null);
    }
  };

  const exportPath = (format: 'md' | 'jsonl') =>
    `/sessions/${encodeURIComponent(activeSessionId ?? '')}/export?format=${format}`;
  const protectedMedia = !!media || (!!routes.fetchBlob && sdk.auth.getPrincipal()?.auth_method === 'jwt');
  const exportSession = (format:'md'|'jsonl') => {
    const path = exportPath(format);
    if (protectedMedia) void download(sdk,path,activeSessionId+'.'+format,t('timeline.downloadFailed'),media);
    else window.open(routes.url(path),'_blank','noopener,noreferrer');
  };

  // Keep disabled built-ins reserved. A removed plugin must never turn its
  // command (and any staged attachments) into a message or a steering request.
  const command = (run: () => void) => () => {
    run();
    setDraft('');
  };
  const slashCommands = new Map<string, (() => void) | undefined>([
    ['/compact', activeSessionId && !isTurnActivelyRunning ? command(() => { void onSend('/compact'); }) : undefined],
    ['/plan', (activeSessionId || localSession) && onChangeExecutionMode ? command(() => onChangeExecutionMode('plan')) : undefined],
    ['/execute', (activeSessionId || localSession) && onChangeExecutionMode ? command(() => onChangeExecutionMode('execute')) : undefined],
    ['/fork', activeSessionId ? command(() => onFork()) : undefined],
    ['/reload', workspace && onReloadWorkspace ? command(onReloadWorkspace) : undefined],
    ['/export-md', activeSessionId ? command(() => exportSession('md')) : undefined],
    ['/export-jsonl', activeSessionId ? command(() => exportSession('jsonl')) : undefined],
    ['/clear', () => setDraft('')],
  ]);
  const text = draft.trim();
  const key = text.startsWith('/') ? text.toLowerCase() : '';
  const steer = isTurnActivelyRunning && (checking || !stagedAttachments.length);
  const ready = activeSessionId || !workspace?.draft || (localSession?.selection?.folders.length &&
    localSession.selection.folders.every(f=>!f.mode || !!f.branch?.trim()));
  const canSubmit = !!ready && !sending && !uploading && (!!text || !!stagedAttachments.length)
    && !(checking && stagedAttachments.length)
    && (slashCommands.has(key) ? !!slashCommands.get(key) : steer || !unavailablePreset);
  const submit = () => {
    if (!canSubmit) return;
    if (slashCommands.has(key)) return slashCommands.get(key)?.();
    void send(() => steer ? (checking ? onSteer(text, currentTurn) : onSteer(text)) : stagedAttachments.length
      ? stagedAttachments.some(a=>a.id.startsWith('local-'))
        ? onSend(text, stagedAttachments.map(a => a.id), uploadStaged)
        : onSend(text, stagedAttachments.map(a => a.id))
      : onSend(text), () => scrollToBottom('smooth'));
  };

  const handleStarterSelect = (prompt: string): void => {
    setDraft(prompt);
    textareaRef.current?.focus();
  };

  const handleRetryTurn = (prompt: string, attachmentIds?: string[]): void => {
    const trimmed = prompt.trim();
    if ((!trimmed && !attachmentIds?.length) || isTurnActivelyRunning || unavailablePreset) return;
    if (attachmentIds?.length) onSend(trimmed, attachmentIds);
    else onSend(trimmed);
    scrollToBottom('smooth');
  };

  const handleEditPrompt = (prompt: string): void => {
    setDraft(prompt);
    textareaRef.current?.focus();
  };

  const turnForkBoundarySeq = (turn: TimelineTurn): number => {
    let maxSeq = turn.anchorSeq;
    for (const msg of turn.userMessages) {
      if (msg.seq > maxSeq) maxSeq = msg.seq;
    }
    for (const item of turn.items) {
      if ('seq' in item && typeof item.seq === 'number' && item.seq > maxSeq) {
        maxSeq = item.seq;
      }
    }
    return maxSeq;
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

  const hasHitlGate =
    effectiveApprovals.length > 0 || (awaitingHuman && Boolean(activeSessionId)) || hasPendingPlan;

  const needsReview = awaitingHuman && effectiveApprovals.length === 0 && !hasPendingPlan;
  const composerDock = (
    <ComposerDock
      key={activeSessionId ?? localSession?.id}
      canSubmit={canSubmit}
      steer={steer}
      reviewing={checking}
      unavailablePreset={unavailablePreset}
      activeSessionId={activeSessionId}
      draft={draft}
      onDraftChange={setDraft}
      isStreaming={isTurnActivelyRunning}
      isWelcomeEmpty={isWelcomeEmpty}
      executionMode={executionMode}
      permissionPreset={permissionPreset}
      presets={presets}
      selectedPresetId={selectedPresetId}
      onSelectPreset={localSession ? preset => editDraft?.({ preset }) : setSelectedPresetId}
      onOpenPermissionsSettings={onOpenPermissionsSettings}
      onChangeExecutionMode={onChangeExecutionMode}
      onOpenModelsSettings={onOpenModelsSettings}
      stagedAttachments={stagedAttachments}
      uploading={uploading || sending}
      uploadErr={uploadErr}
      onAttachFiles={attachFiles}
      onRemoveAttachment={removeAttachment}
      snapshot={snapshot}
      slashCommands={slashCommands}
      onSubmit={submit}
      onCancel={() => checking ? onCancel(currentTurn) : onCancel()}
      textareaRef={textareaRef}
    />
  );

  const composerElement = (
    <SlotHost
      name="conversation.composer"
      props={{ sessionId: activeSessionId, isStreaming: isTurnActivelyRunning }}
    >
      <div className={`composer-takeover-stack ${isWelcomeEmpty ? 'centered' : ''}`}>
        {askUserUi.receiptNotice && (
          <div
            className="hitl-feedback-row hitl-receipt-notice"
            data-testid="hitl-question-receipt"
          >
            <p className="hitl-feedback info" role="status">
              {askUserUi.receiptNotice.text}
            </p>
            <button
              type="button"
              className="btn ghost sm"
              onClick={askUserUi.dismissReceiptNotice}
            >
              {locale === 'zh-CN' ? '关闭提示' : 'Dismiss'}
            </button>
          </div>
        )}
        {needsReview && activeSessionId && !unresolvedHitlCalls.length && operationId && !lastTurn?.uncertainTool ? (
          <SupervisionPanel
            key={reviewKey}
            routes={routes}
            sessionId={activeSessionId}
            operationId={operationId}
            review={review}
            onSettled={status => setSettled({ key: reviewKey, status })}
            onReload={onSelectSession}
            onOpenModelsSettings={onOpenModelsSettings}
          />
        ) : hasHitlGate ? (
          <ComposerGate>
            {effectiveApprovals.map((ap) => {
              const isAsk = ap.kind === 'ask_user';
              return (
                <ApprovalCard
                  key={`${activeSessionId ?? ap.session_id}:${ap.call_id}`}
                  approval={ap}
                  busy={Boolean(resolvingApprovals[ap.call_id]) || (isAsk && askUserUi.isBusy(ap.call_id))}
                  draft={isAsk ? askUserUi.draftFor(ap.call_id) : undefined}
                  onDraftChange={isAsk ? (v) => askUserUi.setDraftFor(ap.call_id, v) : undefined}
                  feedback={isAsk ? askUserUi.feedbackFor(ap.call_id) : undefined}
                  onFeedbackChange={
                    isAsk ? (next) => askUserUi.setFeedbackFor(ap.call_id, next) : undefined
                  }
                  onDismiss={
                    isAsk && askUserUi.canDismiss(ap.call_id)
                      ? () => askUserUi.dismiss(ap.call_id)
                      : undefined
                  }
                  onResolve={(_callId, decision, text) =>
                    askUserUi.resolveApproval(ap, decision, text)
                  }
                />
              );
            })}

            {needsReview && activeSessionId && (
              unresolvedHitlCalls.length > 0 ? (
                <div className="hitl-banner" role="alert" data-testid="hitl-fallback-banner">
                  <div className="hitl-title-group">
                    <AlertTriangle size={15} style={{ color: 'var(--warning-text)' }} />
                    <strong>{t('hitl.fallbackTitle', { calls: unresolvedHitlCalls.join(', ') })}</strong>
                    <button className="btn sm" type="button" onClick={() => onSelectSession?.(activeSessionId)}>
                      {t('hitl.reload')}
                    </button>
                  </div>
                </div>
              ) : (
                <div className="hitl-actions">
                  <span role="status">{t('supervision.unknown')}</span>
                  <button
                    type="button"
                    className="btn sm"
                    disabled={loadingOlderEvents}
                    onClick={hasMoreEvents ? onLoadOlderEvents : () => onSelectSession?.(activeSessionId)}
                  >
                    {t('supervision.inspect')}
                  </button>
                </div>
              )
            )}

            {hasPendingPlan && (
              <PlanReviewCard key={activeSessionId} onApprovePlan={onApprovePlan} />
            )}
          </ComposerGate>
        ) : composerDock}
      </div>
    </SlotHost>
  );

  return (
    <div className="chat-workbench">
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
          <span className="session-title-chip" data-session-id={activeSessionId} title={sessionChipLabel}>
            {activeSummary?.title || t('session.untitled')}
          </span>
        </div>

        <div className="chat-topbar-right">
          {activeSessionId && <ActionPopover key={activeSessionId} label={t('session.actions')}>
            {close => <>
              <button type="button" onClick={() => { close(); onFork(); }}>
                <GitFork size={14} />{t('timeline.forkTurn')}
              </button>
              <button type="button" onClick={() => { close(); void toggleLineage(); }}>
                <GitBranch size={14} />{t('timeline.lineage')}
              </button>
              {(['md', 'jsonl'] as const).map(format => {
                const label = <><Download size={14} />{t(format === 'md' ? 'timeline.exportMd' : 'timeline.exportJsonl')}</>;
                return protectedMedia ? <button key={format} type="button" data-testid={'export-'+format}
                  onClick={() => { close(); exportSession(format); }}>{label}</button>
                  : <a key={format} href={routes.url(exportPath(format))} target="_blank" rel="noreferrer" onClick={close}>{label}</a>;
              })}
            </>}
          </ActionPopover>}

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

          {onToggleBottom && (
            <button type="button" className="btn ghost icon-only" onClick={onToggleBottom}
              aria-label={t('shell.toggleBottom')} title={t('shell.toggleBottom')} data-testid="toggle-bottom-btn">
              <PanelBottom size={15} />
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
        {/* The host header is pinned to the outer edge even if a release
            changes the order of the session's own controls. */}
        <SlotHost name="header.actions" props={{}} />
        {notificationButton}
      </header>
      {restoreIssue && <div className="host-banner-strip" role="alert">
        <span>{translateLocal(
          restoreIssue === 'creation' ? 'timeline.restoreCreationUnconfirmed' : 'timeline.restorePartial',
          locale,
          t,
        )}</span>
        <button type="button" className="btn sm" onClick={retryRestore}>{t('auth.retry')}</button>
      </div>}

      {/* Keep the composer mounted while history replaces the welcome screen.
          Changing the session still resets the keyed editor and its controls. */}
      <div className={isWelcomeEmpty ? 'welcome-stage' : undefined}
        style={isWelcomeEmpty ? undefined : { display: 'contents' }}>
        <div className={isWelcomeEmpty ? 'welcome-inner' : 'chat-active-shell'}>
          {isWelcomeEmpty ? <>
            <h1 className="welcome-heading">{t('timeline.welcomeHeading')}</h1>
            <p className="welcome-subtitle">{t(workspace ? 'timeline.welcomeSubtitle' : 'timeline.welcomeWithoutWorkspace')}</p>
          </> : (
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
                    />
                  )}

                  <TimelineHistoryLoader
                    hasMore={hasMoreEvents}
                    loading={loadingOlderEvents}
                    onLoadOlder={onLoadOlderEvents}
                  />

                  <div
                    key={activeSessionId ?? 'no-session'}
                    className="timeline-list"
                    data-testid="agent-timeline"
                  >
                    {timelineTurns.map((turn, idx) => {
                      const boundId = operationFor(turn);
                      return <TimelineTurnView
                        key={`turn-${turn.turn}`}
                        turn={turn}
                        reviewTarget={toolReviews.target?.turn === turn.turn ? toolReviews.target : undefined}
                        reviewPending={turn.uncertainTool ? toolReviews.reviewPending(turn) : undefined}
                        toolReview={turn.uncertainTool && activeSessionId
                          ? turn.reviewOperationIds?.map(id => <ToolReview key={id} routes={routes}
                              receipt={toolReviews.receipt(id)} onReceipt={toolReviews.receive}
                              sessionId={activeSessionId} operationId={id} />)
                          : undefined}
                        progress={activeSessionId && turn === lastTurn && !turn.uncertainTool
                          ? <TurnProgress events={events} turn={turn.turn} status={turn.status}
                              sessionId={activeSessionId} operationId={boundId} routes={routes} />
                          : undefined}
                        isLatestTurn={idx === timelineTurns.length - 1}
                        attachmentMetaById={attachmentMetaById}
                        onOpenFile={onOpenFile}
                        onOpenChanges={onOpenChanges}
                        onFork={() => onFork(turnForkBoundarySeq(turn))}
                        onRetry={turn.uncertainTool || (turn.status === 'failed' && boundId)
                          ? undefined : handleRetryTurn}
                        onOpenModelsSettings={onOpenModelsSettings}
                        onEditPrompt={handleEditPrompt}
                      />;
                    })}
                    {review && (checking || review.phase === 'guided') && <ReviewProgress review={review} />}
                    {settledStatus && !hasHitlGate && <div role="status" className="turn-terminal-notice">
                      {t('supervision.' + settledStatus)}
                    </div>}
                  </div>

                  {activeSessionId && pendingInputs.filter(item => item.deferred).map(input =>
                    <DeliveryNotice key={JSON.stringify([activeSessionId,input.id])} input={input} sid={activeSessionId}
                      routes={routes} onReply={onRemoteReply}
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
                      <span className="pending-input-hint">{t(review && awaitingHuman
                        ? 'supervision.queued' : checking ? 'supervision.pending' : 'timeline.sending')}</span>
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
          )}
          {storageWarning}
          {waitingForSession ? !restoreIssue && (
            <p className="welcome-subtitle" role="status">{t('timeline.loadingSession')}</p>
          ) : composerElement}
          {isWelcomeEmpty && !waitingForSession && (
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
          )}
        </div>
      </div>
    </div>
  );
}
