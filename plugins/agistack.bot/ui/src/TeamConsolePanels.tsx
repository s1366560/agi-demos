import { useEffect, useRef, useState, type JSX } from 'react';
import {
  Archive, ArchiveRestore, Bot, Copy, ExternalLink, Lock,
  PenLine, Plus, ShieldAlert, TriangleAlert, Users,
} from 'lucide-react';

import { formatCompactTokens } from './BotDetails';
import { draftBot, errorText, type BotClient } from './client';
import { useBotI18n } from './i18n';
import type { TeamConsoleTab } from './TeamConsole';
import { BotAvatar, RoomAvatar } from './ui/Avatar';
import { EmptyState, MiddleEllipsis, Switch } from './ui/Controls';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotUsageReport } from '@agistack/bot-contracts/generated/BotUsageReport';

const RELEASE_CONFIRM_MS = 4000;

function makeNonPrivateCopy(bot: BotDefinition, suffix: string): BotDefinition {
  const empty = draftBot();
  return {
    ...empty,
    name: (bot.name + suffix).slice(0, 60),
    avatar: bot.avatar,
    color: bot.color,
    description: bot.description,
    role: bot.role,
    instructions: bot.instructions,
    greeting: bot.greeting,
    provider: bot.provider,
    model: bot.model,
    reasoning: bot.reasoning,
    context_tokens: bot.context_tokens,
    skills: [...bot.skills],
    concurrency: bot.concurrency,
    max_depth: bot.max_depth,
    private: false,
    is_main: false,
    acp_grants: [],
  };
}

function modelLabel(bot: BotDefinition, fallback: string): string {
  const pair = [bot.provider.trim(), bot.model.trim()].filter(Boolean).join('/');
  return pair || fallback;
}

export interface OverviewPanelProps {
  data: BotSnapshot;
  usage7d: BotUsageReport | null;
  usageLoading: boolean;
  usageUnavailable: boolean;
  onEditBot: (bot: BotDefinition) => void;
  onEditRoom: (room: BotRoom) => void;
  onCreateBot: () => void;
  onCreateRoom: () => void;
  onSwitchTab: (tab: TeamConsoleTab) => void;
}

