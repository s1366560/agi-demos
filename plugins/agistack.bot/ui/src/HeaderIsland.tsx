import { useEffect, useMemo, useRef, useState, type JSX, type ReactNode } from 'react';
import {
  ArrowLeft, ArrowRight, BellOff, Check, CircleAlert, CloudOff,
  PanelLeftOpen, Plug, Settings2, Square, X,
} from 'lucide-react';

import { ActionCard } from './ActionCard';
import { errorText, isActive, nameFor, type BotClient } from './client';
import { GoalIslandPod } from './GoalIslandPod';
import { useBotI18n } from './i18n';
import { BotAvatar, RoomAvatar, type AvatarState } from './ui/Avatar';
import {
  DynamicIsland, IslandNotice, IslandPager, IslandPanel, IslandPod,
  type IslandPodEntry,
} from './ui/DynamicIsland';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

export interface HeaderIslandProps {
  bot?: BotDefinition;
  room?: BotRoom;
  members: BotDefinition[];
  tasks: BotTask[];
  client: BotClient;
  detailsOpen: boolean;
  memoryUpdatedAt?: number;
  onToggleDetails: () => void;
  onOpenSettings: () => void;
  onInspectTask: (task: BotTask) => void;
  onSelectConversation: (conversationKey: string) => void;
  notificationButton?: ReactNode;
  onOpenConnections?: () => void;
  allBots?: BotDefinition[];
  sidebarCollapsed?: boolean;
  onExpandSidebar?: () => void;
  statusOnly?: boolean;
  openGoalSignal?: number;
}

const MEMORY_NOTICE_MS = 3200;

