import { useEffect, useRef } from 'react';
import { Bot, Users, X } from 'lucide-react';

import { useI18n } from '@agistack/plugin-ui-sdk';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotKind } from '@agistack/bot-contracts/generated/BotKind';
import type { BotState } from '@agistack/bot-contracts/generated/BotState';

export const eventNames = {
  'message.send': ['消息', 'Message'], 'task.delegate': ['分派任务', 'Delegated'],
  'task.accepted': ['已接收', 'Accepted'], 'task.progress': ['执行进度', 'Progress'],
  'task.input_required': ['等你回复', 'Awaiting your reply'], 'task.approval_required': ['请求审批', 'Approval requested'],
  'task.result': ['交付结果', 'Result'], 'task.failed': ['执行失败', 'Failed'],
  'task.cancel': ['请求取消', 'Cancel requested'], 'task.cancelled': ['已取消', 'Cancelled'],
} as const satisfies Record<BotKind, readonly [string, string]>;

export const states = {
  accepted: ['已接收', 'Accepted'], planning: ['规划中', 'Planning'], running: ['执行中', 'Running'],
  waiting_input: ['等你回复', 'Awaiting your reply'], waiting_approval: ['等待审批', 'Needs approval'],
  waiting_children: ['等待协作', 'Delegated'], reviewing: ['验收中', 'Reviewing'],
  completed: ['已完成', 'Completed'], failed: ['已失败', 'Failed'], cancelled: ['已取消', 'Cancelled'],
  cancelling: ['正在取消', 'Cancelling'], unknown: ['结果待确认', 'Needs verification'],
} as const satisfies Record<BotState, readonly [string, string]>;

export function useCopy() {
  const { locale } = useI18n();
  return (zh: string, en: string) => locale === 'zh-CN' ? zh : en;
}

export function workspaceLabel(directory: string, copy: ReturnType<typeof useCopy>) {
  return directory === '.' ? copy('默认工作区', 'Default workspace') : directory;
}

export function StateLabel({ state }: { state: BotState }) {
  const copy = useCopy();
  const tone = state === 'completed' ? 'ok' : state === 'failed' ? 'err'
    : ['waiting_input', 'waiting_approval', 'unknown'].includes(state) ? 'warn' : '';
  return <span className={'pill ' + tone}><i className={'status-dot ' + tone} />
    {copy(states[state][0], states[state][1])}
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
