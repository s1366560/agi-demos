import { useEffect, useState } from 'react';
import { ConnectionProbe } from '@agistack/llm-router-ui';
import { SchemaSettingsRenderer } from '@/host/SchemaSettingsRenderer';
import { hostApiClient } from '@/services/hostApiClient';
import type { UiAssemblySettingsSectionDto } from '@/generated/UiAssemblySettingsSectionDto';

/** Schema values and the settings write capability never enter the surrounding plugin. */
export function SettingsSections({ onSaved }: { onSaved: () => void }) {
  const [namespaces, setNamespaces] = useState<UiAssemblySettingsSectionDto[]>([]);
  const [error, setError] = useState<string>();
  useEffect(() => {
    let active = true;
    void hostApiClient.getUiAssembly().then(assembly => {
      if (active) setNamespaces(assembly.settings_sections);
    }).catch(reason => { if (active) setError(String(reason)); });
    return () => { active = false; };
  }, []);
  const handleSave = async (pluginId: string, config: Record<string, unknown>, revision?: number) => {
    const result = await hostApiClient.updatePluginConfig(pluginId, { config, expected_revision: revision });
    onSaved();
    return result;
  };
  if (error) return <span role="status">{error}</span>;
  return (
      <div className="panel-grid-2">
        {namespaces.map((section) => (
          <SchemaSettingsRenderer
            key={section.plugin_id}
            pluginId={section.plugin_id}
            pluginName={section.plugin_name}
            description={section.description}
            scope={section.scope}
            schema={section.schema}
            uiSchema={section.ui_schema}
            secretFields={section.secret_fields}
            revision={section.revision}
            value={section.value}
            onSave={handleSave}
            renderDraftActions={['llm', 'agistack.llm-router'].includes(section.plugin_id) ? (draft, setField) => (
              <ConnectionProbe draft={draft} setField={setField} />
            ) : undefined}
          />
        ))}
      </div>
  );
}
