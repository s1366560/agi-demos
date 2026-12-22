import { useCallback } from 'react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import type { BotKind } from '@agistack/bot-contracts/generated/BotKind';
import type { BotState } from '@agistack/bot-contracts/generated/BotState';
import { consoleEn, consoleZh } from './console';
import { coreEn, coreZh } from './core';
import { detailsEn, detailsZh } from './details';
import { editorsEn, editorsZh } from './editors';
import { memorySideEn, memorySideZh } from './memorySide';
import { panelsEn, panelsZh } from './panels';

export const en = {
  ...consoleEn,
  ...coreEn,
  ...detailsEn,
  ...editorsEn,
  ...memorySideEn,
  ...panelsEn,
} as const;

export const zhCN: Record<keyof typeof en, string> = {
  ...consoleZh,
  ...coreZh,
  ...detailsZh,
  ...editorsZh,
  ...memorySideZh,
  ...panelsZh,
};

export type BotMessageKey = keyof typeof en;
export type BotTranslate = (
  key: BotMessageKey,
  params?: Record<string, string | number>,
) => string;

const DICTIONARIES: Readonly<Record<string, Readonly<Record<string, string>>>> = {
  en,
  'zh-CN': zhCN,
};

export function lookupBotMessage(
  locale: string,
  key: BotMessageKey,
  params?: Record<string, string | number>,
): string {
  const template = DICTIONARIES[locale]?.[key] ?? en[key] ?? key;
  if (!params) return template;
  return template.replace(/\{(\w+)\}/g, (match, token) =>
    Object.hasOwn(params, token) ? String(params[token]) : match,
  );
}

export function eventKey(kind: BotKind): BotMessageKey {
  return `bot.event.${kind}`;
}

export function stateKey(state: BotState): BotMessageKey {
  return `bot.state.${state}`;
}

export function useBotI18n() {
  const i18n = useI18n();
  const bt = useCallback<BotTranslate>(
    (key, params) => {
      const hostVal = i18n.t(key, params);
      if (hostVal !== key) return hostVal;
      return lookupBotMessage(i18n.locale, key, params);
    },
    [i18n],
  );
  return {
    locale: i18n.locale,
    t: i18n.t,
    bt,
    formatDuration: i18n.formatDuration,
    formatRelativeTime: i18n.formatRelativeTime,
  };
}
