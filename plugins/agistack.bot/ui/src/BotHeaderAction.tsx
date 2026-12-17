import { useEffect, useRef, useState } from 'react';
import { Bot } from 'lucide-react';

import { useI18n } from '@agistack/plugin-ui-sdk';

import type { BotStatus } from '@agistack/bot-contracts/generated/BotStatus';
import type { PluginSlotProps } from '@agistack/plugin-ui-sdk';

export function BotHeaderAction({ sdk, open }: Pick<PluginSlotProps, 'sdk' | 'open'>) {
  const { locale } = useI18n();
  const user = sdk.auth.getPrincipal();
  const http = useRef(sdk.routes);
  http.current = sdk.routes;
  const [status, setStatus] = useState<BotStatus>();

  useEffect(() => {
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    setStatus(undefined);
    async function poll() {
      if (!document.hidden && !document.querySelector('dialog.standalone-view[open]')) {
        try {
          const next = await http.current.fetch<BotStatus>('/status', { signal: controller.signal, cache: 'no-store' });
          if (!controller.signal.aborted) setStatus(next);
        } catch {
          if (!controller.signal.aborted) setStatus(undefined);
        }
      }
      if (!controller.signal.aborted) timer = setTimeout(poll, 5000);
    }
    void poll();
    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [user?.tenant_id, user?.user_id]);

  const pending = status?.pending_approvals ?? 0;
  const unread = status?.unread ?? 0;
  const label = locale === 'zh-CN' ? `Bot · ${unread} 条未读 · ${pending} 项待审批`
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
