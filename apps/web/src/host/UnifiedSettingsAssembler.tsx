import React, { Suspense, useCallback, useMemo, useRef, useState } from 'react';
import { RefreshCw, Sliders } from 'lucide-react';

import {
  clientPluginRegistry,
  createPluginUiSdk,
  type PluginSettingsViewProps,
  type PluginUiSdk,
} from '@/host/PluginUiSdk';
import { SandboxIframeHost } from '@/host/SandboxIframeHost';
import { SchemaSettingsRenderer } from '@/host/SchemaSettingsRenderer';
import { useI18n } from '@/i18n/localeRuntime';
import { hostApiClient } from '@/services/hostApiClient';
import { SlotEntryBoundary, SlotHost } from '@/slots/SlotRegistry';

import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblySettingsSectionDto } from '@/generated/UiAssemblySettingsSectionDto';

export interface UnifiedSettingsAssemblerProps extends
  Pick<PluginSettingsViewProps, 'initialTarget' | 'onClose' | 'registerCloseGuard'> {
  sections: UiAssemblySettingsSectionDto[];
  principal: PrincipalDto | null;
  onNavigateView: (viewId: string) => void;
  onNotify: (message: string) => void;
  onRefreshAssembly: () => Promise<void>;
  title?: string;
  showFilter?: boolean;
  canLeave?: () => boolean;
}

function matchesFilter(section: UiAssemblySettingsSectionDto, value: string): boolean {
  const query = value.trim().toLowerCase();
  return !query || [section.plugin_name, section.plugin_id, section.description]
    .some((field) => field.toLowerCase().includes(query));
}

/**
 * Pure Host Settings Assembler (Responsibility #2).
 *
 * Dynamically aggregates every active plugin's declared Schema v2 `settings`
 * sections from `/api/v1/ui/assembly` -- zero hardcoded business settings or
 * plugin IDs!
 */
