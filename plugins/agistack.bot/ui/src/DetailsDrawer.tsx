import type { JSX, ReactNode } from 'react';
import { MessageSquareDashed, Settings, X } from 'lucide-react';

import { BotDetails } from './BotDetails';
import type { BotClient } from './client';
import type { BotSection } from './Editors';
import type { OpenExchange } from './Exchange';
import { GroupDetails } from './GroupDetails';
import { useBotI18n } from './i18n';
import { Inspector, type InspectorMode } from './Inspector';
import type { RequestGroup } from './requests';
import { SideChatPane, type PendingSideQuestion } from './SideChatPane';
import { BotAvatar, RoomAvatar } from './ui/Avatar';
import { EmptyState } from './ui/Controls';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

export type DetailsDrawerMode = 'details' | 'activity' | 'tasks' | 'library' | 'side';

export interface DetailsDrawerProps {
  sdk: PluginUiSdk;
  conversation: string;
  client: BotClient;
  data: BotSnapshot;
  bot?: BotDefinition;
  room?: BotRoom;
  members: BotDefinition[];
  tasks: BotTask[];
  messages: BotEnvelope[];
  groups: RequestGroup[];
  mode: DetailsDrawerMode;
  detail: string;
  onChangeMode: (mode: DetailsDrawerMode) => void;
  onSetDetail: (id: string) => void;
  onOpenEditor: (section?: BotSection) => void;
  onOpenMemoryModal?: () => void;
  onOpenRoutines?: () => void;
  onReply: (task: BotTask) => void;
  onExchange: OpenExchange;
  onJumpToMessage: (task: BotTask) => void;
  onClose: () => void;
  onSelectConversation?: (key: string) => void;
  onShowGoal?: () => void;
  onSetGoal?: () => void;
  settings?: (bot: BotDefinition, area?: 'model' | 'permissions') => void;
  sideChatSlot?: ReactNode;
  pendingSideQuestion?: PendingSideQuestion | null;
  onConsumedPendingSide?: () => void;
}

export function DetailsDrawer({
  sdk,
  conversation,
  client,
  data,
  bot,
  room,
  members,
  tasks,
  messages,
  groups,
  mode,
  detail,
  onChangeMode,
  onSetDetail,
  onOpenEditor,
  onOpenMemoryModal,
  onOpenRoutines,
  onReply,
  onExchange,
  onJumpToMessage,
  onClose,
  onSelectConversation,
  onShowGoal,
  onSetGoal,
  settings,
  sideChatSlot,
  pendingSideQuestion,
  onConsumedPendingSide,
}: DetailsDrawerProps): JSX.Element {
  const { bt } = useBotI18n();
  const activeGroupsCount = groups.filter((group) => group.active).length;

  const tabs: DetailsDrawerMode[] = room
    ? ['details', 'activity', 'tasks']
    : ['details', 'activity', 'tasks', 'library', 'side'];

  const effectiveMode: DetailsDrawerMode = tabs.includes(mode) ? mode : 'details';

  const tabLabels: Record<DetailsDrawerMode, string> = {
    details: bt('bot.details.tabDetails'),
    activity: bt('bot.inspector.tabActivity'),
    tasks: bt('bot.inspector.tabTasks'),
    library: bt('bot.inspector.tabLibrary'),
    side: bt('bot.details.tabSideChat'),
  };

  const hasDetailTask = Boolean(detail && tasks.some((item) => item.task_id === detail));
  const inspectorMode: InspectorMode =
    effectiveMode === 'activity' || effectiveMode === 'tasks' || effectiveMode === 'library'
      ? effectiveMode
      : 'tasks';

  return (
    <>
      <header className="bt-drawer-head">
        <div className="bt-drawer-title">
          {room ? (
            <RoomAvatar members={members} room={room} size={22} max={3} />
          ) : (
            <BotAvatar bot={bot} size={22} showBadge={false} />
          )}
          <strong className="bot-cut">{room?.name ?? bot?.name}</strong>
        </div>
        <button
          type="button"
          className="btn ghost sm"
          onClick={() => onOpenEditor()}
        >
          <Settings size={14} aria-hidden="true" />
          <span>{bt('bot.inspector.manage')}</span>
        </button>
        <button
          type="button"
          className="btn ghost icon-only"
          aria-label={bt('bot.inbox.close')}
          onClick={onClose}
        >
          <X size={16} />
        </button>
      </header>

      <div className="bt-drawer-tabs" role="group" aria-label={bt('bot.details.tabDetails')}>
        {tabs.map((tab) => (
          <button
            key={tab}
            type="button"
            aria-pressed={effectiveMode === tab}
            onClick={() => {
              if (detail) onSetDetail('');
              onChangeMode(tab);
            }}
          >
            <span>{tabLabels[tab]}</span>
            {tab === 'tasks' && activeGroupsCount > 0 && (
              <span className="count-badge">{activeGroupsCount}</span>
            )}
          </button>
        ))}
      </div>

      {hasDetailTask || effectiveMode === 'activity' || effectiveMode === 'tasks' || effectiveMode === 'library' ? (
        <Inspector
          embedded
          sdk={sdk}
          conversation={conversation}
          client={client}
          exchange={onExchange}
          data={data}
          tasks={tasks}
          messages={messages}
          bot={bot}
          room={room}
          members={members}
          mode={inspectorMode}
          change={(next) => onChangeMode(next)}
          control={client.control}
          edit={() => onOpenEditor()}
          close={onClose}
          detail={detail}
          setDetail={onSetDetail}
          reply={onReply}
          settings={settings ?? ((_owner, area) => onOpenEditor(area))}
          groups={groups}
          jumpToMessage={onJumpToMessage}
        />
      ) : effectiveMode === 'side' ? (
        <div className="bot-inspector-content">
          {sideChatSlot !== undefined ? (
            sideChatSlot
          ) : !room && bot ? (
            <SideChatPane
              bot={bot}
              client={client}
              pendingQuestion={pendingSideQuestion}
              onConsumedPending={onConsumedPendingSide}
            />
          ) : (
            <EmptyState
              icon={<MessageSquareDashed size={22} aria-hidden="true" />}
              title={bt('bot.details.sideChatEmptyTitle')}
              description={bt('bot.details.sideChatEmptyDesc')}
            />
          )}
        </div>
      ) : (
        <div className="bot-inspector-content">
          {room ? (
            <GroupDetails
              room={room}
              members={members}
              allBots={data.bots}
              tasks={tasks}
              client={client}
              onOpenEditor={() => onOpenEditor()}
              onOpenMemoryModal={onOpenMemoryModal}
              onSelectConversation={onSelectConversation}
              onShowGoal={onShowGoal}
              onSetGoal={onSetGoal}
            />
          ) : bot ? (
            <BotDetails
              bot={bot}
              tasks={tasks}
              client={client}
              onOpenEditor={onOpenEditor}
              onOpenMemoryModal={onOpenMemoryModal}
              onOpenRoutines={onOpenRoutines}
            />
          ) : null}
        </div>
      )}
    </>
  );
}
