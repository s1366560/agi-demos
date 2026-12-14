import React, { Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowUpRight,
  Boxes,
  Cpu,
  FolderCog,
  Plug,
  Puzzle,
  Radio,
  Shield,
  Sliders,
  Workflow,
  X,
} from 'lucide-react';

import { GeneralSettingsPane } from '@/host/settings/GeneralSettingsPane';
import { UnifiedSettingsAssembler } from '@/host/UnifiedSettingsAssembler';
import { useI18n, type I18nKey } from '@/i18n/localeRuntime';
import { SlotEntryBoundary } from '@/slots/SlotRegistry';

const LazyHostSecurityAdminPanel = React.lazy(() =>
  import('@/host/HostSecurityAdminPanel').then((mod) => ({
    default: mod.HostSecurityAdminPanel,
  })),
);
const LazyHostEventRouteInspector = React.lazy(() =>
  import('@/host/HostEventRouteInspector').then((mod) => ({
    default: mod.HostEventRouteInspector,
  })),
);

import type { PluginSettingsTarget } from '@/host/PluginUiSdk';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblySettingsSectionDto } from '@/generated/UiAssemblySettingsSectionDto';

export type SettingsCategoryId =
  | 'general'
  | 'models'
  | 'agent-loop'
  | 'workspace'
  | 'skills-mcp'
  | 'security'
  | 'inspector'
  | 'extensions';

export interface SettingsModalProps {
  open: boolean;
  initialCategory?: SettingsCategoryId;
  initialTarget?: PluginSettingsTarget;
  sections: UiAssemblySettingsSectionDto[];
  principal: PrincipalDto | null;
  profile?: string;
  onClose: () => void;
  onNavigateView: (viewId: string) => void;
  onNotify: (message: string) => void;
  onRefreshAssembly: () => Promise<void>;
}

const PLUGIN_SETTINGS_CATEGORIES = new Set<SettingsCategoryId>([
  'models',
  'agent-loop',
  'workspace',
  'skills-mcp',
  'extensions',
]);

function classifyPluginSection(section: UiAssemblySettingsSectionDto): SettingsCategoryId {
  const declared = section.category?.trim().toLowerCase() as SettingsCategoryId | undefined;
  if (declared && PLUGIN_SETTINGS_CATEGORIES.has(declared)) {
    return declared;
  }
  return 'extensions';
}

