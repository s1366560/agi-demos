import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import { lookupBotMessage, type BotMessageKey } from './i18n';

const viewId = 'agistack.bot:workspace';
const summaryKeys = {
  sync: 'bot.notice.sync',
  control: 'bot.notice.control',
  delivery: 'bot.notice.delivery',
  unknown: 'bot.notice.unknown',
  failed: 'bot.notice.failed',
} as const satisfies Record<string, BotMessageKey>;
export interface BotTarget {
  kind: keyof typeof summaryKeys;
  conversation?: string;
  taskId?: string;
  time?: number;
}
interface Entry extends BotTarget {
  id: string;
  inline?: boolean;
  locale?: string;
}

function identity(sdk: PluginUiSdk) {
  const user = sdk.auth?.getPrincipal();
  return JSON.stringify([sdk.pluginId,user?.tenant_id,user?.project_id,user?.user_id]);
}

// The observer and workspace share one SDK activation. Only local callbacks
// retain targets. The shell receives no task IDs, text, paths or server errors.
const sessions = new WeakMap<PluginUiSdk['routes'], BotNotices>();

export function botNotices(sdk: PluginUiSdk) {
  const current = sessions.get(sdk.routes);
  if (current?.valid()) return current;
  const next = new BotNotices(sdk);
  sessions.set(sdk.routes, next);
  return next;
}

class BotNotices {
  private readonly owner: string;
  private serial = 0;
  private entries = new Map<string,Entry>();
  private receive?: (target: BotTarget) => void;
  private pending?: Entry;
  private conversation = '';
  private failures = new Set<string>();
  private controlIds = new Set<string>();
  private deliveries = new Map<string,Set<string>>();
  private workspaceGeneration = 0;
  private revision?: number;
  private retired = false;

  constructor(private readonly sdk: PluginUiSdk) {
    this.owner = identity(sdk);
  }

  valid() {
    if (this.retired) return false;
    if (identity(this.sdk) === this.owner) return true;
    this.clear();
    this.retired = true;
    return false;
  }

  private clear(keepSync = false) {
    for (const key of this.entries.keys()) {
      if (key !== 'sync' || !keepSync) this.remove(key,'removed');
    }
    this.controlIds.clear();
    this.deliveries.clear();
    this.failures.clear();
    this.pending = undefined;
    this.revision = undefined;
  }

  private remove(key: string, reason: 'resolved' | 'removed' = 'resolved') {
    const entry = this.entries.get(key);
    if (!entry) return;
    if (entry === this.pending) this.pending = undefined;
    this.entries.delete(key);
    this.sdk.ui?.withdrawNotice?.(entry.id,reason);
  }

  private show(key: string, target: BotTarget) {
    if (!this.valid() || !this.sdk.ui?.publishNotice) return;
    const previous = this.entries.get(key);
    const entry = previous?.kind === target.kind ? previous :
      {...target,id:previous?.id ?? 'bot-' + ++this.serial};
    const inline = !!this.receive && (!entry.conversation || entry.conversation === this.conversation);
    const locale = this.sdk.scope.getSnapshot().locale;
    if (entry.inline === inline && entry.locale === locale) return;
    entry.inline = inline;
    entry.locale = locale;
    this.entries.set(key, entry);
    const task = !!entry.taskId;
    this.sdk.ui.publishNotice({
      id:entry.id, viewId, inline, title:lookupBotMessage(locale, summaryKeys[entry.kind]),
      context:entry.time ? new Date(entry.time).toLocaleString(locale) : undefined,
      action:{ id: 'open_record',
        label:lookupBotMessage(locale, task ? 'bot.notice.viewTask' : 'bot.notice.openBot'),
        run:() => {
          if (!this.valid() || this.entries.get(key) !== entry) return;
          if (this.receive) this.receive(entry);
          else {
            this.pending = entry;
            this.sdk.ui.navigate(viewId);
          }
        },
      },
    });
  }

