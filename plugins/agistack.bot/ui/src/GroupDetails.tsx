import { useEffect, useMemo, useRef, useState, type JSX } from 'react';
import {
  Activity, BookOpen, Check, ChevronRight, FolderOpen,
  MessageSquare, Pencil, Settings, Square, Target, Users, X,
} from 'lucide-react';

import { formatCompactTokens } from './BotDetails';
import { errorText, isActive, type BotClient } from './client';
import { GroupTaskBoardSection, GroupTodosSection } from './GroupWorkSections';
import { useBotI18n, type BotMessageKey } from './i18n';
import { BotAvatar, RoomAvatar, type AvatarState } from './ui/Avatar';
import { MiddleEllipsis, Segmented } from './ui/Controls';
import { isImeComposing } from './ui/motion';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotGoalStatus } from '@agistack/bot-contracts/generated/BotGoalStatus';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotRoomMode } from '@agistack/bot-contracts/generated/BotRoomMode';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

export interface GroupDetailsProps {
  room: BotRoom;
  members: BotDefinition[];
  allBots: BotDefinition[];
  tasks: BotTask[];
  client: BotClient;
  onOpenEditor: () => void;
  onOpenMemoryModal?: () => void;
  onSelectConversation?: (key: string) => void;
  onShowGoal?: () => void;
  onSetGoal?: () => void;
}

function goalStatusKey(status: BotGoalStatus): BotMessageKey {
  return `bot.goal.status.${status}`;
}