export function ConsoleOverviewPanel({
  data,
  usage7d,
  usageLoading,
  usageUnavailable,
  onEditBot,
  onEditRoom,
  onCreateBot,
  onCreateRoom,
  onSwitchTab,
}: OverviewPanelProps): JSX.Element {
  const { bt } = useBotI18n();
  const hasActiveBots = data.bots.some((b) => !b.archived && !b.disabled && !b.private);
  const blockedBots = data.bots.filter((b) => !b.archived && !b.disabled && Boolean(b.model_blocked?.trim()));
  const pendingInbox = data.inbox?.count ?? 0;
  const hasAttention = blockedBots.length > 0 || pendingInbox > 0;

  return (
    <>
      <div className="bt-console-head">
        <div>
          <h2>{bt('bot.console.tabOverview')}</h2>
          <p className="bt-console-sub">{bt('bot.console.teamSection')}</p>
        </div>
        <div className="bt-console-actions">
          <button type="button" className="btn primary sm" onClick={onCreateBot}>
            <Plus size={14} />
            {bt('bot.workspace.createBot')}
          </button>
          <button type="button" className="btn sm" disabled={!hasActiveBots} onClick={onCreateRoom}>
            <Users size={14} />
            {bt('bot.workspace.newGroup')}
          </button>
        </div>
      </div>

      {hasAttention && (
        <section className="bt-console-attention" role="status">
          <div className="bt-console-attention-head">
            <span className="bot-row">
              <TriangleAlert size={15} />
              {bt('bot.console.attentionTitle')}
            </span>
            {blockedBots.length > 0 && (
              <button type="button" className="btn sm" onClick={() => onSwitchTab('models')}>
                {bt('bot.console.fixModels')}
              </button>
            )}
          </div>
          <div className="bt-console-attention-list">
            {pendingInbox > 0 && (
              <span>{bt('bot.console.attentionPending', { count: pendingInbox })}</span>
            )}
            {blockedBots.map((bot) => (
              <span key={bot.id}>
                {bt('bot.console.attentionModelBlocked', {
                  name: bot.name,
                  reason: bot.model_blocked ?? '',
                })}
              </span>
            ))}
          </div>
        </section>
      )}

      <section className="bt-console-usage-card">
        <div className="bt-console-usage-head">
          <strong>{bt('bot.console.usage7dTitle')}</strong>
          <button type="button" className="btn ghost sm" onClick={() => onSwitchTab('usage')}>
            {bt('bot.console.usage7dViewAll')}
          </button>
        </div>
        {usageLoading && !usage7d ? (
          <span className="bt-console-sub">{bt('bot.usage.loading')}</span>
        ) : usage7d ? (
          <div className="bt-usage-kpis">
            <div className="bt-usage-kpi">
              <span className="bt-usage-kpi-label">{bt('bot.usage.totalTokens')}</span>
              <span className="bt-usage-kpi-val">{formatCompactTokens(usage7d.total_tokens)}</span>
            </div>
            <div className="bt-usage-kpi">
              <span className="bt-usage-kpi-label">{bt('bot.usage.inputOutput')}</span>
              <span className="bt-usage-kpi-val">
                {formatCompactTokens(usage7d.input_tokens)} / {formatCompactTokens(usage7d.output_tokens)}
              </span>
            </div>
            <div className="bt-usage-kpi">
              <span className="bt-usage-kpi-label">{bt('bot.usage.calls')}</span>
              <span className="bt-usage-kpi-val">{usage7d.calls.toLocaleString()}</span>
            </div>
          </div>
        ) : (
          <span className="bt-console-sub">
            {usageUnavailable ? bt('bot.console.usageUnavailable') : bt('bot.usage.emptyTitle')}
          </span>
        )}
      </section>

      {data.bots.length === 0 && data.rooms.length === 0 ? (
        <EmptyState
          icon={<Bot size={24} />}
          title={bt('bot.console.noTeamYet')}
          description={bt('bot.console.noTeamDesc')}
        />
      ) : (
        <div className="bt-console-grid">
          {data.bots.map((bot) => (
            <button
              key={`bot:${bot.id}`}
              type="button"
              className="bt-console-card"
              onClick={() => onEditBot(bot)}
            >
              <div className="bt-console-card-top">
                <BotAvatar bot={bot} size={34} showBadge={false} />
                <div className="bt-console-card-meta">
                  <span className="bt-console-card-title">{bot.name}</span>
                  <span className="bt-console-card-desc">
                    {bot.role || bot.description || modelLabel(bot, bt('bot.model.systemDefault'))}
                  </span>
                </div>
              </div>
              <div className="bt-console-pills">
                {!bot.archived && !bot.disabled && (
                  <span className="bt-console-pill">
                    {bot.autonomous ? bt('bot.permissions.autonomousMode') : bt('bot.workspace.customPermissions')}
                  </span>
                )}
                {bot.is_main && <span className="bt-console-pill" data-tone="accent">{bt('bot.console.mainBot')}</span>}
                {bot.private && <span className="bt-console-pill" data-tone="warn">{bt('bot.console.privateBadge')}</span>}
                {bot.model_blocked && (
                  <span className="bt-console-pill" data-tone="danger">{bt('bot.console.modelBlockedBadge')}</span>
                )}
                {bot.archived && <span className="bt-console-pill">{bt('bot.workspace.archived')}</span>}
                {bot.disabled && <span className="bt-console-pill">{bt('bot.workspace.disabled')}</span>}
              </div>
            </button>
          ))}
          {data.rooms.map((room) => {
            const roomMembers = data.bots.filter((b) => room.members.includes(b.id));
            return (
              <button
                key={`room:${room.id}`}
                type="button"
                className="bt-console-card"
                onClick={() => onEditRoom(room)}
              >
                <div className="bt-console-card-top">
                  <RoomAvatar members={roomMembers} room={room} size={34} />
                  <div className="bt-console-card-meta">
                    <span className="bt-console-card-title">{room.name}</span>
                    <span className="bt-console-card-desc">
                      {bt('bot.console.groupMembersCount', { count: room.members.length })}
                    </span>
                  </div>
                </div>
                <div className="bt-console-pills">
                  <span className="bt-console-pill">
                    {room.mode === 'everyone' ? bt('bot.room.modeEveryone') : bt('bot.room.modeAdminFirst')}
                  </span>
                  {room.archived && <span className="bt-console-pill">{bt('bot.workspace.archived')}</span>}
                </div>
              </button>
            );
          })}
        </div>
      )}
    </>
  );
}