  mount(receive: (target: BotTarget) => void) {
    this.workspaceGeneration++;
    this.receive = receive;
    if (this.pending && this.valid()) receive(this.pending);
    this.pending = undefined;
    this.visible('');
    return () => {
      if (receive !== this.receive) return;
      this.receive = undefined;
      this.visible('');
    };
  }

  visible(conversation: string) {
    this.conversation = conversation;
    for (const [key,entry] of this.entries) this.show(key,entry);
  }

  observer() {
    const generation = this.workspaceGeneration;
    return () => !this.receive && generation === this.workspaceGeneration && this.valid();
  }

  needsSnapshot(revision: number) {
    // A signed header can load before its page graph. Only the leased SDK
    // may project the workspace, including from this background observer.
    return this.sdk.execution && this.sdk.ui?.publishNotice && (this.revision !== revision || this.entries.has('sync'));
  }

  sync(failed: boolean, denied = false) {
    if (!this.valid()) return;
    if (denied) this.clear(true);
    if (failed) this.show('sync',{kind:'sync'});
    else this.remove('sync');
  }

  delivery(conversation: string, id: string, pending: boolean, discarded = false) {
    if (!pending && !this.deliveries.has(conversation)) return;
    if (!this.valid() || !this.sdk.ui?.publishNotice) return;
    const key = JSON.stringify(['delivery',conversation]);
    const ids = this.deliveries.get(conversation) ?? new Set<string>();
    if (pending) {
      ids.add(id);
      this.deliveries.set(conversation,ids);
      this.show(key,{kind:'delivery',conversation});
    } else if (ids.delete(id) && !ids.size) {
      this.deliveries.delete(conversation);
      this.remove(key, discarded ? 'removed' : 'resolved');
    }
  }

  control(id: string, pending: boolean) {
    if (!this.valid()) return;
    if (pending) this.controlIds.add(id);
    else this.controlIds.delete(id);
    if (this.controlIds.size) this.show('control',{kind:'control'});
    else this.remove('control');
  }

  snapshot(data: BotSnapshot) {
    if (!this.valid() || data.has_more || !this.sdk.ui?.publishNotice) return;
    const muted = new Set(data.bots.filter(bot => bot.muted).map(bot => bot.id));
    const available = new Set([
      ...data.bots.filter(b => !b.archived).map(b => 'bot:' + b.id),
      ...data.rooms.filter(r => !r.archived).map(r => 'room:' + r.id),
    ]);
    const failures = new Set<string>();
    const current = new Set<string>();
    for (const task of data.tasks) {
      const {conversation_id:conversation,task_id:taskId,state} = task;
      const key = JSON.stringify(['task',conversation,taskId]);
      if (state === 'failed') failures.add(key);
      if (muted.has(task.bot_id) || task.control || task.tracking_stopped || task.successor_id || !available.has(conversation)) continue;
      if (state === 'failed') {
        // Old closed tasks stay in history. Only raise newly observed failures.
        if (this.revision == null || (this.failures.has(key) && !this.entries.has(key))) continue;
      } else if (state !== 'unknown') continue;
      current.add(key);
      this.show(key,{kind:state,conversation,taskId,time:task.created_at});
    }
    for (const [key,item] of this.entries) {
      if (item.conversation && !available.has(item.conversation)) {
        this.deliveries.delete(item.conversation);
        this.remove(key,'removed');
      } else if (item.taskId && !current.has(key)) this.remove(key);
    }
    this.revision = data.revision;
    this.failures = failures;
    for (const event of data.messages) {
      if (event.from === 'user') this.delivery(event.conversation_id,event.message_id,false);
    }
  }

  viewed(conversation: string, taskId: string) {
    const key = JSON.stringify(['task',conversation,taskId]);
    if (this.entries.get(key)?.kind === 'failed') this.remove(key);
  }
}
