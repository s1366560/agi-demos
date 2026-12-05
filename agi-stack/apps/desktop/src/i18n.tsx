import { type ReactNode, useEffect, useMemo, useState } from 'react';

import {
  I18nContext,
  type DesktopLocale,
  type I18nContextValue,
  interpolate,
} from './i18nContext';
import enUSCore from './locales/en-US.json';
import zhCNCore from './locales/zh-CN.json';

import { browserAuthEnUS, browserAuthZhCN } from './features/chat/browserAuthMessages';
import {
  desktopProductionRouterEnUS,
  desktopProductionRouterZhCN,
} from './features/navigation/locales/desktopProductionRouterMessages';
import {
  nativeUnavailableRouteEnUS,
  nativeUnavailableRouteZhCN,
} from './features/navigation/locales/nativeUnavailableRouteMessages';
import {
  deviceApprovalEnUS,
  deviceApprovalZhCN,
} from './features/device-approval/locales/deviceApprovalMessages';
import {
  deadLetterQueueEnUS,
  deadLetterQueueZhCN,
} from './features/governance/locales/deadLetterQueueMessages';
import {
  invitationAcceptanceEnUS,
  invitationAcceptanceZhCN,
} from './features/invitation-acceptance/locales/invitationAcceptanceMessages';
import {
  nativeKnowledgeCommunityEnUS,
  nativeKnowledgeCommunityZhCN,
} from './features/project-knowledge/locales/nativeKnowledgeCommunityMessages';
import {
  nativeKnowledgeGraphEnUS,
  nativeKnowledgeGraphZhCN,
} from './features/project-knowledge/locales/nativeKnowledgeGraphMessages';
import {
  nativeMemoriesEnUS,
  nativeMemoriesZhCN,
} from './features/project-knowledge/locales/nativeMemoriesMessages';
import {
  nativeKnowledgeCloudConnectionEnUS,
  nativeKnowledgeCloudConnectionZhCN,
} from './features/project-knowledge/nativeKnowledgeCloudConnectionMessages';
import { timelineStepDetailsEnUS, timelineStepDetailsZhCN } from './features/session/timelineStepDetailsMessages';
import { audioSessionEnUS, audioSessionZhCN } from './features/settings/audioSessionMessages';
import { browserProviderEnUS, browserProviderZhCN } from './features/settings/browserProviderMessages';
import { localPluginEnUS, localPluginZhCN } from './features/settings/localPluginMessages';
import {
  tenantAdminEnUS,
  tenantAdminZhCN,
} from './features/tenant-admin/locales/tenantAdminMessages';
import {
  tenantCreationEnUS,
  tenantCreationZhCN,
} from './features/tenant-creation/locales/tenantCreationMessages';
import {
  tenantAgentBindingsEnUS,
  tenantAgentBindingsZhCN,
} from './features/tenant/locales/tenantAgentBindingsMessages';
import {
  tenantAgentDashboardEnUS,
  tenantAgentDashboardZhCN,
} from './features/tenant/locales/tenantAgentDashboardMessages';
import {
  tenantAnalyticsEnUS,
  tenantAnalyticsZhCN,
} from './features/tenant/locales/tenantAnalyticsMessages';
import {
  tenantOverviewEnUS,
  tenantOverviewZhCN,
} from './features/tenant/locales/tenantOverviewMessages';
import {
  tenantProjectsEnUS,
  tenantProjectsZhCN,
} from './features/tenant/locales/tenantProjectsMessages';
import { tenantTasksEnUS, tenantTasksZhCN } from './features/tenant/locales/tenantTasksMessages';

export type { DesktopLocale } from './i18nContext';

const STORAGE_KEY = 'agistack.desktop.locale';

const enUS: Record<string, string> = {
  ...browserAuthEnUS,
  ...timelineStepDetailsEnUS,
  ...localPluginEnUS,
  ...browserProviderEnUS,
  ...audioSessionEnUS,
  ...nativeMemoriesEnUS,
  ...nativeKnowledgeCommunityEnUS,
  ...nativeKnowledgeGraphEnUS,
  ...nativeKnowledgeCloudConnectionEnUS,
  ...deadLetterQueueEnUS,
  ...deviceApprovalEnUS,
  ...tenantCreationEnUS,
  ...invitationAcceptanceEnUS,
  ...desktopProductionRouterEnUS,
  ...nativeUnavailableRouteEnUS,
  ...tenantAdminEnUS,
  ...tenantAnalyticsEnUS,
  ...tenantAgentDashboardEnUS,
  ...tenantAgentBindingsEnUS,
  ...tenantOverviewEnUS,
  ...tenantProjectsEnUS,
  ...tenantTasksEnUS,
  ...enUSCore,
};

const zhCN: Record<string, string> = {
  ...browserAuthZhCN,
  ...timelineStepDetailsZhCN,
  ...localPluginZhCN,
  ...browserProviderZhCN,
  ...audioSessionZhCN,
  ...nativeMemoriesZhCN,
  ...nativeKnowledgeCommunityZhCN,
  ...nativeKnowledgeGraphZhCN,
  ...nativeKnowledgeCloudConnectionZhCN,
  ...tenantCreationZhCN,
  ...invitationAcceptanceZhCN,
  ...deadLetterQueueZhCN,
  ...deviceApprovalZhCN,
  ...desktopProductionRouterZhCN,
  ...nativeUnavailableRouteZhCN,
  ...tenantAnalyticsZhCN,
  ...tenantAgentDashboardZhCN,
  ...tenantAgentBindingsZhCN,
  ...tenantOverviewZhCN,
  ...tenantAdminZhCN,
  ...tenantProjectsZhCN,
  ...tenantTasksZhCN,
  ...zhCNCore,
};

export function I18nProvider({ children }: { children: ReactNode }) {
  const [locale, setLocaleState] = useState<DesktopLocale>(() => {
    const stored = readStoredLocale();
    if (stored === 'en' || stored === 'zh-CN') return stored;
    return navigator.language.toLowerCase().startsWith('zh') ? 'zh-CN' : 'en';
  });

  const setLocale = (nextLocale: DesktopLocale) => {
    setLocaleState(nextLocale);
    try {
      window.localStorage.setItem(STORAGE_KEY, nextLocale);
    } catch {
      // The in-memory locale remains authoritative when storage is unavailable.
    }
  };

  useEffect(() => {
    document.documentElement.lang = locale;
  }, [locale]);

  useEffect(() => {
    const handleStorage = (event: StorageEvent) => {
      if (event.key === STORAGE_KEY && (event.newValue === 'en' || event.newValue === 'zh-CN')) {
        setLocaleState(event.newValue);
      }
    };
    window.addEventListener('storage', handleStorage);
    return () => window.removeEventListener('storage', handleStorage);
  }, []);

  const value = useMemo<I18nContextValue>(
    () => ({
      locale,
      setLocale,
      t: (key, values) =>
        interpolate((locale === 'zh-CN' ? zhCN : enUS)[key] ?? enUS[key] ?? key, values),
    }),
    [locale],
  );

  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}

function readStoredLocale(): string | null {
  try {
    return window.localStorage.getItem(STORAGE_KEY);
  } catch {
    return null;
  }
}

export { useI18n } from './i18nContext';