export interface BotsPanelProps {
  data: BotSnapshot;
  client: BotClient;
  onEditBot: (bot: BotDefinition) => void;
  onCreateBot: () => void;
}

export function ConsoleBotsPanel({
  data,
  client,
  onEditBot,
  onCreateBot,
}: BotsPanelProps): JSX.Element {
  const { bt, locale } = useBotI18n();
  const [busyId, setBusyId] = useState<string | null>(null);
  const [error, setError] = useState('');
  const [armedId, setArmedId] = useState<string | null>(null);
  const [releasingId, setReleasingId] = useState<string | null>(null);
  const releaseTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (releaseTimerRef.current !== null) {
        clearTimeout(releaseTimerRef.current);
        releaseTimerRef.current = null;
      }
    };
  }, []);

  async function mutateBot(bot: BotDefinition, patch: Partial<BotDefinition>) {
    if (busyId) return;
    setBusyId(bot.id);
    setError('');
    try {
      await client.saveBot({ ...bot, ...patch });
    } catch (err) {
      if (mountedRef.current) setError(errorText(err, client.getLocale()));
    } finally {
      if (mountedRef.current) setBusyId(null);
    }
  }

  async function handleReleaseClick(botId: string) {
    if (releasingId) return;
    if (armedId !== botId) {
      if (releaseTimerRef.current !== null) clearTimeout(releaseTimerRef.current);
      setArmedId(botId);
      setError('');
      releaseTimerRef.current = setTimeout(() => {
        releaseTimerRef.current = null;
        if (mountedRef.current) {
          setArmedId((cur) => (cur === botId ? null : cur));
        }
      }, RELEASE_CONFIRM_MS);
      return;
    }

    if (releaseTimerRef.current !== null) {
      clearTimeout(releaseTimerRef.current);
      releaseTimerRef.current = null;
    }
    setArmedId(null);
    setReleasingId(botId);
    setError('');
    try {
      await client.releasePrivacy(botId);
    } catch (err) {
      if (mountedRef.current) setError(errorText(err, client.getLocale()));
    } finally {
      if (mountedRef.current) setReleasingId(null);
    }
  }

  const archives = data.private_archives ?? [];

  return (
    <>
      <div className="bt-console-head">
        <h2>{bt('bot.console.botsHeading')}</h2>
        <button type="button" className="btn primary sm" onClick={onCreateBot}>
          <Plus size={14} />
          {bt('bot.workspace.createBot')}
        </button>
      </div>

      {error && <div className="bot-banner" role="alert">{error}</div>}

      {data.bots.length === 0 ? (
        <EmptyState
          icon={<Bot size={24} />}
          title={bt('bot.console.noBotsYet')}
          description={bt('bot.console.noBotsDesc')}
        />
      ) : (
        <div className="bt-console-list">
          {data.bots.map((bot) => {
            const canToggleMain = !bot.archived && !bot.disabled && !bot.private;
            const isBusy = busyId === bot.id;
            return (
              <div key={bot.id} className="bt-console-row">
                <div className="bt-console-row-main">
                  <BotAvatar bot={bot} size={36} showBadge={false} />
                  <div className="bt-console-card-meta">
                    <span className="bt-console-card-title">{bot.name}</span>
                    <span className="bt-console-card-desc">
                      {[bot.role, modelLabel(bot, bt('bot.model.systemDefault'))].filter(Boolean).join(' · ')}
                    </span>
                    <div className="bt-console-pills">
                      {!bot.archived && !bot.disabled && (
                        <span className="bt-console-pill">
                          {bot.autonomous ? bt('bot.permissions.autonomousMode') : bt('bot.workspace.customPermissions')}
                        </span>
                      )}
                      {bot.is_main && (
                        <span className="bt-console-pill" data-tone="accent">{bt('bot.console.mainBot')}</span>
                      )}
                      {bot.private && (
                        <span className="bt-console-pill" data-tone="warn">
                          <Lock size={11} />
                          {bt('bot.console.privateBadge')}
                        </span>
                      )}
                      {bot.model_blocked && (
                        <span className="bt-console-pill" data-tone="danger">
                          {bt('bot.console.modelBlockedBadge')}
                        </span>
                      )}
                      {bot.archived && <span className="bt-console-pill">{bt('bot.workspace.archived')}</span>}
                      {bot.disabled && <span className="bt-console-pill">{bt('bot.workspace.disabled')}</span>}
                    </div>
                  </div>
                </div>
                <div className="bt-console-row-controls">
                  {canToggleMain && (
                    <span className="bt-console-switch-label">
                      <span>{bt('bot.console.mainBot')}</span>
                      <Switch
                        checked={Boolean(bot.is_main)}
                        disabled={isBusy}
                        label={bt('bot.console.setMainBot', { name: bot.name })}
                        onChange={(next) => void mutateBot(bot, { is_main: next })}
                      />
                    </span>
                  )}
                  <button type="button" className="btn ghost sm" disabled={isBusy} onClick={() => onEditBot(bot)}>
                    <PenLine size={13} />
                    {bt('bot.common.edit')}
                  </button>
                  {!bot.private && (
                    <button
                      type="button"
                      className="btn ghost sm"
                      disabled={isBusy}
                      onClick={() => onEditBot(makeNonPrivateCopy(bot, bt('bot.editor.copySuffix')))}
                    >
                      <Copy size={13} />
                      {bt('bot.editor.duplicate')}
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn ghost sm"
                    disabled={isBusy}
                    onClick={() => void mutateBot(bot, { archived: !bot.archived })}
                  >
                    {bot.archived ? <ArchiveRestore size={13} /> : <Archive size={13} />}
                    {bot.archived ? bt('bot.console.restore') : bt('bot.console.archive')}
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      )}

      {archives.length > 0 && (
        <section className="bt-privacy-box" aria-label={bt('bot.console.privacyTitle')}>
          <div className="bt-privacy-head">
            <h3>
              <ShieldAlert size={15} />
              {bt('bot.console.privacyTitle')}
            </h3>
            <p className="bt-console-sub">{bt('bot.console.privacyDesc')}</p>
          </div>
          {archives.map((entry) => {
            const armed = armedId === entry.bot_id;
            const releasing = releasingId === entry.bot_id;
            const dateText = entry.archived_at
              ? new Date(entry.archived_at).toLocaleDateString(locale)
              : '';
            return (
              <div key={entry.bot_id} className="bt-privacy-row">
                <div className="bt-privacy-meta">
                  <strong>{entry.bot_name || entry.bot_id}</strong>
                  <MiddleEllipsis text={entry.workspace} kind="path" className="bt-console-sub" />
                  {dateText && (
                    <small>{bt('bot.console.privacyArchivedAt', { date: dateText })}</small>
                  )}
                </div>
                <button
                  type="button"
                  className="btn sm bt-privacy-release"
                  data-armed={armed ? 'true' : undefined}
                  disabled={releasing}
                  onClick={() => void handleReleaseClick(entry.bot_id)}
                >
                  {releasing
                    ? bt('bot.console.releasing')
                    : armed
                      ? bt('bot.console.confirmRelease')
                      : bt('bot.console.releaseProtection')}
                </button>
              </div>
            );
          })}
        </section>
      )}
    </>
  );
}

export interface GroupsPanelProps {
  data: BotSnapshot;
  client: BotClient;
  onEditRoom: (room: BotRoom) => void;
  onCreateRoom: () => void;
  onSelectConversation: (key: string) => void;
  onClose: () => void;
}

export function ConsoleGroupsPanel({
  data,
  client,
  onEditRoom,
  onCreateRoom,
  onSelectConversation,
  onClose,
}: GroupsPanelProps): JSX.Element {
  const { bt } = useBotI18n();
  const [busyId, setBusyId] = useState<string | null>(null);
  const [error, setError] = useState('');
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const hasActiveBots = data.bots.some((b) => !b.archived && !b.disabled);

  async function toggleArchive(room: BotRoom) {
    if (busyId) return;
    setBusyId(room.id);
    setError('');
    try {
      await client.saveRoom({ ...room, archived: !room.archived });
    } catch (err) {
      if (mountedRef.current) setError(errorText(err, client.getLocale()));
    } finally {
      if (mountedRef.current) setBusyId(null);
    }
  }

  return (
    <>
      <div className="bt-console-head">
        <h2>{bt('bot.console.groupsHeading')}</h2>
        <button type="button" className="btn primary sm" disabled={!hasActiveBots} onClick={onCreateRoom}>
          <Plus size={14} />
          {bt('bot.workspace.newGroup')}
        </button>
      </div>

      {error && <div className="bot-banner" role="alert">{error}</div>}

      {data.rooms.length === 0 ? (
        <EmptyState
          icon={<Users size={24} />}
          title={bt('bot.console.noGroupsYet')}
          description={bt('bot.console.noGroupsDesc')}
        />
      ) : (
        <div className="bt-console-list">
          {data.rooms.map((room) => {
            const roomMembers = data.bots.filter((b) => room.members.includes(b.id));
            const adminName = data.bots.find((b) => b.id === room.host_id)?.name || room.host_id;
            const isBusy = busyId === room.id;
            return (
              <div key={room.id} className="bt-console-row">
                <div className="bt-console-row-main">
                  <RoomAvatar members={roomMembers} room={room} size={36} />
                  <div className="bt-console-card-meta">
                    <span className="bt-console-card-title">{room.name}</span>
                    <span className="bt-console-card-desc">
                      {bt('bot.console.groupMembersCount', { count: room.members.length })}
                      {' · '}
                      {bt('bot.console.groupAdmin', { name: adminName })}
                    </span>
                    <div className="bt-console-pills">
                      <span className="bt-console-pill">
                        {room.mode === 'everyone' ? bt('bot.room.modeEveryone') : bt('bot.room.modeAdminFirst')}
                      </span>
                      {room.workspace?.trim() && (
                        <span className="bt-console-pill" data-tone="accent">
                          {bt('bot.console.groupWorkspace')}
                        </span>
                      )}
                      {room.archived && <span className="bt-console-pill">{bt('bot.workspace.archived')}</span>}
                    </div>
                  </div>
                </div>
                <div className="bt-console-row-controls">
                  {!room.archived && (
                    <button
                      type="button"
                      className="btn ghost sm"
                      onClick={() => {
                        onSelectConversation('room:' + room.id);
                        onClose();
                      }}
                    >
                      <ExternalLink size={13} />
                      {bt('bot.console.openChat')}
                    </button>
                  )}
                  <button type="button" className="btn ghost sm" disabled={isBusy} onClick={() => onEditRoom(room)}>
                    <PenLine size={13} />
                    {bt('bot.common.edit')}
                  </button>
                  <button
                    type="button"
                    className="btn ghost sm"
                    disabled={isBusy}
                    onClick={() => void toggleArchive(room)}
                  >
                    {room.archived ? <ArchiveRestore size={13} /> : <Archive size={13} />}
                    {room.archived ? bt('bot.console.restore') : bt('bot.console.archive')}
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      )}
    </>
  );
}
