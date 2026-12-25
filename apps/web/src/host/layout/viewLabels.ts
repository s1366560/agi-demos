import { hostAdminEn } from '@/i18n/dictionaries/hostAdmin';
import type { I18nKey } from '@/i18n/localeRuntime';

type Translate = (key: I18nKey) => string;

/**
 * Localizes official view titles only when the manifest title still matches
 * the known English default, so custom or third-party titles are never overwritten.
 */
export function localizeViewTitle(
  t: Translate,
  fullViewId: string,
  original: string,
): string {
  const key = `shell.view.${fullViewId}` as keyof typeof hostAdminEn;
  return hostAdminEn[key] === original ? t(key) : original;
}

/**
 * Localizes official plugin settings section names only when the section name
 * still matches the known English default.
 */
export function localizeSectionName(
  t: Translate,
  pluginId: string,
  original: string,
): string {
  const key = `settings.plugin.${pluginId}` as keyof typeof hostAdminEn;
  return hostAdminEn[key] === original ? t(key) : original;
}
