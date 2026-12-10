import React, { useMemo, useState } from 'react';
import { RefreshCw, Sliders } from 'lucide-react';

import { clientPluginRegistry, createPluginUiSdk } from '@/host/PluginUiSdk';
import { SandboxIframeHost } from '@/host/SandboxIframeHost';
import { SchemaSettingsRenderer } from '@/host/SchemaSettingsRenderer';
import { apiClient } from '@/services/apiClient';
import { SlotHost } from '@/slots/SlotRegistry';

import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblySettingsSectionDto } from '@/generated/UiAssemblySettingsSectionDto';

export interface UnifiedSettingsAssemblerProps {
  sections: UiAssemblySettingsSectionDto[];
  principal: PrincipalDto | null;
  onNavigateView: (viewId: string) => void;
  onNotify: (message: string) => void;
  onRefreshAssembly: () => Promise<void>;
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
  principal,
  onNavigateView,
  onNotify,
  onRefreshAssembly,
}: UnifiedSettingsAssemblerProps): React.JSX.Element {
  const [filter, setFilter] = useState('');

  const visible = useMemo(() => {
    const q = filter.trim().toLowerCase();
    if (!q) return sections;
    return sections.filter(
      (s) =>
        s.plugin_name.toLowerCase().includes(q) ||
        s.plugin_id.toLowerCase().includes(q) ||
        s.description.toLowerCase().includes(q),
    );
  }, [filter, sections]);

  const handleSave = async (
    pluginId: string,
    nextValue: Record<string, unknown>,
  ): Promise<void> => {
    await apiClient.updatePluginConfig(pluginId, { config: nextValue });
    onNotify(`Updated settings for ${pluginId}`);
    await onRefreshAssembly();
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
          <Sliders size={16} />
          Unified Plugin Settings ({sections.length})
        </span>
        <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
          <input
            aria-label="Filter plugin settings"
            className="text-input"
            style={{ width: 220 }}
            placeholder="Filter settings..."
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
          />
          <button
            type="button"
            className="btn ghost sm"
            onClick={() => void onRefreshAssembly()}
          >
            <RefreshCw size={12} />
            Refresh
          </button>
        </div>
      </div>

      <SlotHost name="settings.section" props={{}} />

      {visible.length === 0 ? (
        <div className="card" style={{ color: 'var(--text-muted)', fontSize: 13 }}>
          No active plugins expose configurable settings matching your filter.
        </div>
      ) : (
        visible.map((section) => {
          const sdk = createPluginUiSdk(section.plugin_id, {
            getPrincipal: () => principal,
            navigate: onNavigateView,
            notify: onNotify,
            onSettingsUpdated: () => void onRefreshAssembly(),
          });

          if (section.settings_asset_url) {
            return (
              <SandboxIframeHost
                key={section.plugin_id}
                pluginId={section.plugin_id}
                title={`${section.plugin_name} Settings`}
                assetUrl={section.settings_asset_url}
                sdk={sdk}
                height={360}
              />
            );
          }

          const ExtraActionComp = clientPluginRegistry.getSettingsAction(section.plugin_id);

          return (
            <SchemaSettingsRenderer
              key={section.plugin_id}
              pluginId={section.plugin_id}
              pluginName={section.plugin_name}
              description={section.description}
              scope={section.scope}
              schema={section.schema}
              uiSchema={section.ui_schema}
              secretFields={section.secret_fields}
              value={section.value}
              onSave={handleSave}
              extraActions={
                ExtraActionComp ? <ExtraActionComp sdk={sdk} value={section.value} /> : undefined
              }
            />
          );
        })
      )}
    </div>
  );
}
