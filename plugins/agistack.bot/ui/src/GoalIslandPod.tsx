import { useEffect, useMemo, useRef, useState, type JSX } from 'react';
import { Pause, Play, Square, Target, Trash2 } from 'lucide-react';

import './InboxView.css';

import { useBotI18n, type BotMessageKey } from './i18n';
import { BotAvatar, RoomAvatar } from './ui/Avatar';
import { IslandPanel, IslandPod } from './ui/DynamicIsland';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotGoalStageStatus } from '@agistack/bot-contracts/generated/BotGoalStageStatus';
import type { BotGoalStatus } from '@agistack/bot-contracts/generated/BotGoalStatus';
import type { BotGoalTaskStatus } from '@agistack/bot-contracts/generated/BotGoalTaskStatus';
import type { BotGroupGoalCommand } from '@agistack/bot-contracts/generated/BotGroupGoalCommand';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';

export interface GoalIslandPodProps {
  room: BotRoom;
  members: BotDefinition[];
  onMutateGoal: (command: BotGroupGoalCommand) => Promise<unknown>;
  onStopRoom?: (roomId: string, memberId?: string) => Promise<unknown>;
  onError?: (error: unknown) => void;
  open?: boolean;
  onToggle?: () => void;
}

function StepCheckSvg() {
  return (
    <svg width="11" height="11" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path
        d="M3.5 8.5L6.5 11.5L12.5 4.5"
        stroke="currentColor"
        strokeWidth="2"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

function goalStatusKey(status: BotGoalStatus): BotMessageKey {
  return `bot.goal.status.${status}`;
}

function stageStatusKey(status: BotGoalStageStatus): BotMessageKey {
  return `bot.goal.stageStatus.${status}`;
}

function taskStatusKey(status: BotGoalTaskStatus): BotMessageKey {
  return `bot.goal.taskStatus.${status}`;
}

function goalDotTone(status: BotGoalStatus, waitingUser: boolean) {
  if (waitingUser) return 'warn' as const;
  if (status === 'active' || status === 'complete') return 'green' as const;
  if (status === 'paused') return 'warn' as const;
  if (status === 'stopped') return 'danger' as const;
  return 'accent' as const;
}

export function GoalIslandPod({
  room,
  members,
  onMutateGoal,
  onStopRoom,
  onError,
  open: controlledOpen,
  onToggle,
}: GoalIslandPodProps): JSX.Element | null {
  const { bt } = useBotI18n();
  const goal = room.goal;
  const [uncontrolledOpen, setUncontrolledOpen] = useState(false);
  const [previewStage, setPreviewStage] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  const [localError, setLocalError] = useState('');
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    setPreviewStage(null);
    setLocalError('');
  }, [goal?.id, goal?.current_stage]);

  const isOpen = controlledOpen ?? uncontrolledOpen;
  const handleToggle = () => {
    if (onToggle) onToggle();
    else setUncontrolledOpen((prev) => !prev);
  };

  const memberById = useMemo(
    () => new Map(members.map((m) => [m.id, m])),
    [members],
  );

  const activeMembers = useMemo(() => {
    if (!goal) return [];
    const stageIdx = goal.stages.length > 0
      ? Math.min(goal.stages.length - 1, Math.max(0, goal.current_stage))
      : -1;
    const stage = stageIdx >= 0 ? goal.stages[stageIdx] : undefined;
    if (stage && stage.tasks.length > 0) {
      const seen = new Set<string>();
      const picked: BotDefinition[] = [];
      for (const taskItem of stage.tasks) {
        const m = memberById.get(taskItem.member_id);
        if (m && !seen.has(m.id)) {
          seen.add(m.id);
          picked.push(m);
        }
      }
      if (picked.length > 0) return picked;
    }
    return members;
  }, [goal, memberById, members]);

  if (!goal) return null;

  const totalStages = goal.stages.length;
  const activeStageIdx = totalStages > 0
    ? Math.min(totalStages - 1, Math.max(0, goal.current_stage))
    : 0;
  const shownIdx = previewStage !== null && previewStage < totalStages ? previewStage : activeStageIdx;
  const shownStage = totalStages > 0 ? goal.stages[shownIdx] : undefined;

  const passedCount = goal.stages.filter((s) => s.status === 'passed').length;
  const displayStage = goal.status === 'complete'
    ? totalStages
    : Math.min(totalStages, Math.max(1, goal.current_stage + 1));
  const progressPct = totalStages > 0
    ? goal.status === 'complete'
      ? 100
      : Math.round((passedCount / totalStages) * 100)
    : 0;

  async function runGoalAction(action: 'pause' | 'resume' | 'stop' | 'clear') {
    if (busy) return;
    setBusy(true);
    setLocalError('');
    try {
      await onMutateGoal({ room_id: room.id, action });
    } catch (err) {
      if (onError) onError(err);
      else if (mountedRef.current) {
        setLocalError(err instanceof Error ? err.message : bt('bot.error.generic'));
      }
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  }

  async function runStopRoom() {
    if (busy || !onStopRoom) return;
    setBusy(true);
    setLocalError('');
    try {
      await onStopRoom(room.id);
    } catch (err) {
      if (onError) onError(err);
      else if (mountedRef.current) {
        setLocalError(err instanceof Error ? err.message : bt('bot.error.generic'));
      }
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  }

  const canPause = goal.status === 'active';
  const canResume = goal.status === 'paused';
  const canStop = goal.status === 'drafting' || goal.status === 'active' || goal.status === 'paused';
  const canClear = goal.status === 'complete' || goal.status === 'stopped';

  const triggerMeta = totalStages > 0 ? (
    <span className="bt-goal-trigger-meta">
      <span className="bt-goal-bar" aria-hidden="true">
        <span className="bt-goal-bar-fill" style={{ width: `${progressPct}%` }} />
      </span>
      <span>{bt('bot.goal.stageProgress', { current: displayStage, total: totalStages })}</span>
    </span>
  ) : (
    bt(goalStatusKey(goal.status))
  );

  const footer = (
    <div className="bt-goal-foot-actions">
      {canPause ? (
        <button
          type="button"
          className="btn sm"
          disabled={busy}
          onClick={() => void runGoalAction('pause')}
        >
          <Pause size={12} aria-hidden="true" />
          {bt('bot.goal.pause')}
        </button>
      ) : null}
      {canResume ? (
        <button
          type="button"
          className="btn primary sm"
          disabled={busy}
          onClick={() => void runGoalAction('resume')}
        >
          <Play size={12} aria-hidden="true" />
          {bt('bot.goal.resume')}
        </button>
      ) : null}
      {canStop ? (
        <button
          type="button"
          className="btn ghost sm"
          disabled={busy}
          onClick={() => void runGoalAction('stop')}
        >
          <Square size={11} aria-hidden="true" />
          {bt('bot.goal.stop')}
        </button>
      ) : null}
      {canClear ? (
        <button
          type="button"
          className="btn ghost sm"
          disabled={busy}
          onClick={() => void runGoalAction('clear')}
        >
          <Trash2 size={12} aria-hidden="true" />
          {bt('bot.goal.clear')}
        </button>
      ) : null}
      {onStopRoom && canStop ? (
        <button
          type="button"
          className="btn ghost sm bt-goal-foot-spacer"
          disabled={busy}
          onClick={() => void runStopRoom()}
        >
          <Square size={11} aria-hidden="true" />
          {bt('bot.goal.stopRoom')}
        </button>
      ) : null}
    </div>
  );

  return (
    <IslandPod
      dotTone={goalDotTone(goal.status, goal.waiting_user)}
      icon={<Target size={14} />}
      label={goal.title}
      meta={triggerMeta}
      faces={activeMembers.length > 0 ? <RoomAvatar members={activeMembers} size={20} max={3} /> : undefined}
      open={isOpen}
      onClick={handleToggle}
      panel={
        <IslandPanel label={bt('bot.goal.podLabel')} footer={footer}>
          <div className="bt-goal-panel">
            <div className="bt-goal-summary">
              <div className="bt-goal-summary-row">
                <span className="pill">{bt(goalStatusKey(goal.status))}</span>
                {goal.waiting_user ? (
                  <span className="pill warn">{bt('bot.inbox.goalWaitingBadge')}</span>
                ) : null}
              </div>
              {goal.objective ? <p className="bt-goal-objective">{goal.objective}</p> : null}
              {goal.constraints.length > 0 ? (
                <div className="bt-goal-constraints" aria-label={bt('bot.goal.constraints')}>
                  {goal.constraints.map((item, idx) => (
                    <span key={idx} className="pill">
                      {item}
                    </span>
                  ))}
                </div>
              ) : null}
            </div>

            {totalStages > 0 ? (
              <div className="bt-goal-stepper" role="group" aria-label={bt('bot.goal.stages')}>
                {goal.stages.map((stage, idx) => {
                  const status: BotGoalStageStatus =
                    stage.status === 'passed'
                      ? 'passed'
                      : stage.status === 'active' || idx === activeStageIdx
                        ? 'active'
                        : 'pending';
                  return (
                    <span key={idx} className="bt-goal-step-wrap">
                      <button
                        type="button"
                        className="bt-goal-step-dot"
                        data-stage-status={status}
                        data-selected={idx === shownIdx ? 'true' : undefined}
                        aria-current={idx === shownIdx ? 'step' : undefined}
                        aria-label={`${idx + 1}. ${stage.title}`}
                        title={stage.title}
                        onClick={() => setPreviewStage(idx)}
                      >
                        {status === 'passed' ? (
                          <StepCheckSvg />
                        ) : status === 'active' ? (
                          idx + 1
                        ) : (
                          <span className="bt-goal-step-hollow" aria-hidden="true" />
                        )}
                      </button>
                      {idx < totalStages - 1 ? (
                        <span
                          className="bt-goal-step-line"
                          data-passed={stage.status === 'passed' ? 'true' : undefined}
                          aria-hidden="true"
                        />
                      ) : null}
                    </span>
                  );
                })}
              </div>
            ) : null}

            {shownStage ? (
              <div className="bt-goal-stage-card">
                <div className="bt-goal-stage-head">
                  <strong className="bt-goal-stage-title">
                    {bt('bot.goal.stageHeading', { index: shownIdx + 1, title: shownStage.title })}
                  </strong>
                  <span className="pill">{bt(stageStatusKey(shownStage.status))}</span>
                </div>

                {shownStage.acceptance ? (
                  <div className="bt-goal-field">
                    <span className="bt-goal-field-label">{bt('bot.goal.acceptance')}</span>
                    <span>{shownStage.acceptance}</span>
                  </div>
                ) : null}

                {shownStage.rework_note ? (
                  <div className="bt-goal-callout" data-tone="warn">
                    <div className="bt-goal-field-label">{bt('bot.goal.reworkNote')}</div>
                    <div>{shownStage.rework_note}</div>
                  </div>
                ) : null}

                {shownStage.evidence ? (
                  <div className="bt-goal-callout" data-tone="green">
                    <div className="bt-goal-field-label">{bt('bot.goal.evidence')}</div>
                    <div>{shownStage.evidence}</div>
                  </div>
                ) : null}

                {shownStage.tasks.length > 0 ? (
                  <div className="bt-goal-field">
                    <span className="bt-goal-field-label">{bt('bot.goal.assignments')}</span>
                    <ul className="bt-goal-tasks">
                      {shownStage.tasks.map((gt) => {
                        const member = memberById.get(gt.member_id);
                        return (
                          <li key={gt.id || `${gt.member_id}:${gt.title}`} className="bt-goal-task-row">
                            <BotAvatar bot={member} size={18} showBadge={false} />
                            <div className="bt-goal-task-body">
                              <div className="bt-goal-task-head">
                                <span className="bt-goal-task-member">
                                  {member?.name ?? gt.member_id}
                                </span>
                                <span className="bt-goal-task-title">{gt.title}</span>
                              </div>
                              {gt.report ? (
                                <span className="bt-goal-task-report">{gt.report}</span>
                              ) : null}
                            </div>
                            <span className="pill">{bt(taskStatusKey(gt.status))}</span>
                          </li>
                        );
                      })}
                    </ul>
                  </div>
                ) : null}
              </div>
            ) : goal.acceptance ? (
              <div className="bt-goal-stage-card">
                <div className="bt-goal-field">
                  <span className="bt-goal-field-label">{bt('bot.goal.acceptance')}</span>
                  <span>{goal.acceptance}</span>
                </div>
                {goal.evidence ? (
                  <div className="bt-goal-callout" data-tone="green">
                    <div className="bt-goal-field-label">{bt('bot.goal.evidence')}</div>
                    <div>{goal.evidence}</div>
                  </div>
                ) : null}
              </div>
            ) : null}

            {goal.summary ? (
              <div className="bt-goal-callout">{goal.summary}</div>
            ) : null}

            {localError ? (
              <div role="alert" className="bt-dv-error">
                {localError}
              </div>
            ) : null}
          </div>
        </IslandPanel>
      }
    />
  );
}
