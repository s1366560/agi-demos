import { inChat } from './client';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotInboxItem } from '@agistack/bot-contracts/generated/BotInboxItem';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';

export interface InboxSourceChip {
  key: string;
  name: string;
  bot?: BotDefinition;
  room?: BotRoom;
  members: BotDefinition[];
  count: number;
}

export interface InboxUnreadRow {
  key: string;
  name: string;
  bot?: BotDefinition;
  room?: BotRoom;
  members: BotDefinition[];
  unread: number;
  preview: string;
  latestAt: number;
  muted: boolean;
}

export function deriveFallbackInboxItems(data: BotSnapshot): BotInboxItem[] {
  const items: BotInboxItem[] = [];
  for (const t of data.tasks) {
    if (t.control || t.tracking_stopped) continue;
    const roomId = t.conversation_id.startsWith('room:') ? t.conversation_id.slice(5) : undefined;
    const actor = data.bots.find((b) => b.id === t.bot_id)?.name || t.bot_id;
    const ts = Math.max(t.updated_at, t.created_at);
    if (t.state === 'waiting_approval') {
      const refId = t.approval_id || t.task_id;
      items.push({
        id: `approval:${refId}`,
        group: 'decide',
        kind: 'approval',
        ref_id: refId,
        conversation_id: t.conversation_id,
        bot_id: t.bot_id,
        room_id: roomId,
        task_id: t.task_id,
        title: `${actor} needs approval`,
        summary: t.approval_text || t.objective,
        created_at: ts,
      });
    } else if (t.state === 'waiting_input') {
      const kind = t.workspace_choices?.length
        ? 'workspace_choice'
        : t.blocked_tool
          ? 'policy_block'
          : 'question';
      items.push({
        id: `${kind}:${t.task_id}`,
        group: 'decide',
        kind,
        ref_id: t.task_id,
        conversation_id: t.conversation_id,
        bot_id: t.bot_id,
        room_id: roomId,
        task_id: t.task_id,
        title: t.objective,
        summary: t.objective,
        created_at: ts,
      });
    } else if (t.state === 'unknown') {
      items.push({
        id: `unknown:${t.task_id}`,
        group: 'fix',
        kind: 'unknown',
        ref_id: t.task_id,
        conversation_id: t.conversation_id,
        bot_id: t.bot_id,
        room_id: roomId,
        task_id: t.task_id,
        title: `${actor} outcome needs review`,
        summary: t.objective,
        created_at: ts,
      });
    } else if (
      t.state === 'failed' &&
      !t.successor_id &&
      !t.parent_task_id &&
      (data.activity_reads?.[t.task_id] == null ||
        (t.revision != null && data.activity_reads[t.task_id] < t.revision))
    ) {
      items.push({
        id: `failed:${t.task_id}`,
        group: 'fix',
        kind: 'failed',
        ref_id: t.task_id,
        conversation_id: t.conversation_id,
        bot_id: t.bot_id,
        room_id: roomId,
        task_id: t.task_id,
        title: `${actor} failed`,
        summary: t.failure?.code ?? '',
        created_at: ts,
      });
    }
  }
  for (const r of data.rooms) {
    if (r.archived) continue;
    if (r.goal && r.goal.status === 'active' && r.goal.waiting_user) {
      items.push({
        id: `goal_waiting:${r.goal.id}`,
        group: 'decide',
        kind: 'goal_waiting',
        ref_id: r.goal.id,
        conversation_id: 'room:' + r.id,
        bot_id: r.host_id,
        room_id: r.id,
        title: r.goal.title,
        summary: r.goal.objective,
        created_at: Math.max(r.goal.updated_at, r.goal.created_at),
      });
    }
    if (r.idle_paused) {
      items.push({
        id: `room_paused:${r.id}`,
        group: 'fix',
        kind: 'room_paused',
        ref_id: r.id,
        conversation_id: 'room:' + r.id,
        bot_id: r.host_id,
        room_id: r.id,
        title: `${r.name} paused`,
        summary: r.idle_pause_reason ?? '',
        created_at: 0,
      });
    }
  }
  for (const b of data.bots) {
    if (b.archived || b.disabled || !b.model_blocked?.trim()) continue;
    items.push({
      id: `missing_model:${b.id}`,
      group: 'fix',
      kind: 'missing_model',
      ref_id: b.id,
      conversation_id: 'bot:' + b.id,
      bot_id: b.id,
      title: `${b.name} model unavailable`,
      summary: b.model_blocked,
      created_at: 0,
    });
  }
  return items;
}

export function buildSourceChips(
  items: ReadonlyArray<BotInboxItem>,
  bots: ReadonlyArray<BotDefinition>,
  rooms: ReadonlyArray<BotRoom>,
): InboxSourceChip[] {
  const map = new Map<string, InboxSourceChip>();
  for (const item of items) {
    const existing = map.get(item.conversation_id);
    if (existing) {
      existing.count += 1;
      continue;
    }
    const isRoom = item.conversation_id.startsWith('room:');
    const room = isRoom ? rooms.find((r) => 'room:' + r.id === item.conversation_id) : undefined;
    const bot = !isRoom ? bots.find((b) => 'bot:' + b.id === item.conversation_id) : undefined;
    const members = room
      ? bots.filter((b) => !b.archived && !b.disabled && room.members.includes(b.id))
      : [];
    map.set(item.conversation_id, {
      key: item.conversation_id,
      name: room?.name ?? bot?.name ?? item.conversation_id,
      bot,
      room,
      members,
      count: 1,
    });
  }
  return [...map.values()];
}

export function buildUnreadRows(data: BotSnapshot): InboxUnreadRow[] {
  const unreadMap = data.unread_by_conversation ?? {};
  const lastMsgByConv = new Map<string, { text: string; at: number }>();
  for (const m of data.messages) {
    if (!inChat(m)) continue;
    const text = (m.payload?.text ?? '').replace(/\s+/g, ' ').trim();
    const prev = lastMsgByConv.get(m.conversation_id);
    if (!prev || m.created_at >= prev.at) {
      lastMsgByConv.set(m.conversation_id, { text, at: m.created_at });
    }
  }

  const rows: InboxUnreadRow[] = [];
  for (const bot of data.bots) {
    if (bot.archived) continue;
    const key = 'bot:' + bot.id;
    const count = unreadMap[key] ?? 0;
    if (count <= 0) continue;
    const last = lastMsgByConv.get(key);
    rows.push({
      key,
      name: bot.name,
      bot,
      members: [bot],
      unread: count,
      preview: last?.text || bot.role || bot.description || '',
      latestAt: last?.at ?? 0,
      muted: Boolean(bot.muted),
    });
  }
  for (const room of data.rooms) {
    if (room.archived) continue;
    const key = 'room:' + room.id;
    const count = unreadMap[key] ?? 0;
    if (count <= 0) continue;
    const members = data.bots.filter(
      (b) => !b.archived && !b.disabled && room.members.includes(b.id),
    );
    const last = lastMsgByConv.get(key);
    rows.push({
      key,
      name: room.name,
      room,
      members,
      unread: count,
      preview: last?.text || room.notice || '',
      latestAt: last?.at ?? 0,
      muted: false,
    });
  }
  return rows.sort(
    (a, b) => b.latestAt - a.latestAt || b.unread - a.unread || a.name.localeCompare(b.name),
  );
}