export function UnifiedSettingsAssembler({
  sections,
  initialTarget,
  onClose,
  registerCloseGuard,
  principal,
  onNavigateView,
  onNotify,
  onRefreshAssembly,
  title,
  showFilter = true,
  canLeave,
}: UnifiedSettingsAssemblerProps): React.JSX.Element {
  const { t } = useI18n();
  const [filter, setFilter] = useState('');

  const principalRef = useRef<PrincipalDto | null>(principal);
  principalRef.current = principal;
  const navigateRef = useRef(onNavigateView);
  navigateRef.current = onNavigateView;
  const notifyRef = useRef(onNotify);
  notifyRef.current = onNotify;
  const refreshRef = useRef(onRefreshAssembly);
  refreshRef.current = onRefreshAssembly;
  const owner = JSON.stringify([principal?.tenant_id, principal?.user_id]);
  const sdkCache = useMemo(() => new Map<string, PluginUiSdk>(), [owner]);

  const getSectionSdk = useCallback((pluginId: string): PluginUiSdk => {
    const existing = sdkCache.get(pluginId);
    if (existing) return existing;
    const created = createPluginUiSdk(pluginId, {
      getPrincipal: () => principalRef.current,
      navigate: (viewId) => navigateRef.current(viewId),
      notify: (msg) => notifyRef.current(msg),
      onSettingsUpdated: () => {
        void Promise.resolve().then(() => refreshRef.current()).catch(() => notifyRef.current(t('settings.refreshFailed')));
      },
    });
    sdkCache.set(pluginId, created);
    return created;
  }, [sdkCache, t]);

  const visible = useMemo(() => {
    const matches = sections.filter((section) => matchesFilter(section, filter));
    if (initialTarget) {
      const index = matches.findIndex((section) =>
        initialTarget.viewId === `${section.plugin_id}:${section.settings_view?.id}`,
      );
      if (index > 0) matches.unshift(...matches.splice(index, 1));
    }
    return matches;
  }, [filter, sections, initialTarget]);

  const handleSave = async (
    pluginId: string,
    nextValue: Record<string, unknown>,
    expectedRevision?: number,
  ) => {
    const result = await hostApiClient.updatePluginConfig(pluginId, {
      config: nextValue, expected_revision: expectedRevision,
    });
    // An assembly read failure after a committed PUT must never invite another PUT.
    void Promise.resolve().then(onRefreshAssembly).catch(() => onNotify(t('settings.refreshFailed')));
    return result;
  };

  return (
    <div
      data-testid="unified-settings-assembler"
      style={{ display: 'flex', flexDirection: 'column', gap: 14 }}
    >
      <div
        style={{
          display: 'flex',
          justifyContent: 'space-between',
          alignItems: 'center',
          gap: 8,
          flexWrap: 'wrap',
        }}
      >
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, fontWeight: 600 }}>
          <Sliders size={15} />
          {title ?? `Unified Plugin Settings (${sections.length})`}
        </span>
        <div style={{ display: 'flex', gap: 8, alignItems: 'center', minWidth: 0 }}>
          {showFilter && (
            <input
              aria-label="Filter plugin settings"
              className="text-input"
              style={{ width: 200, minWidth: 0 }}
              placeholder={t('settings.filterPlaceholder')}
              value={filter}
              onChange={(e) => {
                const next = e.target.value;
                if (visible.some((section) => !matchesFilter(section, next)) && canLeave && !canLeave()) return;
                setFilter(next);
              }}
            />
          )}
          <button
            type="button"
            className="btn ghost sm"
            onClick={() => void onRefreshAssembly()}
          >
            <RefreshCw size={12} />
            {t('common.refresh')}
          </button>
        </div>
      </div>

      <SlotHost name="settings.section" props={{}} />

      {visible.length === 0 ? (
        <div className="card" style={{ color: 'var(--text-muted)', fontSize: 13 }}>
          {t('settings.noSections')}
        </div>
      ) : (
        visible.map((section) => {
          const sdk = getSectionSdk(section.plugin_id);

          if (section.settings_asset_url) {
            return (
              <SandboxIframeHost
                key={`${owner}:${section.plugin_id}`}
                pluginId={section.plugin_id}
                title={`${section.plugin_name} Settings`}
                assetUrl={section.settings_asset_url}
                sdk={sdk}
                height={360}
              />
            );
          }

          if (section.settings_view?.renderer === 'client_module') {
            const fullSettingsViewId = `${section.plugin_id}:${section.settings_view.id}`;
            const SettingsViewComp = clientPluginRegistry.getSettingsView(fullSettingsViewId);
            if (SettingsViewComp) {
              return (
                <SlotEntryBoundary
                  key={`${owner}:${section.plugin_id}`}
                  entryId={`settings-view:${fullSettingsViewId}`}
                  onAbdicate={() =>
                    onNotify(`Settings view '${fullSettingsViewId}' encountered an error.`)
                  }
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
                    <SettingsViewComp
                      initialTarget={initialTarget?.viewId === fullSettingsViewId ? initialTarget : undefined}
                      onClose={onClose}
                      registerCloseGuard={registerCloseGuard}
                      sdk={sdk}
                      section={section}
                      onSave={async (id, config) => {
                        if (id !== section.plugin_id) throw new Error('Invalid settings target');
                        const result = await handleSave(id, config, section.revision);
                        onNotify(t(result.applied === false ? 'settings.pending' : 'common.saved'));
                      }}
                      onRefreshAssembly={onRefreshAssembly}
                    />
                  </Suspense>
                </SlotEntryBoundary>
              );
            }
          }

          const ExtraActionComp = clientPluginRegistry.getSettingsAction(section.plugin_id);

          return (
            <SchemaSettingsRenderer
              key={`${owner}:${section.plugin_id}`}
              pluginId={section.plugin_id}
              pluginName={section.plugin_name}
              description={section.description}
              scope={section.scope}
              schema={section.schema}
              uiSchema={section.ui_schema}
              secretFields={section.secret_fields}
              value={section.value}
              revision={section.revision}
              onSave={handleSave}
              extraActions={
                ExtraActionComp ? (
                  <SlotEntryBoundary
                    entryId={`settings-action:${section.plugin_id}`}
                    onAbdicate={() =>
                      onNotify(`Settings action for '${section.plugin_id}' was isolated.`)
                    }
                  >
                    <Suspense fallback={null}>
                      <ExtraActionComp sdk={sdk} value={section.value} />
                    </Suspense>
                  </SlotEntryBoundary>
                ) : undefined
              }
            />
          );
        })
      )}
    </div>
  );
}