export function GroupDetails({
  room,
  members,
  allBots,
  tasks,
  client,
  onOpenEditor,
  onOpenMemoryModal,
  onSelectConversation,
  onShowGoal,
  onSetGoal,
}: GroupDetailsProps): JSX.Element {
  const { bt } = useBotI18n();
  const [editingField, setEditingField] = useState<'name' | 'notice' | null>(null);
  const [draft, setDraft] = useState('');
  const [goalDraftOpen, setGoalDraftOpen] = useState(false);
  const [goalTitle, setGoalTitle] = useState('');
  const [goalObjective, setGoalObjective] = useState('');
  const [saving, setSaving] = useState(false);
  const [stoppingTarget, setStoppingTarget] = useState<'all' | string | null>(null);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    setEditingField(null);
    setDraft('');
    setGoalDraftOpen(false);
    setGoalTitle('');
    setGoalObjective('');
  }, [room.id]);

  const memberActivity = useMemo(() => {
    const byMember = new Map<
      string,
      { state: AvatarState; progress: string; active: boolean; cancelling: boolean; canStop: boolean }
    >();
    for (const member of members) {
      const memberTasks = tasks.filter(
        (t) => !t.control && isActive(t) && (t.bot_id === member.id || t.target === 'bot:' + member.id),
      );
      if (memberTasks.length === 0) {
        byMember.set(member.id, { state: 'idle', progress: '', active: false, cancelling: false, canStop: false });
        continue;
      }
      const canStop = memberTasks.some((t) => t.state !== 'cancelling' && t.state !== 'unknown');
      const cancelling = !canStop && memberTasks.some((t) => t.state === 'cancelling');
      const waiting = memberTasks.some((t) => ['waiting_approval', 'waiting_input', 'unknown'].includes(t.state));
      const progress = memberTasks.find((t) => t.progress?.trim())?.progress?.trim() ?? '';
      byMember.set(member.id, {
        state: waiting ? 'waiting' : 'working',
        progress,
        active: true,
        cancelling,
        canStop,
      });
    }
    return byMember;
  }, [members, tasks]);

  const anyStoppable = useMemo(
    () => tasks.some((t) => !t.control && isActive(t) && t.state !== 'cancelling' && t.state !== 'unknown'),
    [tasks],
  );
  const allCancelling = useMemo(
    () => !anyStoppable && tasks.some((t) => !t.control && isActive(t) && t.state === 'cancelling'),
    [anyStoppable, tasks],
  );

  const usageStats = useMemo(() => {
    const work = tasks.filter((t) => !t.control);
    const totalTokens = work.reduce((sum, item) => sum + (item.tokens || 0), 0);
    return { totalTokens, calls: work.length };
  }, [tasks]);

  const hasActiveAdmin = useMemo(
    () => members.some((m) => m.id === room.host_id && !m.private),
    [members, room.host_id],
  );

  async function saveRoomPatch(patch: Partial<BotRoom>, closeInline = true) {
    if (saving) return;
    setSaving(true);
    try {
      await client.saveRoom({ ...room, ...patch });
      if (mountedRef.current && closeInline) {
        setEditingField(null);
        setDraft('');
      }
    } catch (err) {
      client.setError(errorText(err, client.getLocale()));
    } finally {
      if (mountedRef.current) setSaving(false);
    }
  }

  async function commitName() {
    const trimmed = draft.trim();
    if (!trimmed) return;
    if (trimmed === room.name) {
      setEditingField(null);
      return;
    }
    await saveRoomPatch({ name: trimmed });
  }

  async function commitNotice() {
    const trimmed = draft.trim();
    const nextNotice = trimmed || undefined;
    if ((room.notice ?? undefined) === nextNotice) {
      setEditingField(null);
      return;
    }
    await saveRoomPatch({ notice: nextNotice });
  }

  async function handleStop(memberId?: string) {
    if (stoppingTarget !== null) return;
    setStoppingTarget(memberId ?? 'all');
    try {
      if (memberId) await client.stopRoom(room.id, memberId);
      else await client.stopRoom(room.id);
    } catch (err) {
      client.setError(errorText(err, client.getLocale()));
    } finally {
      if (mountedRef.current) setStoppingTarget(null);
    }
  }

  async function handleCreateGoal() {
    const title = goalTitle.trim();
    if (!title || saving) return;
    setSaving(true);
    try {
      await client.mutateRoomGoal({
        room_id: room.id,
        action: 'draft',
        title,
        objective: goalObjective.trim() || undefined,
      });
      if (mountedRef.current) {
        setGoalDraftOpen(false);
        setGoalTitle('');
        setGoalObjective('');
      }
    } catch (err) {
      client.setError(errorText(err, client.getLocale()));
    } finally {
      if (mountedRef.current) setSaving(false);
    }
  }

  const roomMode: BotRoomMode = room.mode ?? 'admin_first';
  const approvalSummary = !room.workspace
    ? bt('bot.details.perMemberWorkspace')
    : room.approval_mode === 'read_only'
      ? bt('bot.permissions.readOnlyLabel')
      : room.approval_mode === 'auto'
        ? bt('bot.permissions.autoLabel')
        : bt('bot.permissions.askLabel');

  const memberCountLabel = bt(
    members.length === 1 ? 'bot.details.memberCountSingle' : 'bot.details.memberCountPlural',
    { count: members.length },
  );

  return (
    <div className="bt-details">
      <section className="bt-details-hero">
        <RoomAvatar members={members} room={room} size={52} max={4} />

        {editingField === 'name' ? (
          <div className="bt-inline-edit">
            <div className="bt-inline-edit-row">
              <input
                type="text"
                className="text-input"
                aria-label={bt('bot.room.name')}
                value={draft}
                maxLength={60}
                autoFocus
                disabled={saving}
                onChange={(e) => setDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (isImeComposing(e)) return;
                  if (e.key === 'Escape') {
                    e.preventDefault();
                    e.stopPropagation();
                    setEditingField(null);
                  } else if (e.key === 'Enter') {
                    e.preventDefault();
                    void commitName();
                  }
                }}
              />
              <button
                type="button"
                className="btn primary icon-only sm"
                aria-label={bt('bot.common.save')}
                disabled={saving || !draft.trim()}
                onClick={() => void commitName()}
              >
                <Check size={14} />
              </button>
              <button
                type="button"
                className="btn ghost icon-only sm"
                aria-label={bt('bot.common.cancel')}
                disabled={saving}
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => setEditingField(null)}
              >
                <X size={14} />
              </button>
            </div>
          </div>
        ) : (
          <button
            type="button"
            className="bt-details-name-btn"
            aria-label={bt('bot.details.renameGroup', { name: room.name })}
            onClick={() => { setEditingField('name'); setDraft(room.name); }}
          >
            <span className="bot-cut">{room.name}</span>
            <Pencil size={12} className="bt-details-edit-ico" aria-hidden="true" />
          </button>
        )}

        <small>{memberCountLabel}</small>

        <div className="bt-details-hero-actions">
          <button
            type="button"
            className="btn ghost sm"
            aria-label={bt('bot.details.fullSettings')}
            onClick={onOpenEditor}
          >
            <Settings size={14} aria-hidden="true" />
            <span>{bt('bot.details.fullSettings')}</span>
          </button>
        </div>
      </section>

      <section className="bt-details-card">
        <div className="bt-details-card-head">
          <span className="bt-details-card-title">{bt('bot.room.notice')}</span>
          {editingField !== 'notice' && (
            <button
              type="button"
              className="btn ghost sm"
              aria-label={bt('bot.details.editNotice')}
              onClick={() => { setEditingField('notice'); setDraft(room.notice ?? ''); }}
            >
              <Pencil size={12} aria-hidden="true" />
              <span>{bt('bot.common.edit')}</span>
            </button>
          )}
        </div>

        {editingField === 'notice' ? (
          <div className="bt-inline-edit">
            <textarea
              className="text-area"
              rows={3}
              aria-label={bt('bot.room.notice')}
              maxLength={2000}
              autoFocus
              disabled={saving}
              value={draft}
              placeholder={bt('bot.details.addNotice')}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if (isImeComposing(e)) return;
                if (e.key === 'Escape') {
                  e.preventDefault();
                  e.stopPropagation();
                  setEditingField(null);
                } else if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
                  e.preventDefault();
                  void commitNotice();
                }
              }}
            />
            <div className="bt-inline-edit-actions">
              <small>{draft.length} / 2000</small>
              <div>
                <button
                  type="button"
                  className="btn ghost sm"
                  disabled={saving}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => setEditingField(null)}
                >
                  {bt('bot.common.cancel')}
                </button>
                <button
                  type="button"
                  className="btn primary sm"
                  disabled={saving}
                  onClick={() => void commitNotice()}
                >
                  {bt('bot.common.save')}
                </button>
              </div>
            </div>
          </div>
        ) : room.notice?.trim() ? (
          <div className="bt-instructions-body">{room.notice}</div>
        ) : (
          <button
            type="button"
            className="bt-details-role-btn"
            onClick={() => { setEditingField('notice'); setDraft(''); }}
          >
            <span className="bt-details-placeholder">{bt('bot.details.addNotice')}</span>
          </button>
        )}
      </section>

      <GroupTodosSection roomId={room.id} todos={room.todos ?? []} client={client} />

      <section className="bt-details-card">
        <div className="bt-details-card-head">
          <span className="bt-details-card-title">
            <Users size={14} aria-hidden="true" />
            <span>{bt('bot.room.members')} · {members.length}</span>
          </span>
          <button
            type="button"
            className="btn ghost sm"
            aria-label={bt('bot.details.stopAll')}
            disabled={!anyStoppable || stoppingTarget !== null}
            onClick={() => void handleStop()}
          >
            <Square size={11} aria-hidden="true" />
            <span>{stoppingTarget === 'all' || allCancelling ? bt('bot.activity.stopping') : bt('bot.details.stopAll')}</span>
          </button>
        </div>

        <ul className="bt-member-list" aria-label={bt('bot.room.members')}>
          {members.map((member) => {
            const info = memberActivity.get(member.id) ?? {
              state: 'idle' as const,
              progress: '',
              active: false,
              cancelling: false,
              canStop: false,
            };
            const isAdmin = member.id === room.host_id;
            const statusText = info.cancelling
              ? bt('bot.activity.stopping')
              : info.progress
                || (info.state === 'waiting'
                  ? bt('bot.details.memberWaiting')
                  : info.state === 'working'
                    ? bt('bot.details.memberWorking')
                    : bt('bot.details.memberIdle'));
            return (
              <li key={member.id} className="bt-member-row">
                <BotAvatar bot={member} size={28} state={info.state} admin={isAdmin} />
                <div className="bt-member-info">
                  <div className="bt-member-name-line">
                    <strong className="bot-cut">{member.name}</strong>
                    {isAdmin && <span className="pill">{bt('bot.details.adminBadge')}</span>}
                  </div>
                  <span
                    className="bt-member-status bot-cut"
                    data-active={info.state === 'working' ? 'true' : undefined}
                    data-waiting={info.state === 'waiting' ? 'true' : undefined}
                  >
                    {statusText}
                  </span>
                </div>
                {onSelectConversation && (
                  <button
                    type="button"
                    className="btn ghost icon-only sm"
                    aria-label={bt('bot.details.openMemberChat', { name: member.name })}
                    title={bt('bot.details.openMemberChat', { name: member.name })}
                    onClick={() => onSelectConversation('bot:' + member.id)}
                  >
                    <MessageSquare size={13} aria-hidden="true" />
                  </button>
                )}
                {info.active && (info.canStop || info.cancelling) && (
                  <button
                    type="button"
                    className="btn ghost sm"
                    aria-label={bt('bot.details.stopMember', { name: member.name })}
                    disabled={stoppingTarget !== null || !info.canStop}
                    onClick={() => void handleStop(member.id)}
                  >
                    <Square size={10} aria-hidden="true" />
                    <span>
                      {stoppingTarget === 'all' || stoppingTarget === member.id || info.cancelling
                        ? bt('bot.activity.stopping')
                        : bt('bot.details.stop')}
                    </span>
                  </button>
                )}
              </li>
            );
          })}
        </ul>
      </section>

      <GroupTaskBoardSection
        roomId={room.id}
        boardTasks={room.board_tasks ?? []}
        members={members}
        allBots={allBots}
        client={client}
      />

      <section className="bt-details-card">
        <div className="bt-details-card-head">
          <span className="bt-details-card-title">
            <Target size={14} aria-hidden="true" />
            <span>{bt('bot.details.goal')}</span>
          </span>
          {room.goal ? (
            <button type="button" className="btn ghost sm" onClick={() => onShowGoal?.()}>
              {bt('bot.details.showGoal')}
            </button>
          ) : !goalDraftOpen ? (
            <button
              type="button"
              className="btn ghost sm"
              disabled={!hasActiveAdmin && !onSetGoal}
              onClick={() => {
                if (onSetGoal) onSetGoal();
                else setGoalDraftOpen(true);
              }}
            >
              {bt('bot.details.setGoal')}
            </button>
          ) : null}
        </div>

        {room.goal ? (
          <div className="bt-details-row-text">
            <div className="bt-member-name-line">
              <strong className="bot-cut">{room.goal.title}</strong>
              <span className="pill">{bt(goalStatusKey(room.goal.status))}</span>
            </div>
            {room.goal.objective && <span className="bt-details-row-value">{room.goal.objective}</span>}
          </div>
        ) : goalDraftOpen ? (
          <div className="bt-inline-edit">
            <input
              type="text"
              className="text-input"
              autoFocus
              maxLength={120}
              disabled={saving}
              aria-label={bt('bot.details.goalTitle')}
              placeholder={bt('bot.details.goalTitlePlaceholder')}
              value={goalTitle}
              onChange={(e) => setGoalTitle(e.target.value)}
              onKeyDown={(e) => {
                if (isImeComposing(e)) return;
                if (e.key === 'Escape') {
                  e.preventDefault();
                  e.stopPropagation();
                  setGoalDraftOpen(false);
                } else if (e.key === 'Enter') {
                  e.preventDefault();
                  void handleCreateGoal();
                }
              }}
            />
            <textarea
              className="text-area"
              rows={2}
              maxLength={2000}
              disabled={saving}
              aria-label={bt('bot.details.goalObjective')}
              placeholder={bt('bot.details.goalObjectivePlaceholder')}
              value={goalObjective}
              onChange={(e) => setGoalObjective(e.target.value)}
              onKeyDown={(e) => {
                if (isImeComposing(e)) return;
                if (e.key === 'Escape') {
                  e.preventDefault();
                  e.stopPropagation();
                  setGoalDraftOpen(false);
                }
              }}
            />
            <div className="bt-inline-edit-actions">
              <div />
              <div>
                <button
                  type="button"
                  className="btn ghost sm"
                  disabled={saving}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => setGoalDraftOpen(false)}
                >
                  {bt('bot.common.cancel')}
                </button>
                <button
                  type="button"
                  className="btn primary sm"
                  disabled={saving || !goalTitle.trim()}
                  onClick={() => void handleCreateGoal()}
                >
                  {bt('bot.details.createGoal')}
                </button>
              </div>
            </div>
          </div>
        ) : (
          <small>{hasActiveAdmin ? bt('bot.details.noGoal') : bt('bot.details.goalAdminRequired')}</small>
        )}
      </section>

      <div className="bt-details-stack-rows">
        <div className="bt-details-row">
          <span className="bt-details-row-text">
            <span className="bt-details-row-label">{bt('bot.details.whoAnswers')}</span>
          </span>
          <Segmented<BotRoomMode>
            value={roomMode}
            label={bt('bot.details.whoAnswers')}
            disabled={saving}
            options={[
              { value: 'admin_first', label: bt('bot.room.modeAdminFirst') },
              { value: 'everyone', label: bt('bot.room.modeEveryone') },
            ]}
            onChange={(next) => void saveRoomPatch({ mode: next }, false)}
          />
        </div>

        <button type="button" className="bt-details-row" onClick={onOpenEditor}>
          <span className="bt-details-row-lead">
            <FolderOpen size={15} aria-hidden="true" />
            <span className="bt-details-row-text">
              <span className="bt-details-row-label">{bt('bot.details.workspaceAndPerms')}</span>
              <span className="bt-details-row-value">
                {room.workspace ? (
                  <>
                    <MiddleEllipsis text={room.workspace} kind="path" />
                    {' · '}
                    {approvalSummary}
                  </>
                ) : (
                  approvalSummary
                )}
              </span>
            </span>
          </span>
          <span className="bt-details-row-tail">
            <span>{bt('bot.details.configure')}</span>
            <ChevronRight size={14} aria-hidden="true" />
          </span>
        </button>

        <button
          type="button"
          className="bt-details-row"
          onClick={() => (onOpenMemoryModal ? onOpenMemoryModal() : onOpenEditor())}
        >
          <span className="bt-details-row-lead">
            <BookOpen size={15} aria-hidden="true" />
            <span className="bt-details-row-text">
              <span className="bt-details-row-label">{bt('bot.details.groupMemory')}</span>
              <span className="bt-details-row-value">{bt('bot.details.manageAction')}</span>
            </span>
          </span>
          <span className="bt-details-row-tail">
            <ChevronRight size={14} aria-hidden="true" />
          </span>
        </button>

        <div className="bt-details-row">
          <span className="bt-details-row-lead">
            <Activity size={15} aria-hidden="true" />
            <span className="bt-details-row-text">
              <span className="bt-details-row-label">{bt('bot.details.usage')}</span>
              <span className="bt-details-row-value">
                {usageStats.calls > 0
                  ? bt('bot.details.usageSummary', {
                      tokens: formatCompactTokens(usageStats.totalTokens),
                      calls: usageStats.calls,
                    })
                  : bt('bot.details.usageEmpty')}
              </span>
            </span>
          </span>
        </div>
      </div>
    </div>
  );
}