export function SettingsModal({
  open,
  initialCategory = 'general',
  initialTarget,
  sections,
  principal,
  profile = 'local',
  onClose,
  onNavigateView,
  onNotify,
  onRefreshAssembly,
}: SettingsModalProps): React.JSX.Element | null {
  const { t } = useI18n();
  const [category, setCategory] = useState<SettingsCategoryId>(initialCategory);

  const guards = useRef(new Set<() => boolean>());
  const registerCloseGuard = useCallback((guard: () => boolean) => {
    guards.current.add(guard);
    return () => { guards.current.delete(guard); };
  }, []);
  const canLeave = useCallback(() => [...guards.current].every(guard => guard()), []);
  const close = useCallback(() => {
    if (canLeave()) onClose();
  }, [canLeave, onClose]);
  const navigate = (viewId: string) => {
    if (!canLeave()) return;
    onClose();
    onNavigateView(viewId);
  };

  useEffect(() => {
    if (open) {
      setCategory(initialCategory);
    }
  }, [open, initialCategory]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent): void => {
      if (e.key === 'Escape' || ((e.metaKey || e.ctrlKey) && e.key === ',')) {
        e.preventDefault();
        close();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [open, close]);

  const groupedSections = useMemo(() => {
    const map: Record<SettingsCategoryId, UiAssemblySettingsSectionDto[]> = {
      general: sections,
      models: [],
      'agent-loop': [],
      workspace: [],
      'skills-mcp': [],
      security: [],
      inspector: [],
      extensions: [],
    };
    for (const sec of sections) {
      const cat = classifyPluginSection(sec);
      map[cat].push(sec);
    }
    return map;
  }, [sections]);

  if (!open) return null;

  const navItems: {
    id: SettingsCategoryId;
    labelKey: I18nKey;
    icon: React.ReactNode;
    count?: number;
  }[] = [
    { id: 'general', labelKey: 'settings.cat.general', icon: <Sliders size={14} /> },
    {
      id: 'models',
      labelKey: 'settings.cat.models',
      icon: <Cpu size={14} />,
      count: groupedSections.models.length,
    },
    {
      id: 'agent-loop',
      labelKey: 'settings.cat.agentLoop',
      icon: <Workflow size={14} />,
      count: groupedSections['agent-loop'].length,
    },
    {
      id: 'workspace',
      labelKey: 'settings.cat.workspace',
      icon: <FolderCog size={14} />,
      count: groupedSections.workspace.length,
    },
    {
      id: 'skills-mcp',
      labelKey: 'settings.cat.skillsMcp',
      icon: <Plug size={14} />,
      count: groupedSections['skills-mcp'].length,
    },
    { id: 'security', labelKey: 'settings.cat.security', icon: <Shield size={14} /> },
    { id: 'inspector', labelKey: 'settings.cat.inspector', icon: <Radio size={14} /> },
    {
      id: 'extensions',
      labelKey: 'settings.cat.extensions',
      icon: <Puzzle size={14} />,
      count: groupedSections.extensions.length,
    },
  ];

  const activeNav = navItems.find((item) => item.id === category) ?? navItems[0];

  return (
    <div
      className="modal-backdrop"
      role="presentation"
      onClick={(e) => {
        if (e.target === e.currentTarget) close();
      }}
    >
      <div
        className="settings-modal"
        role="dialog"
        aria-modal="true"
        aria-label={t('settings.title')}
        data-testid="settings-modal"
      >
        <aside className="settings-rail" aria-label="Settings categories">
          <div className="settings-rail-header">
            <span className="settings-rail-title">{t('settings.title')}</span>
          </div>

          <nav className="settings-rail-nav">
            {navItems.map((item) => (
              <button
                key={item.id}
                type="button"
                className={`settings-rail-btn ${category === item.id ? 'active' : ''}`}
                data-testid={`settings-cat-${item.id}`}
                onClick={() => {
                  if (item.id !== category && canLeave()) setCategory(item.id);
                }}
              >
                <span className="settings-rail-btn-left">
                  {item.icon}
                  <span>{t(item.labelKey)}</span>
                </span>
                {typeof item.count === 'number' && item.count > 0 && (
                  <span className="settings-rail-count">{item.count}</span>
                )}
              </button>
            ))}

            <div className="settings-rail-divider" />

            <button
              type="button"
              className="settings-rail-btn"
              onClick={() => navigate('host:plugins')}
            >
              <span className="settings-rail-btn-left">
                <Boxes size={14} />
                <span>{t('settings.cat.plugins')}</span>
              </span>
              <ArrowUpRight size={12} />
            </button>
          </nav>

          <div className="settings-rail-footer">
            {t('settings.scopeTenant', {
              tenant: principal?.tenant_id ?? 'default',
              profile,
            })}
          </div>
        </aside>

        <section className="settings-content">
          <header className="settings-content-header">
            <h2>{t(activeNav.labelKey)}</h2>
            <button
              type="button"
              className="btn ghost icon-only"
              aria-label={t('common.close')}
              onClick={close}
              data-testid="settings-close-btn"
            >
              <X size={16} />
            </button>
          </header>

          <div className="settings-content-scroll">
            {category === 'general' && (
              <>
                <GeneralSettingsPane />
                {sections.length > 0 && (
                  <div className="settings-plugins-inline">
                    <UnifiedSettingsAssembler
                      sections={sections}
                      principal={principal}
                      onNavigateView={navigate}
                      onClose={close}
                      registerCloseGuard={registerCloseGuard}
                      canLeave={canLeave}
                      onNotify={onNotify}
                      onRefreshAssembly={onRefreshAssembly}
                      title={`${t('settings.cat.extensions')} (${sections.length})`}
                    />
                  </div>
                )}
              </>
            )}

            {(category === 'models' ||
              category === 'agent-loop' ||
              category === 'workspace' ||
              category === 'skills-mcp' ||
              category === 'extensions') && (
              <UnifiedSettingsAssembler
                key={category}
                sections={groupedSections[category]}
                canLeave={canLeave}
                principal={principal}
                onNavigateView={navigate}
                initialTarget={category === initialCategory ? initialTarget : undefined}
                onClose={close}
                registerCloseGuard={registerCloseGuard}
                onNotify={onNotify}
                onRefreshAssembly={onRefreshAssembly}
                title={t(activeNav.labelKey)}
              />
            )}

            {category === 'security' && (
              <SlotEntryBoundary
                entryId="settings:security"
                onAbdicate={() => onNotify('Security settings panel encountered an error.')}
                fallback={
                  <div className="card" style={{ color: 'var(--text-muted)', fontSize: 13 }}>
                    {t('shell.viewIsolated')}
                  </div>
                }
              >
                <Suspense
                  fallback={
                    <div className="card" style={{ color: 'var(--text-muted)', fontSize: 13 }}>
                      {t('common.loading')}
                    </div>
                  }
                >
                  <LazyHostSecurityAdminPanel />
                </Suspense>
              </SlotEntryBoundary>
            )}
            {category === 'inspector' && (
              <SlotEntryBoundary
                entryId="settings:inspector"
                onAbdicate={() => onNotify('Event & route inspector encountered an error.')}
                fallback={
                  <div className="card" style={{ color: 'var(--text-muted)', fontSize: 13 }}>
                    {t('shell.viewIsolated')}
                  </div>
                }
              >
                <Suspense
                  fallback={
                    <div className="card" style={{ color: 'var(--text-muted)', fontSize: 13 }}>
                      {t('common.loading')}
                    </div>
                  }
                >
                  <LazyHostEventRouteInspector />
                </Suspense>
              </SlotEntryBoundary>
            )}
          </div>
        </section>
      </div>
    </div>
  );
}
