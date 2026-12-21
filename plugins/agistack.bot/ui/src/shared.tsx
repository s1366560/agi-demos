import { useEffect, useRef } from 'react';
import { Bot, Users, X } from 'lucide-react';

import { useI18n } from '@agistack/plugin-ui-sdk';
import { lookupBotMessage, stateKey, useBotI18n, type BotTranslate } from './i18n';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotState } from '@agistack/bot-contracts/generated/BotState';

export function formatWorkspace(directory: string, bt: BotTranslate) {
  return directory === '.' ? bt('bot.workspace.defaultWorkspace') : directory;
}

export function useCopy() {
  const { locale } = useI18n();
  return (zh: string, en: string) => (locale === 'zh-CN' ? zh : en);
}

export function workspaceLabel(directory: string, copy: ReturnType<typeof useCopy>) {
  return directory === '.'
    ? copy(
        lookupBotMessage('zh-CN', 'bot.workspace.defaultWorkspace'),
        lookupBotMessage('en', 'bot.workspace.defaultWorkspace'),
      )
    : directory;
}

export function StateLabel({ state }: { state: BotState }) {
  const { bt } = useBotI18n();
  const tone = state === 'completed' ? 'ok' : state === 'failed' ? 'err'
    : ['waiting_input', 'waiting_approval', 'unknown'].includes(state) ? 'warn' : '';
  return <span className={'pill ' + tone}><i className={'status-dot ' + tone} />
    {bt(stateKey(state))}
  </span>;
}

export function Avatar({ bot, group = false }: { bot?: BotDefinition; group?: boolean }) {
  return <span className="bot-avatar" aria-hidden="true">
    {group ? <Users size={19} /> : bot && (bot.avatar || bot.name) ? Array.from(bot.avatar || bot.name).slice(0, 2).join('') : <Bot size={22} />}
  </span>;
}

export function Modal({ title, close, children }: {
  title: string; close: () => void; children: React.ReactNode;
}) {
  const { t } = useI18n();
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    if (dialog.showModal) dialog.showModal();
    else dialog.open = true;
    document.dispatchEvent(new Event('bot-modal-change'));
    return () => {
      dialog.close?.();
      document.dispatchEvent(new Event('bot-modal-change'));
    };
  }, []);
  return <dialog className="bot-modal" ref={ref} aria-label={title}
    onCancel={(e) => { e.preventDefault(); e.stopPropagation(); close(); }}>
    <div className="bot-row bot-modal-title">
      <strong>{title}</strong>
      <button className="btn ghost icon-only" aria-label={t('common.close')} onClick={close}><X size={17} /></button>
    </div>
    {children}
  </dialog>;
}
