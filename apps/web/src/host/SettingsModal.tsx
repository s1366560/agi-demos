import React, { useEffect, useMemo, useState } from 'react';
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

import { WorkspaceFoldersSettingsCard } from '@/components/workspace/WorkspaceFoldersSettingsCard';
import { HostEventRouteInspector } from '@/host/HostEventRouteInspector';
import { HostSecurityAdminPanel } from '@/host/HostSecurityAdminPanel';
import { GeneralSettingsPane } from '@/host/settings/GeneralSettingsPane';
import { UnifiedSettingsAssembler } from '@/host/UnifiedSettingsAssembler';
import { useI18n, type I18nKey } from '@/i18n/localeRuntime';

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
  sections: UiAssemblySettingsSectionDto[];
  principal: PrincipalDto | null;
  profile?: string;
  onClose: () => void;
  onNavigateView: (viewId: string) => void;
  onNotify: (message: string) => void;
  onRefreshAssembly: () => Promise<void>;
}

function classifyPluginSection(section: UiAssemblySettingsSectionDto): SettingsCategoryId {
  const hay = `${section.plugin_id} ${section.plugin_name} ${section.description}`.toLowerCase();
  if (hay.includes('llm') || hay.includes('model') || hay.includes('router') || hay.includes('broker')) {
    return 'models';
  }
  if (
    hay.includes('agent') ||
    hay.includes('harness') ||
    hay.includes('plan') ||
    hay.includes('subagent') ||
    hay.includes('memory')
  ) {
    return 'agent-loop';
  }
  if (
    hay.includes('workspace') ||
    hay.includes('sandbox') ||
    hay.includes('tools') ||
    hay.includes('lsp') ||
    hay.includes('deliverable')
  ) {
    return 'workspace';
  }
  if (hay.includes('mcp') || hay.includes('skill') || hay.includes('workflow')) {
    return 'skills-mcp';
  }
  return 'extensions';
}

export function SettingsModal({
  open,
  initialCategory = 'general',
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

  useEffect(() => {
    if (open) {
      setCategory(initialCategory);
    }
  }, [open, initialCategory]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent): void => {
      if (e.key === 'Escape') {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [open, onClose]);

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
        if (e.target === e.currentTarget) onClose();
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
                onClick={() => setCategory(item.id)}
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
              onClick={() => {
                onClose();
                onNavigateView('host:plugins');
              }}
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
              onClick={onClose}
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
                      onNavigateView={(viewId) => {
                        onClose();
                        onNavigateView(viewId);
                      }}
                      onNotify={onNotify}
                      onRefreshAssembly={onRefreshAssembly}
                      title={`${t('settings.cat.extensions')} (${sections.length})`}
                    />
                  </div>
                )}
              </>
            )}

            {category === 'workspace' && (
              <WorkspaceFoldersSettingsCard onNotify={onNotify} />
            )}

            {(category === 'models' ||
              category === 'agent-loop' ||
              category === 'workspace' ||
              category === 'skills-mcp' ||
              category === 'extensions') && (
              <UnifiedSettingsAssembler
                sections={groupedSections[category]}
                principal={principal}
                onNavigateView={(viewId) => {
                  onClose();
                  onNavigateView(viewId);
                }}
                onNotify={onNotify}
                onRefreshAssembly={onRefreshAssembly}
                title={t(activeNav.labelKey)}
              />
            )}

            {category === 'security' && <HostSecurityAdminPanel />}
            {category === 'inspector' && <HostEventRouteInspector />}
          </div>
        </section>
      </div>
    </div>
  );
}
