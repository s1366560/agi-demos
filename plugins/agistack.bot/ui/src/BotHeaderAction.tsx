import { useEffect, useState } from 'react';
import { Bot } from 'lucide-react';

import { useBotI18n } from './i18n';

import { botNotices } from './botNotices';
import { statusOf } from './client';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotStatus } from '@agistack/bot-contracts/generated/BotStatus';
import type { PluginSlotProps } from '@agistack/plugin-ui-sdk';

export function useStatus(sdk:PluginSlotProps['sdk'],enabled:boolean) {
  const notices = botNotices(sdk);
  const http = sdk.routes;
  const [last, setLast] = useState<{ owner: typeof notices; status: BotStatus }>();
  const status = last?.owner === notices ? last.status : undefined;

  useEffect(() => {
    if (!enabled) return;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    async function poll() {
      const observing = notices.observer();
      const current = () => !controller.signal.aborted && observing() && !document.hidden;
      if (current() && !document.querySelector('dialog.standalone-view[open]')) {
        try {
          const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
          const next = await http.fetch<BotStatus>('/status', { signal, cache: 'no-store' });
          if (current()) {
            setLast({ owner: notices, status: next });
            // No read receipts, writes or transcript caching in this observer.
            // Reconcile only changed revisions or an interrupted projection.
            if (notices.needsSnapshot(next.revision)) {
              const data = await http.fetch<BotSnapshot>('/snapshot', { signal, cache: 'no-store' });
              if (current()) notices.snapshot(data);
            }
            if (current()) notices.sync(false);
          }
        } catch (error) {
          if (current()) {
            const denied = [401, 403].includes(statusOf(error));
            if (denied) setLast(undefined);
            notices.sync(true, denied);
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
  }, [http, notices, enabled]);
  return status;
}

export function BotHeaderAction({ sdk, open, indicator }: Pick<PluginSlotProps, 'sdk' | 'open'> & {
  indicator?:{unread:number;pending:number}|null;
}) {
  const { bt } = useBotI18n();
  const local = useStatus(sdk,indicator === undefined);
  const status = indicator === undefined ? local :
    indicator && {unread:indicator.unread,pending_approvals:indicator.pending};

  const pending = status?.pending_approvals ?? 0;
  const unread = status?.unread ?? 0;
  const label = !status
    ? bt('bot.header.pending')
    : bt('bot.header.label', { unread, pending });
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
