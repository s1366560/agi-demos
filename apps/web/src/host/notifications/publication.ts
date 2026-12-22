import type { PluginNotice } from '@agistack/plugin-ui-sdk';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import { localeRuntime } from '@/i18n/localeRuntime';
import { parsePluginNotice, isNoticeId } from './noticeSchema';
import type { NotificationStore } from './store';

export type Preference = (pluginId: string) => boolean | undefined;

/** The host never hands the plugin the store or permission to choose a source.
 * A scoped channel is retired on revoke, including its history and callbacks. */
export class PublicationPolicy {
  private assembly?: UiAssemblyDto;
  private enabled: Preference = () => false;
  private subscribers = new Set<() => void>();

  configure(assembly: UiAssemblyDto, enabled: Preference) {
    this.assembly = assembly;
    this.enabled = enabled;
    for (const sync of this.subscribers) sync();
  }

  bind(store: NotificationStore, source: string, generation: string | undefined, signal: AbortSignal) {
    let lifetime: AbortController | undefined;
    let channel: ReturnType<NotificationStore['connect']> | undefined;
    const queue = new Map<string,PluginNotice>();
    const active = new Set<string>();
    const acknowledgements = new WeakSet<PluginNotice>();
    const declaration = () => {
      const assembly = this.assembly;
      if (!assembly || !generation || signal.aborted || !assembly.active_plugins.includes(source)
          || assembly.plugin_generations?.[source] !== generation) return;
      const policy = assembly.notification_policies?.[source];
      return policy?.granted === true ? policy : undefined;
    };
    const allowed = (notice: PluginNotice) => {
      const policy = declaration();
      // Recovery is pulled independently from the declared read-only source.
      // A publisher cannot synthesize a pending record by changing its kind.
      return policy?.types.includes('notice') && (notice.kind ?? 'notice') === 'notice'
        && (!notice.reason || policy.reasons.includes(notice.reason))
        && (!notice.action || acknowledgements.has(notice) || (!!notice.action.id && policy.actions.includes(notice.action.id)));
    };
    let previous: string | undefined;
    const sync = () => {
      const policy = declaration();
      const key = policy && JSON.stringify([policy.types, policy.actions, policy.reasons]);
      const enabled = !!policy && this.enabled(source);
      if (key !== previous || !enabled) {
        const old = lifetime;
        lifetime = channel = undefined;
        if (key !== previous || enabled === false) queue.clear();
        previous = key;
        active.clear();
        old?.abort();
      }
      if (enabled && !channel) {
        lifetime = new AbortController();
        channel = store.connect(source, lifetime.signal);
        for (const notice of queue.values()) if (allowed(notice)) {
          active.add(notice.id);
          channel.publishNotice(notice);
        }
        queue.clear();
      }
    };
    if (!signal.aborted) {
      this.subscribers.add(sync);
      signal.addEventListener('abort', () => {
        this.subscribers.delete(sync);
        sync();
      }, {once:true});
      sync();
    }
    const publish = (notice?: PluginNotice) => {
      if (!notice || !allowed(notice)) return;
      const enabled = this.enabled(source);
      if (enabled === undefined && (queue.size < 64 || queue.has(notice.id))) queue.set(notice.id,notice);
      if (enabled && channel && (active.size < 64 || active.has(notice.id))) {
        active.add(notice.id);
        channel.publishNotice(notice);
      }
    };
    const publishNotice = (input: PluginNotice) => publish(parsePluginNotice(input));
    const withdrawNotice = (id: string, reason?: 'resolved' | 'removed') => {
      if (!isNoticeId(id) || !declaration() || (reason !== undefined && reason !== 'resolved' && reason !== 'removed')) return;
      queue.delete(id);
      active.delete(id);
      channel?.withdrawNotice(id, reason);
    };
    const notify = (message: string) => {
      if (!isNoticeId(message) || !declaration()?.types.includes('notice')) return;
      // Legacy text has no resolution protocol. The acknowledgement belongs
      // to the host, and never invokes an arbitrary plugin callback.
      const id = 'legacy';
      const item: PluginNotice = {id, title:message, action:{
        label:localeRuntime.translate('common.dismiss'), run:() => withdrawNotice(id),
      }};
      acknowledgements.add(item);
      publish(item);
    };
    return { publishNotice, withdrawNotice, notify };
  }
}
