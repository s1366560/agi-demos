import { inChat, isActive, nameFor } from './client';
import { groupRequests } from './requests';
import type { BotTranslate } from './i18n';
import type { AvatarState } from './ui/Avatar';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSection } from '@agistack/bot-contracts/generated/BotSection';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

export type SidebarMode = 'wide' | 'rail' | 'collapsed';

export type SidebarContextAction =
  | { kind: 'pin' | 'unpin' | 'mute' | 'unmute' | 'settings'; key: string }
  | { kind: 'move_section'; key: string; sectionId: string }
  | { kind: 'rename'; key: string; name: string }
  | { kind: 'reorder_pin'; key: string; targetKey: string };

export const SIDEBAR_MIN_WIDTH = 264;
export const SIDEBAR_MAX_WIDTH = 420;
export const SIDEBAR_DEFAULT_WIDTH = 280;
export const SIDEBAR_SNAP_THRESHOLD = 176;
export const SIDEBAR_COLLAPSE_THRESHOLD = 44;
export const SIDEBAR_RAIL_WIDTH = 88;

export function findFeaturedMainBotId(bots: BotDefinition[]): string | undefined {
  const candidates = bots
    .filter((b) => !b.archived && Boolean(b.is_main))
    .sort(
      (a, b) =>
        (a.pin_order ?? Number.MAX_SAFE_INTEGER) - (b.pin_order ?? Number.MAX_SAFE_INTEGER) ||
        a.id.localeCompare(b.id),
    );
  return candidates[0]?.id;
}

const WIDTH_KEY = 'agistack.bot.sidebar.width';
const MODE_KEY = 'agistack.bot.sidebar.mode';

export function clampSidebarWidth(raw: number): number {
  if (!Number.isFinite(raw)) return SIDEBAR_DEFAULT_WIDTH;
  return Math.min(SIDEBAR_MAX_WIDTH, Math.max(SIDEBAR_MIN_WIDTH, Math.round(raw)));
}

export function readStoredSidebarState(narrow: boolean): { width: number; mode: SidebarMode } {
  const fallbackMode: SidebarMode = narrow ? 'rail' : 'wide';
  try {
    if (typeof window === 'undefined' || !window.localStorage) {
      return { width: SIDEBAR_DEFAULT_WIDTH, mode: fallbackMode };
    }
    const rawW = Number(window.localStorage.getItem(WIDTH_KEY));
    const width = Number.isFinite(rawW) && rawW >= SIDEBAR_MIN_WIDTH
      ? clampSidebarWidth(rawW)
      : SIDEBAR_DEFAULT_WIDTH;
    const rawM = window.localStorage.getItem(MODE_KEY);
    const mode: SidebarMode =
      rawM === 'wide' || rawM === 'rail' || rawM === 'collapsed'
        ? (narrow && rawM === 'wide' ? 'rail' : rawM)
        : fallbackMode;
    return { width, mode };
  } catch {
    return { width: SIDEBAR_DEFAULT_WIDTH, mode: fallbackMode };
  }
}

export function writeStoredSidebarState(width: number, mode: SidebarMode): void {
  try {
    if (typeof window === 'undefined' || !window.localStorage) return;
    if (width >= SIDEBAR_MIN_WIDTH) {
      window.localStorage.setItem(WIDTH_KEY, String(clampSidebarWidth(width)));
    }
    window.localStorage.setItem(MODE_KEY, mode);
  } catch {
    // Ignore storage quota or private browsing errors.
  }
}

export interface SidebarItem {
  key: string;
  kind: 'bot' | 'room';
  id: string;
  name: string;
  bot?: BotDefinition;
  room?: BotRoom;
  members: BotDefinition[];
  sectionId?: string;
  pinned: boolean;
  pinOrder: number;
  muted: boolean;
  isMain: boolean;
  latestAt: number;
  unread: number;
  status: AvatarState;
  subtitle: string;
  subtitleTone: 'live' | 'wait' | 'fail' | 'plain';
}

export interface ClusterBadge {
  kind: 'waiting' | 'working' | 'unread';
  count: number;
}

export interface SidebarSectionGroup {
  section: BotSection;
  items: SidebarItem[];
  clusterMembers: BotDefinition[];
  clusterBadge: ClusterBadge | null;
}

export interface SidebarModel {
  sections: BotSection[];
  featuredMain?: SidebarItem;
  ungrouped: SidebarItem[];
  sectionGroups: SidebarSectionGroup[];
  allItems: SidebarItem[];
  inboxCount: number;
  consoleAttention: boolean;
  hasActiveBots: boolean;
}

