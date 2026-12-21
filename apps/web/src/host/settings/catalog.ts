import type { InstalledPluginDto } from '@/generated/InstalledPluginDto';
import type { UiAssemblySettingsSectionDto as Section } from '@/generated/UiAssemblySettingsSectionDto';
import type { UiHostAccessDto } from '@/generated/UiHostAccessDto';

export type Access = Partial<UiHostAccessDto>;
export const common = ['models', 'agent-loop', 'workspace'];
export function categoryOf(section: Section) {
  const category = section.category?.trim().toLowerCase() ?? '';
  if (category === 'workspace') return 'workspace';
  const promoted = section.placement ? section.placement === 'settings' : common.includes(category);
  if (!promoted) return 'plugin';
  return common.includes(category) ? category : 'section:' + section.plugin_id;
}

// Earlier Hosts supplied the authorized client entry in the same field as iframe assets.
export function settingsModuleUrl(section?: Section) {
  if (section?.settings_view?.renderer !== 'client_module') return undefined;
  return section.settings_module_url ?? section.settings_asset_url ?? undefined;
}

export const targetOf = (section: Section) => section.plugin_id + ':' + (section.settings_view?.id ?? 'config');

export function canOpen(id: string, access?: Access) {
  if (id === 'host:plugins') return !!access?.can_inspect_plugins;
  if (id === 'host:security') return !!(access?.can_admin_tenants || access?.can_manage_users || access?.can_create_tenants);
  if (id === 'host:inspector') return !!(access?.can_inspect_events || access?.can_inspect_routes || access?.can_publish_events);
  return true;
}

export function inactiveSection(p: InstalledPluginDto): Section {
  return {
    plugin_id: p.id, plugin_name: p.name, scope: p.settings_scope, description: p.description,
    category: null, placement: 'plugin', schema: p.config_schema, ui_schema: p.ui_schema,
    secret_fields: p.secret_fields, value: {}, settings_view: null, settings_asset_url: null,
  };
}

function metadata(value: unknown) {
  return value && typeof value === 'object' ? value as Record<string, unknown> : {};
}

export function searchResult(section: Section, term: string) {
  // Index names and labels only, never defaults, submitted values or credentials.
  const has = (...parts: unknown[]) => parts.some(part =>
    typeof part === 'string' && part.toLowerCase().includes(term));
  const properties = metadata(section.schema?.properties);
  for (const [field, schema] of Object.entries(properties)) {
    const { label, search_keywords, tab } = metadata(section.ui_schema[field]);
    const { title } = metadata(schema);
    if (has(field, title, label, search_keywords)) {
      return { section, label: String(label ?? title ?? field), target: {
        viewId: targetOf(section), tab: typeof tab === 'string' ? tab : '', params: { field },
      } };
    }
  }
  if (has(section.plugin_id, section.plugin_name, section.description, section.settings_view?.title,
    section.category, section.ui_schema.search_keywords)) return { section };
}
