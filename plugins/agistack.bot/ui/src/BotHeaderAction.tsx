import { useEffect, useState } from 'react';
import { Bot } from 'lucide-react';

import { useI18n } from '@agistack/plugin-ui-sdk';

import { botNotices } from './botNotices';
import { statusOf } from './client';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotStatus } from '@agistack/bot-contracts/generated/BotStatus';
import type { PluginSlotProps } from '@agistack/plugin-ui-sdk';

export function BotHeaderAction({ sdk, open }: Pick<PluginSlotProps, 'sdk' | 'open'>) {
  const { locale } = useI18n();
  const notices = botNotices(sdk);
  const http = sdk.routes;
  const [last, setLast] = useState<{ owner: typeof notices; status: BotStatus }>();
  const status = last?.owner === notices ? last.status : undefined;

  useEffect(() => {
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    async function poll() {
      const observing = notices.observer();
      const current = () => !controller.signal.aborted && observing() && !document.hidden;
      if (current() && !document.querySelector('dialog.standalone-view[open]')) {
        try {
          const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
          const next = await http.fetch<BotStatus>('/status', { signal, cache:'no-store' });
          if (current()) {
            setLast({owner:notices, status:next});
            // No read receipts, writes or transcript caching in this observer.
            // Reconcile only changed revisions or an interrupted projection.
            if (notices.needsSnapshot(next.revision)) {
              const data = await http.fetch<BotSnapshot>('/snapshot', {signal, cache:'no-store'});
              if (current()) notices.snapshot(data);
            }
            if (current()) notices.sync(false);
          }
        } catch (error) {
          if (current()) {
            const denied = [401,403].includes(statusOf(error));
            if (denied) setLast(undefined);
            notices.sync(true,denied);
          }
        }
      }
      if (!controller.signal.aborted) timer = setTimeout(poll, 5000);
    }
    void poll();
    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [http, notices]);

  const pending = status?.pending_approvals ?? 0;
  const unread = status?.unread ?? 0;
  const label = !status ? (locale === 'zh-CN' ? 'Bot · 状态待同步' : 'Bot · Status pending') : locale === 'zh-CN' ? `Bot · ${unread} 条未读 · ${pending} 项待审批`
    : `Bot · ${unread} unread · ${pending} pending approvals`;
  return (
    <button type="button" className="btn ghost sm" data-testid="open-bot-workspace"
      aria-label={label} title={label} onClick={open} disabled={!open}>
      <Bot size={16} />
      <span>Bot</span>
      {pending > 0 && <span className="pill warn">{pending}</span>}
      {unread > 0 && <span className="status-dot ok" />}
    </button>
  );
}