function sortItems(items: SidebarItem[]): SidebarItem[] {
  return [...items].sort((a, b) => {
    if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
    if (a.pinned && b.pinned && a.pinOrder !== b.pinOrder) {
      return a.pinOrder - b.pinOrder;
    }
    if (a.latestAt !== b.latestAt) return b.latestAt - a.latestAt;
    return 0;
  });
}

function summarizeWorking(task: BotTask, bots: BotDefinition[], bt: BotTranslate): string {
  if (task.activity === 'tool' && task.blocked_tool) {
    return bt('bot.sidebar.runningTool', { tool: task.blocked_tool });
  }
  const progress = task.progress?.trim();
  if (progress) return progress;
  if (task.activity === 'peer') {
    return bt('bot.sidebar.waitingOnPeer', { who: nameFor(task.target, bots) });
  }
  return bt('bot.sidebar.thinking');
}

function summarizeWaiting(task: BotTask, bt: BotTranslate): string {
  if (task.state === 'waiting_approval') return bt('bot.state.waiting_approval');
  if (task.state === 'waiting_input') return bt('bot.sidebar.waitingForAnswer');
  return bt('bot.state.unknown');
}

function cleanSnippet(text: string): string {
  return text.replace(/\s+/g, ' ').trim();
}

export function formatShortTime(tsMs: number, nowLabel: string, nowMs = Date.now()): string {
  if (!tsMs || tsMs < 1e11) return '';
  const diffSec = Math.max(0, Math.floor((nowMs - tsMs) / 1000));
  if (diffSec < 60) return nowLabel;
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h`;
  if (diffSec < 86400 * 7) return `${Math.floor(diffSec / 86400)}d`;
  return new Date(tsMs).toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
}

export function buildSidebarModel(data: BotSnapshot | null, bt: BotTranslate): SidebarModel {
  if (!data) {
    return {
      sections: [],
      featuredMain: undefined,
      ungrouped: [],
      sectionGroups: [],
      allItems: [],
      inboxCount: 0,
      consoleAttention: false,
      hasActiveBots: false,
    };
  }

  const activeBots = data.bots.filter((b) => !b.archived);
  const activeRooms = data.rooms.filter((r) => !r.archived);
  const sections = [...(data.sections ?? [])].sort(
    (a, b) => a.order - b.order || a.id.localeCompare(b.id),
  );
  const sectionIds = new Set(sections.map((s) => s.id));
  const unreadMap = data.unread_by_conversation ?? {};

  const allGroups = groupRequests(data.tasks);
  const tasksByConv = new Map<string, BotTask[]>();
  const failedAttentionConvs = new Set<string>();
  for (const g of allGroups) {
    if (g.attention && g.primary.state === 'failed') {
      failedAttentionConvs.add(g.root.conversation_id);
    }
  }
  for (const t of data.tasks) {
    if (t.control) continue;
    const list = tasksByConv.get(t.conversation_id);
    if (list) list.push(t);
    else tasksByConv.set(t.conversation_id, [t]);
  }

  const lastMsgByConv = new Map<string, { text: string; at: number }>();
  for (const m of data.messages) {
    if (!inChat(m)) continue;
    const text = cleanSnippet(m.payload?.text ?? '');
    const prev = lastMsgByConv.get(m.conversation_id);
    if (!prev || m.created_at >= prev.at) {
      lastMsgByConv.set(m.conversation_id, { text, at: m.created_at });
    }
  }

  const toItem = (
    key: string,
    kind: 'bot' | 'room',
    id: string,
    name: string,
    bot: BotDefinition | undefined,
    room: BotRoom | undefined,
    members: BotDefinition[],
    rawSectionId: string | undefined,
    pinned: boolean,
    pinOrder: number,
    muted: boolean,
    isMain: boolean,
  ): SidebarItem => {
    const convTasks = tasksByConv.get(key) ?? [];
    const activeTasks = convTasks.filter(isActive);
    const waitingTask = activeTasks.find((t) =>
      t.state === 'waiting_approval' || t.state === 'waiting_input' || t.state === 'unknown',
    );
    const workingTask = activeTasks.find((t) =>
      t.state !== 'waiting_approval' && t.state !== 'waiting_input' && t.state !== 'unknown',
    );
    const hasFailed = failedAttentionConvs.has(key);

    let status: AvatarState = 'idle';
    let subtitle = '';
    let subtitleTone: SidebarItem['subtitleTone'] = 'plain';

    if (waitingTask) {
      status = 'waiting';
      subtitle = summarizeWaiting(waitingTask, bt);
      subtitleTone = 'wait';
    } else if (workingTask) {
      status = 'working';
      subtitle = summarizeWorking(workingTask, activeBots, bt);
      subtitleTone = 'live';
    } else if (hasFailed) {
      status = 'failed';
      subtitle = bt('bot.failure.taskIncomplete');
      subtitleTone = 'fail';
    } else {
      const last = lastMsgByConv.get(key);
      if (last?.text) {
        subtitle = last.text;
      } else if (bot) {
        subtitle = bot.role || bot.description || '';
      } else if (room) {
        subtitle = bt(
          members.length === 1 ? 'bot.workspace.groupMembersSingle' : 'bot.workspace.groupMembersPlural',
          { count: members.length },
        );
      }
    }

    let latestAt = lastMsgByConv.get(key)?.at ?? 0;
    for (const t of convTasks) {
      if (t.updated_at > latestAt) latestAt = t.updated_at;
    }

    return {
      key,
      kind,
      id,
      name,
      bot,
      room,
      members,
      sectionId: rawSectionId && sectionIds.has(rawSectionId) ? rawSectionId : undefined,
      pinned,
      pinOrder,
      muted,
      isMain,
      latestAt,
      unread: unreadMap[key] ?? 0,
      status,
      subtitle,
      subtitleTone,
    };
  };

  const botItems: SidebarItem[] = activeBots.map((b) =>
    toItem(
      'bot:' + b.id,
      'bot',
      b.id,
      b.name,
      b,
      undefined,
      [b],
      b.section_id,
      Boolean(b.pinned),
      b.pin_order ?? Number.MAX_SAFE_INTEGER,
      Boolean(b.muted),
      Boolean(b.is_main),
    ),
  );

  const roomItems: SidebarItem[] = activeRooms.map((r) => {
    const members = activeBots.filter((b) => !b.disabled && r.members.includes(b.id));
    return toItem(
      'room:' + r.id,
      'room',
      r.id,
      r.name,
      undefined,
      r,
      members,
      r.section_id,
      Boolean(r.pinned),
      r.pin_order ?? Number.MAX_SAFE_INTEGER,
      false,
      false,
    );
  });

  const allItems = [...botItems, ...roomItems];

  const featuredMainId = findFeaturedMainBotId(activeBots);
  const featuredMain = featuredMainId
    ? botItems.find((item) => item.id === featuredMainId)
    : undefined;

  const nonFeatured = featuredMain
    ? allItems.filter((item) => item.key !== featuredMain.key)
    : allItems;

  const ungrouped = sortItems(nonFeatured.filter((item) => !item.sectionId));

  const sectionGroups: SidebarSectionGroup[] = sections.map((section) => {
    const items = sortItems(nonFeatured.filter((item) => item.sectionId === section.id));
    const seen = new Set<string>();
    const clusterMembers: BotDefinition[] = [];
    for (const item of items) {
      for (const m of item.members) {
        if (!seen.has(m.id)) {
          seen.add(m.id);
          clusterMembers.push(m);
        }
      }
    }
    const waitingCount = items.filter((i) => i.status === 'waiting').length;
    const workingCount = items.filter((i) => i.status === 'working').length;
    const unreadSum = items.reduce((acc, i) => acc + i.unread, 0);

    let clusterBadge: ClusterBadge | null = null;
    if (waitingCount > 0) clusterBadge = { kind: 'waiting', count: waitingCount };
    else if (workingCount > 0) clusterBadge = { kind: 'working', count: workingCount };
    else if (unreadSum > 0) clusterBadge = { kind: 'unread', count: unreadSum };

    return { section, items, clusterMembers, clusterBadge };
  });

  const inboxCount = data.inbox ? data.inbox.count : allGroups.filter((g) => g.attention).length;
  const consoleAttention =
    Boolean(data.inbox?.fix_count) || activeBots.some((b) => Boolean(b.model_blocked));
  const hasActiveBots = activeBots.some((b) => !b.disabled);

  return {
    sections,
    featuredMain,
    ungrouped,
    sectionGroups,
    allItems,
    inboxCount,
    consoleAttention,
    hasActiveBots,
  };
}
