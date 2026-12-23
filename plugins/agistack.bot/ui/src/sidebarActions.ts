import { errorText, inChat, type BotClient } from './client';
import { findFeaturedMainBotId, type SidebarContextAction } from './sidebarModel';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';

const MODAL_DIALOG_SELECTOR = '[role="dialog"],[aria-modal="true"],dialog[open]:not(.standalone-view)';

export function hasActiveModal(target: EventTarget | null): boolean {
  if (target instanceof Element && target.closest(MODAL_DIALOG_SELECTOR)) return true;
  return typeof document !== 'undefined' && Boolean(document.querySelector('[aria-modal="true"],dialog[open]:not(.standalone-view)'));
}

export async function executeSidebarContextAction(params: {
  action: SidebarContextAction;
  data: BotSnapshot | null;
  client: BotClient;
  onEdit: (target: BotDefinition | BotRoom) => void;
}): Promise<void> {
  const { action, data, client, onEdit } = params;
  if (!data) return;
  const isRoom = action.key.startsWith('room:');
  const id = action.key.slice(isRoom ? 5 : 4);
  const targetBot = isRoom ? undefined : data.bots.find((b) => b.id === id);
  const targetRoom = isRoom ? data.rooms.find((r) => r.id === id) : undefined;
  if (!targetBot && !targetRoom) return;

  if (action.kind === 'settings') {
    onEdit(targetRoom ?? targetBot!);
    return;
  }

  try {
    client.setError('');
    if (action.kind === 'pin' || action.kind === 'unpin') {
      const pinned = action.kind === 'pin';
      const maxOrder = Math.max(
        0,
        ...data.bots.map((b) => b.pin_order ?? 0),
        ...data.rooms.map((r) => r.pin_order ?? 0),
      );
      const pin_order = pinned ? maxOrder + 1 : undefined;
      if (targetBot) await client.saveBot({ ...targetBot, pinned, pin_order });
      else if (targetRoom) await client.saveRoom({ ...targetRoom, pinned, pin_order });
    } else if (action.kind === 'reorder_pin') {
      const scopeSection = (targetBot?.section_id ?? targetRoom?.section_id) || '';
      const featuredMainId = findFeaturedMainBotId(data.bots);
      const latestAtByKey = new Map<string, number>();
      for (const m of data.messages) {
        if (!inChat(m)) continue;
        const prev = latestAtByKey.get(m.conversation_id) ?? 0;
        if (m.created_at > prev) latestAtByKey.set(m.conversation_id, m.created_at);
      }
      for (const t of data.tasks) {
        if (t.control) continue;
        const prev = latestAtByKey.get(t.conversation_id) ?? 0;
        if (t.updated_at > prev) latestAtByKey.set(t.conversation_id, t.updated_at);
      }
      const pinnedBots = data.bots.filter(
        (b) => !b.archived && b.pinned && (b.section_id || '') === scopeSection && b.id !== featuredMainId,
      );
      const pinnedRooms = data.rooms.filter(
        (r) => !r.archived && r.pinned && (r.section_id || '') === scopeSection,
      );
      const combined = [
        ...pinnedBots.map((b) => ({
          key: 'bot:' + b.id,
          order: b.pin_order ?? Number.MAX_SAFE_INTEGER,
          latestAt: latestAtByKey.get('bot:' + b.id) ?? 0,
          bot: b,
          room: undefined as BotRoom | undefined,
        })),
        ...pinnedRooms.map((r) => ({
          key: 'room:' + r.id,
          order: r.pin_order ?? Number.MAX_SAFE_INTEGER,
          latestAt: latestAtByKey.get('room:' + r.id) ?? 0,
          bot: undefined as BotDefinition | undefined,
          room: r,
        })),
      ].sort((a, b) => a.order - b.order || b.latestAt - a.latestAt);
      const fromIdx = combined.findIndex((item) => item.key === action.key);
      const toIdx = combined.findIndex((item) => item.key === action.targetKey);
      if (fromIdx >= 0 && toIdx >= 0 && fromIdx !== toIdx) {
        const [moved] = combined.splice(fromIdx, 1);
        combined.splice(toIdx, 0, moved);
        for (let i = 0; i < combined.length; i += 1) {
          const nextOrder = i + 1;
          const entryItem = combined[i];
          if (entryItem.order === nextOrder) continue;
          if (entryItem.bot) await client.saveBot({ ...entryItem.bot, pin_order: nextOrder });
          else if (entryItem.room) await client.saveRoom({ ...entryItem.room, pin_order: nextOrder });
        }
      }
    } else if (action.kind === 'move_section') {
      const section_id = action.sectionId || undefined;
      if (targetBot) await client.saveBot({ ...targetBot, section_id });
      else if (targetRoom) await client.saveRoom({ ...targetRoom, section_id });
    } else if (action.kind === 'rename') {
      const nextName = action.name.trim();
      if (!nextName) return;
      if (targetBot) await client.saveBot({ ...targetBot, name: nextName });
      else if (targetRoom) await client.saveRoom({ ...targetRoom, name: nextName });
    } else if ((action.kind === 'mute' || action.kind === 'unmute') && targetBot) {
      await client.saveBot({ ...targetBot, muted: action.kind === 'mute' });
    }
  } catch (e) {
    client.setError(errorText(e, client.getLocale()));
  }
}
