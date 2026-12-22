import { useEffect, useMemo, useRef, useState, type JSX, type ReactNode } from 'react';
import {
  ArrowLeft, BarChart3, Bot, CalendarClock, Cpu, LayoutGrid, Users,
} from 'lucide-react';

import type { BotClient } from './client';
import { useBotI18n } from './i18n';
import { ConsoleBatchModelsPanel } from './TeamConsoleOpsPanels';
import { ConsoleBotsPanel, ConsoleGroupsPanel, ConsoleOverviewPanel } from './TeamConsolePanels';
import { ConsoleRoutinesPanel } from './TeamConsoleRoutines';
import { Dialog } from './ui/Controls';
import { UsageView } from './UsageView';
import './TeamConsole.css';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotUsageReport } from '@agistack/bot-contracts/generated/BotUsageReport';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

export type TeamConsoleTab = 'overview' | 'bots' | 'groups' | 'routines' | 'models' | 'usage';

export interface TeamConsoleProps {
  open?: boolean;
  sdk: PluginUiSdk;
  data: BotSnapshot;
  client: BotClient;
  initialTab?: TeamConsoleTab;
  onSelectConversation: (conversationKey: string) => void;
  onEditBot: (bot: BotDefinition) => void;
  onEditRoom: (room: BotRoom) => void;
  onCreateBot: (sectionId?: string) => void;
  onCreateRoom: (sectionId?: string) => void;
  onOpenRoutines?: (conversationKey: string) => boolean | void;
  onClose: () => void;
}

interface NavItem {
  id: TeamConsoleTab;
  label: string;
  icon: ReactNode;
  count?: number;
  dot?: boolean;
}

function isAbortError(err: unknown): boolean {
  return err instanceof DOMException && err.name === 'AbortError';
}

export function TeamConsole({
  open = true,
  sdk,
  data,
  client,
  initialTab = 'overview',
  onSelectConversation,
  onEditBot,
  onEditRoom,
  onCreateBot,
  onCreateRoom,
  onOpenRoutines,
  onClose,
}: TeamConsoleProps): JSX.Element | null {
  const { bt } = useBotI18n();
  const [tab, setTab] = useState<TeamConsoleTab>(initialTab);
  const [mobileView, setMobileView] = useState<'nav' | 'content'>('content');
  const [usage7d, setUsage7d] = useState<BotUsageReport | null>(null);
  const [usageLoading, setUsageLoading] = useState(false);
  const [usageUnavailable, setUsageUnavailable] = useState(false);

  const clientRef = useRef(client);
  clientRef.current = client;

  useEffect(() => {
    if (open) {
      setTab(initialTab);
      setMobileView('content');
    }
  }, [open, initialTab]);

  // Lazy 7-day summary fetch ONLY when console is open on the Overview tab
  useEffect(() => {
    if (!open || tab !== 'overview') return;
    const controller = new AbortController();
    setUsageLoading(true);
    setUsageUnavailable(false);
    void clientRef.current
      .usageReport('7d', controller.signal)
      .then((report) => {
        if (controller.signal.aborted) return;
        setUsage7d(report);
        setUsageLoading(false);
      })
      .catch((err) => {
        if (controller.signal.aborted || isAbortError(err)) return;
        setUsageUnavailable(true);
        setUsageLoading(false);
      });
    return () => {
      controller.abort();
    };
  }, [open, tab]);

  const hasBlockedModels = useMemo(
    () => data.bots.some((b) => !b.archived && !b.disabled && Boolean(b.model_blocked?.trim())),
    [data.bots],
  );
  const hasAttention = hasBlockedModels || (data.inbox?.count ?? 0) > 0;

  const navItems: ReadonlyArray<NavItem> = useMemo(
    () => [
      { id: 'overview', label: bt('bot.console.tabOverview'), icon: <LayoutGrid size={15} />, dot: hasAttention },
      { id: 'bots', label: bt('bot.console.tabBots'), icon: <Bot size={15} />, count: data.bots.length },
      { id: 'groups', label: bt('bot.console.tabGroups'), icon: <Users size={15} />, count: data.rooms.length },
      { id: 'routines', label: bt('bot.console.tabRoutines'), icon: <CalendarClock size={15} /> },
      { id: 'models', label: bt('bot.console.tabModels'), icon: <Cpu size={15} />, dot: hasBlockedModels },
      { id: 'usage', label: bt('bot.console.tabUsage'), icon: <BarChart3 size={15} /> },
    ],
    [bt, data.bots.length, data.rooms.length, hasAttention, hasBlockedModels],
  );

  function selectTab(next: TeamConsoleTab) {
    setTab(next);
    setMobileView('content');
  }

  const activeNav = navItems.find((item) => item.id === tab);

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title={bt('bot.console.title')}
      size="console"
      className="bt-console-dialog"
    >
      <div className="bt-console-layout" data-mobile-view={mobileView}>
        <nav
          className="bt-console-nav"
          role="tablist"
          aria-orientation="vertical"
          aria-label={bt('bot.console.navLabel')}
        >
          {navItems.map((item) => (
            <button
              key={item.id}
              type="button"
              role="tab"
              aria-selected={tab === item.id}
              className="bt-console-tab"
              onClick={() => selectTab(item.id)}
            >
              {item.icon}
              <span className="bt-console-tab-label">{item.label}</span>
              {item.dot && <span className="bt-console-tab-dot" aria-hidden="true" />}
              {item.count != null && <span className="bt-console-tab-count">{item.count}</span>}
            </button>
          ))}
        </nav>

        <section className="bt-console-pane" role="tabpanel" aria-label={activeNav?.label}>
          <div className="bt-console-backbar">
            <button
              type="button"
              className="btn ghost sm"
              onClick={() => setMobileView('nav')}
            >
              <ArrowLeft size={14} />
              {bt('bot.console.backToMenu')}
            </button>
            <strong>{activeNav?.label}</strong>
          </div>

          {tab === 'overview' && (
            <ConsoleOverviewPanel
              data={data}
              usage7d={usage7d}
              usageLoading={usageLoading}
              usageUnavailable={usageUnavailable}
              onEditBot={onEditBot}
              onEditRoom={onEditRoom}
              onCreateBot={() => onCreateBot()}
              onCreateRoom={() => onCreateRoom()}
              onSwitchTab={selectTab}
            />
          )}

          {tab === 'bots' && (
            <ConsoleBotsPanel
              data={data}
              client={client}
              onEditBot={onEditBot}
              onCreateBot={() => onCreateBot()}
            />
          )}

          {tab === 'groups' && (
            <ConsoleGroupsPanel
              data={data}
              client={client}
              onEditRoom={onEditRoom}
              onCreateRoom={() => onCreateRoom()}
              onSelectConversation={onSelectConversation}
              onClose={onClose}
            />
          )}

          {tab === 'routines' && (
            <ConsoleRoutinesPanel
              sdk={sdk}
              data={data}
              client={client}
              onOpenRoutines={onOpenRoutines}
              onSelectConversation={onSelectConversation}
              onClose={onClose}
            />
          )}

          {tab === 'models' && (
            <ConsoleBatchModelsPanel data={data} client={client} />
          )}

          {tab === 'usage' && (
            <UsageView client={client} bots={data.bots} />
          )}
        </section>
      </div>
    </Dialog>
  );
}