export function HeaderIsland({
  bot,
  room,
  members,
  tasks,
  client,
  detailsOpen,
  memoryUpdatedAt = 0,
  onToggleDetails,
  onOpenSettings,
  onInspectTask,
  onSelectConversation,
  notificationButton,
  onOpenConnections,
  allBots,
  sidebarCollapsed = false,
  onExpandSidebar,
  statusOnly = false,
  openGoalSignal = 0,
}: HeaderIslandProps): JSX.Element | null {
  const { bt, t } = useBotI18n();
  const [openPod, setOpenPod] = useState<'approvals' | 'work' | 'goal' | null>(null);
  const [approvalIdx, setApprovalIdx] = useState(0);
  const [showMemoryNotice, setShowMemoryNotice] = useState(false);
  const [stoppingIds, setStoppingIds] = useState<ReadonlySet<string>>(() => new Set());
  const stoppingRef = useRef(new Set<string>());
  const mountedRef = useRef(true);
  const conversationKey = room ? 'room:' + room.id : bot ? 'bot:' + bot.id : '';

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    setOpenPod(null);
    setApprovalIdx(0);
  }, [conversationKey]);

  async function handleStopTask(item: BotTask) {
    if (item.state === 'cancelling' || stoppingRef.current.has(item.task_id)) return;
    stoppingRef.current.add(item.task_id);
    setStoppingIds((prev) => new Set(prev).add(item.task_id));
    try {
      await client.control({
        action: 'cancel',
        task_id: item.task_id,
        expected_revision: item.revision,
      });
    } catch (err) {
      client.setError(errorText(err, client.getLocale()));
    } finally {
      stoppingRef.current.delete(item.task_id);
      if (mountedRef.current) {
        setStoppingIds((prev) => {
          if (!prev.has(item.task_id)) return prev;
          const next = new Set(prev);
          next.delete(item.task_id);
          return next;
        });
      }
    }
  }

  const lastGoalSignal = useRef(openGoalSignal);

  useEffect(() => {
    if (openGoalSignal > lastGoalSignal.current) {
      lastGoalSignal.current = openGoalSignal;
      if (room?.goal) {
        setOpenPod('goal');
      }
    }
  }, [openGoalSignal, room?.goal]);

  useEffect(() => {
    if (!memoryUpdatedAt || memoryUpdatedAt <= 0) {
      setShowMemoryNotice(false);
      return;
    }
    const remaining = MEMORY_NOTICE_MS - Math.max(0, Date.now() - memoryUpdatedAt);
    if (remaining <= 0) {
      setShowMemoryNotice(false);
      return;
    }
    setShowMemoryNotice(true);
    const timer = setTimeout(() => setShowMemoryNotice(false), remaining);
    return () => clearTimeout(timer);
  }, [memoryUpdatedAt]);

  const botPool = useMemo(() => {
    if (allBots?.length) return allBots;
    if (members.length) return members;
    return bot ? [bot] : [];
  }, [allBots, members, bot]);

  const pendingApprovals = useMemo(
    () => tasks.filter((item) => item.state === 'waiting_approval' && !item.tracking_stopped),
    [tasks],
  );
  const affectedRequests = useMemo(
    () => new Set(pendingApprovals.map((item) => item.root_task_id)).size,
    [pendingApprovals],
  );
  const runningTasks = useMemo(
    () => tasks.filter((item) =>
      !item.control && isActive(item) && !['waiting_approval', 'waiting_input', 'unknown'].includes(item.state),
    ),
    [tasks],
  );

  const safeApprovalIdx = pendingApprovals.length > 0
    ? ((approvalIdx % pendingApprovals.length) + pendingApprovals.length) % pendingApprovals.length
    : 0;
  const activePending = pendingApprovals[safeApprovalIdx];

  useEffect(() => {
    if (openPod === 'approvals' && pendingApprovals.length === 0) setOpenPod(null);
    if (openPod === 'work' && runningTasks.length === 0) setOpenPod(null);
    if (openPod === 'goal' && !room?.goal) setOpenPod(null);
  }, [openPod, pendingApprovals.length, runningTasks.length, room?.goal]);

  const workingBots = useMemo(() => {
    const seen = new Set<string>();
    const list: BotDefinition[] = [];
    for (const item of runningTasks) {
      const found =
        botPool.find((b) => b.id === item.bot_id) ??
        botPool.find((b) => 'bot:' + b.id === item.target);
      if (found && !seen.has(found.id)) {
        seen.add(found.id);
        list.push(found);
      }
    }
    return list;
  }, [runningTasks, botPool]);

  const hasConversation = Boolean(room || bot);
  const name = room?.name ?? bot?.name ?? bt('bot.workspace.myBots');
  const detailsLabel = bt('bot.workspace.showDetails');
  const settingsLabel = room ? bt('bot.workspace.groupSettings') : bt('bot.workspace.botSettings');
  const connectionsLabel = bt('bot.workspace.connections');

  const offlineText = client.offline === 'auth'
    ? bt('bot.workspace.offlineAuth')
    : client.offline === 'permission'
      ? bt('bot.workspace.offlinePermission')
      : client.offline === 'rate'
        ? bt('bot.workspace.offlineRate')
        : client.offline === 'reconnecting'
          ? bt('bot.workspace.offlineReconnecting')
          : client.offline === 'service' && client.data
            ? bt('bot.workspace.offlineService')
            : bt('bot.workspace.offlineGeneric');

  const pods: Array<IslandPodEntry | null> = [];

  if (client.offline) {
    pods.push({
      id: 'connection-offline',
      node: (
        <IslandPod
          dotTone={client.offline === 'auth' || client.offline === 'permission' ? 'danger' : 'warn'}
          icon={<CloudOff size={14} />}
          label={<span role={client.data ? 'status' : 'alert'}>{offlineText}</span>}
          expandable={false}
          action={
            <button type="button" className="btn sm" onClick={() => void client.refresh(true)}>
              {bt('bot.common.retry')}
            </button>
          }
        />
      ),
    });
  } else if (client.syncing) {
    pods.push({
      id: 'connection-syncing',
      node: (
        <IslandPod
          dotTone="accent"
          label={<span role="status">{bt('bot.workspace.syncingMessages')}</span>}
          expandable={false}
        />
      ),
    });
  }

  if (client.unchecked > 0 || client.missing) {
    pods.push({
      id: 'control-receipts',
      node: (
        <IslandPod
          dotTone="warn"
          icon={<CircleAlert size={14} />}
          label={<span role="status">{bt('bot.error.controlNotAck')}</span>}
          expandable={false}
          action={
            client.unchecked > 0 ? (
              <button type="button" className="btn sm" onClick={client.checkControls}>
                {bt('bot.workspace.checkReceipts')}
              </button>
            ) : (
              <button
                type="button" className="btn ghost icon-only"
                aria-label={t('common.dismiss')} onClick={() => client.setMissing(false)}
              >
                <X size={14} />
              </button>
            )
          }
        />
      ),
    });
  }

  if (client.error) {
    pods.push({
      id: 'client-error',
      node: (
        <IslandPod
          dotTone="danger"
          icon={<CircleAlert size={14} />}
          label={<span role="alert">{client.error}</span>}
          expandable={false}
          action={
            <button
              type="button" className="btn ghost icon-only"
              aria-label={t('common.dismiss')} onClick={() => client.setError('')}
            >
              <X size={14} />
            </button>
          }
        />
      ),
    });
  }

  if (!statusOnly && hasConversation && pendingApprovals.length > 0 && activePending) {
    const pendingLabel = bt(
      affectedRequests === 1 ? 'bot.workspace.pendingSingle' : 'bot.workspace.pendingPlural',
      { pending: pendingApprovals.length, affected: affectedRequests },
    );
    pods.push({
      id: 'approvals',
      open: openPod === 'approvals',
      node: (
        <IslandPod
          dotTone="warn"
          icon={<CircleAlert size={14} />}
          label={pendingLabel}
          open={openPod === 'approvals'}
          onClick={() => setOpenPod((prev) => (prev === 'approvals' ? null : 'approvals'))}
          panel={
            <IslandPanel
              label={bt('bot.island.pendingApprovals')}
              footer={
                <>
                  <IslandPager
                    count={pendingApprovals.length}
                    index={safeApprovalIdx}
                    label={bt('bot.island.pendingApprovals')}
                    onStep={(delta) =>
                      setApprovalIdx((prev) => (prev + delta + pendingApprovals.length) % pendingApprovals.length)
                    }
                    onSelect={setApprovalIdx}
                  />
                  <button
                    type="button"
                    className="btn ghost sm"
                    onClick={() => {
                      setOpenPod(null);
                      onInspectTask(activePending);
                    }}
                  >
                    {bt('bot.notice.viewTask')}
                  </button>
                </>
              }
            >
              <ActionCard task={activePending} bots={botPool} control={client.control} />
            </IslandPanel>
          }
        />
      ),
    });
  }

  if (!statusOnly && hasConversation && runningTasks.length > 0) {
    const allStopping = runningTasks.every(
      (item) => item.state === 'cancelling' || stoppingIds.has(item.task_id),
    );
    const workLabel = allStopping
      ? bt('bot.activity.stopping')
      : room
        ? bt(
            (workingBots.length || runningTasks.length) === 1
              ? 'bot.island.memberWorkingSingle'
              : 'bot.island.memberWorkingPlural',
            { count: workingBots.length || runningTasks.length },
          )
        : bt(
            runningTasks.length === 1 ? 'bot.island.tasksRunningSingle' : 'bot.island.tasksRunningPlural',
            { count: runningTasks.length },
          );

    pods.push({
      id: 'member-work',
      open: openPod === 'work',
      node: (
        <IslandPod
          dotTone={allStopping ? 'warn' : 'green'}
          label={workLabel}
          faces={workingBots.length > 0 ? <RoomAvatar members={workingBots} size={22} max={3} /> : undefined}
          open={openPod === 'work'}
          onClick={() => setOpenPod((prev) => (prev === 'work' ? null : 'work'))}
          panel={
            <IslandPanel label={bt('bot.island.activeWork')}>
              <div className="bt-island-work-list">
                {runningTasks.map((item) => {
                  const actor = botPool.find((b) => b.id === item.bot_id);
                  const actorName = actor?.name ?? nameFor(item.target, botPool);
                  const canJumpDm = Boolean(room && actor);
                  const itemStopping = item.state === 'cancelling' || stoppingIds.has(item.task_id);
                  return (
                    <div key={item.task_id} className="bt-island-work-row">
                      <BotAvatar bot={actor} size={22} state="working" showBadge={false} />
                      <div className="bt-island-work-info">
                        <strong className="bot-cut">{actorName}</strong>
                        <span className="bot-cut">
                          {itemStopping ? bt('bot.activity.stopping') : item.progress?.trim() || item.objective}
                        </span>
                      </div>
                      <div className="bt-island-work-actions">
                        {canJumpDm && actor ? (
                          <button
                            type="button" className="btn ghost sm"
                            onClick={() => { setOpenPod(null); onSelectConversation('bot:' + actor.id); }}
                          >
                            {bt('bot.island.openChat')}
                          </button>
                        ) : null}
                        <button
                          type="button" className="btn ghost sm"
                          onClick={() => { setOpenPod(null); onInspectTask(item); }}
                        >
                          {bt('bot.notice.viewTask')}
                        </button>
                        <button
                          type="button" className="btn ghost sm"
                          disabled={itemStopping}
                          aria-label={bt('bot.island.stop')}
                          onClick={() => void handleStopTask(item)}
                        >
                          <Square size={11} aria-hidden="true" />
                          <span>{itemStopping ? bt('bot.activity.stopping') : bt('bot.island.stop')}</span>
                        </button>
                      </div>
                    </div>
                  );
                })}
              </div>
            </IslandPanel>
          }
        />
      ),
    });
  }

  if (!statusOnly && hasConversation && room?.goal) {
    pods.push({
      id: 'goal',
      open: openPod === 'goal',
      node: (
        <GoalIslandPod
          room={room}
          members={members}
          open={openPod === 'goal'}
          onToggle={() => setOpenPod((prev) => (prev === 'goal' ? null : 'goal'))}
          onMutateGoal={(cmd) => client.mutateRoomGoal(cmd)}
          onStopRoom={(roomId, memberId) => client.stopRoom(roomId, memberId)}
          onError={(err) => client.setError(errorText(err, client.getLocale()))}
        />
      ),
    });
  }

  if (statusOnly) {
    if (pods.length === 0) return null;
    return (
      <div className="bt-header-strip bt-header-strip-status">
        <DynamicIsland pods={pods} label={bt('bot.workspace.myBots')} />
      </div>
    );
  }

  const avatarState: AvatarState = pendingApprovals.length > 0
    ? 'waiting'
    : runningTasks.length > 0
      ? 'working'
      : 'idle';

  const identityPill = (
    <div className="bt-island-identity">
      {hasConversation ? (
        <button
          type="button"
          className="bt-island-pill-btn"
          aria-label={detailsLabel}
          title={detailsLabel}
          aria-expanded={detailsOpen}
          onClick={onToggleDetails}
        >
          {room ? (
            <RoomAvatar members={members} room={room} size={24} max={3} />
          ) : (
            <BotAvatar bot={bot} size={24} state={avatarState} showBadge={false} />
          )}
          <span className="bt-island-title">{name}</span>
          {bot?.muted ? (
            <span className="bot-muted" title={bt('bot.workspace.notificationsMuted')}>
              <BellOff size={13} aria-hidden="true" />
            </span>
          ) : null}
          <span className="bt-island-arrow" aria-hidden="true">
            {detailsOpen ? <ArrowLeft size={14} /> : <ArrowRight size={14} />}
          </span>
        </button>
      ) : (
        <span className="bt-island-title">{name}</span>
      )}
      <IslandNotice
        shown={showMemoryNotice}
        icon={<Check size={12} />}
        label={bt('bot.island.memoryUpdated')}
      />
    </div>
  );

  return (
    <header className="bt-header-strip">
      <div className="bt-header-lead">
        {sidebarCollapsed && onExpandSidebar ? (
          <button
            type="button" className="btn ghost icon-only"
            aria-label={bt('bot.sidebar.expandSidebar')} title={bt('bot.sidebar.expandSidebar')}
            onClick={onExpandSidebar}
          >
            <PanelLeftOpen size={17} />
          </button>
        ) : null}
      </div>

      <div className="bt-header-center">
        <DynamicIsland
          pill={identityPill}
          pods={pods}
          expanded={openPod !== null}
          dismissible={openPod !== null}
          onClose={() => setOpenPod(null)}
          label={name}
        />
      </div>

      <div className="bt-header-actions">
        {notificationButton}
        {hasConversation && !room && onOpenConnections ? (
          <button
            type="button" className="btn ghost icon-only"
            aria-label={connectionsLabel} title={connectionsLabel}
            onClick={onOpenConnections}
          >
            <Plug size={16} />
          </button>
        ) : null}
        {hasConversation ? (
          <button
            type="button" className="btn ghost icon-only"
            aria-label={settingsLabel} title={settingsLabel}
            onClick={onOpenSettings}
          >
            <Settings2 size={16} />
          </button>
        ) : null}
      </div>
    </header>
  );
}
