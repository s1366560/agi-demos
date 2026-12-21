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
import { ChatStatusCards } from './ChatStatusCards';
import { ComposerDock } from './composer/ComposerDock';
import { MarkdownBody } from '@agistack/ui-primitives';
import { useComposerDraft } from './composer/useComposerDraft';
import { ActionPopover } from './ActionPopover';
import { useAgentRuntime } from './AgentRuntimeContext';
import { ToolReview } from './ToolReview';
import { TurnProgress } from './ResumeTurn';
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
  onSend: (message: string, attachmentIds?: string[], upload?: UploadStaged) => void | Promise<boolean | void>;
  onSteer: (message: string) => void | Promise<boolean | void>;
  onCancel: () => void;
  onFork: (atSeq?: number) => void;
  onResolveApproval?: (callId: string, decision: string, text?: string) => void | Promise<void>;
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
  const { waitingForSession, restoreIssue, retryRestore, handleLoadOlderEvents, localSession, editDraft } = useAgentRuntime();
  const routes = sdk.routes;
  const { mode: savedMode, pendingApproval: hasPendingPlan, todoCount, changeMode, PlanReviewCard, TodoDock, workspace } = useAgentPorts();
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
    preparePrependAnchor,
  } = useChatScroll({
    sessionId: activeSessionId,
    turnCount: timelineTurns.length,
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
  const protectedMedia = !!routes.fetchBlob && sdk.auth.getPrincipal()?.auth_method === 'jwt';
  const exportSession = (format:'md'|'jsonl') => {
    const path = exportPath(format);
    if (protectedMedia) void download(sdk,path,activeSessionId+'.'+format,t('timeline.downloadFailed'));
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
  const steer = isTurnActivelyRunning && !stagedAttachments.length;
  const ready = activeSessionId || !workspace?.draft || (localSession?.selection?.folders.length &&
    localSession.selection.folders.every(f=>!f.mode || !!f.branch?.trim()));
  const canSubmit = !!ready && !sending && !uploading && (!!text || !!stagedAttachments.length)
    && (slashCommands.has(key) ? !!slashCommands.get(key) : steer || !unavailablePreset);
  const submit = () => {
    if (!canSubmit) return;
    if (slashCommands.has(key)) return slashCommands.get(key)?.();
    void send(() => steer ? onSteer(text) : stagedAttachments.length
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

  const hasHitlGate = effectiveApprovals.length > 0 || awaitingHuman || hasPendingPlan;

  const composerElement = (
    <SlotHost
      name="conversation.composer"
      props={{ sessionId: activeSessionId, isStreaming: isTurnActivelyRunning }}
    >
      <div className={`composer-takeover-stack ${isWelcomeEmpty ? 'centered' : ''}`}>
        {hasHitlGate ? (
          <div className="composer-gate-wrap" data-testid="hitl-takeover-gate">
            <TodoDock />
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

            {awaitingHuman && effectiveApprovals.length === 0 && (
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
            )}

            {hasPendingPlan && (
              <PlanReviewCard key={activeSessionId} onApprovePlan={onApprovePlan} />
            )}
          </div>
        ) : (
          <ComposerDock
            key={activeSessionId ?? localSession?.id}
            canSubmit={canSubmit}
            steer={steer}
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
            onSelectPreset={localSession ? preset => editDraft?.({preset}) : setSelectedPresetId}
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
            onCancel={onCancel}
            textareaRef={textareaRef}
          />
        )}
      </div>
    </SlotHost>
  );

  return (
    <div className="chat-workbench">
      {restoreIssue && <div className="host-banner-strip" role="alert">
        <span>{translateLocal(
          restoreIssue === 'creation' ? 'timeline.restoreCreationUnconfirmed' : 'timeline.restorePartial',
          locale,
          t,
        )}</span>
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
      </header>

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
                        onFork={() => onFork(turnForkBoundarySeq(turn))}
                        onRetry={handleRetryTurn}
                        onOpenModelsSettings={onOpenModelsSettings}
                        onEditPrompt={handleEditPrompt}
                      />
                    ))}
                    {activeSessionId && lastTurn && !lastTurn.uncertainTool && <TurnProgress events={events} turn={lastTurn.turn} status={lastTurn.status} sessionId={activeSessionId} operationId={lastTurn.userMessages[0]?.operationId} routes={routes} />}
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
          )}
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
