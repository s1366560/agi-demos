import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import type { InstalledPluginDto } from '@/generated/InstalledPluginDto';
import type { MarketPluginSummaryDto } from '@/generated/MarketPluginSummaryDto';
import type { MarketVersionDto } from '@/generated/MarketVersionDto';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';
import { localeRuntime } from '@/i18n/localeRuntime';
import { PluginInstalledTab } from './PluginInstalledTab';
import { PluginMarketTab } from './PluginMarketTab';

const baseItem: MarketPluginSummaryDto = {
  id: 'agistack.bot',
  name: 'Bot',
  version: '0.3.6',
  description: 'Bot channels and team coordination',
  author: 'AGI Stack',
  category: 'automation',
  kind: 'wasm_module',
  keywords: [],
  index_id: 'agistack-github',
  engine_range: '^0.2.0',
  platforms: ['*'],
  stars: 10,
  forks: 1,
  homepage: null,
  repository: null,
  icon_url: null,
  updated_at: null,
  versions: [],
  install_spec: 'agistack.bot',
  installed: false,
  installed_version: null,
  update_available: false,
  compatibility: {
    state: 'compatible',
    host_api_version: '0.2.0',
    required_engine: '^0.2.0',
    current_platform: 'macos/desktop',
    reason: null,
  },
};

const baseInstalled: InstalledPluginDto = {
  id: 'agistack.bot',
  name: 'Bot',
  description: 'Bot channels',
  version: '0.3.6',
  kind: 'wasm_module',
  source: 'market:agistack-github',
  state: 'active',
  enabled: true,
  listed_by_default: true,
  can_uninstall: true,
  last_error: null,
  provides: [],
  dependencies: [],
  dependents: [],
  tools: [],
  permissions_required: [],
  permissions_granted: [],
  declared_permissions: [],
  routes: [],
  ui_views: [],
  ui_slots: [],
  ui_commands: [],
  settings_scope: 'tenant',
  config_schema: null,
  ui_schema: {},
  secret_fields: [],
  config: {},
  compatibility: {
    state: 'compatible',
    host_api_version: '0.2.0',
    required_engine: '^0.2.0',
    current_platform: 'macos/desktop',
    reason: null,
  },
};

afterEach(() => {
  cleanup();
  localeRuntime.setLocale('en');
  delete (window as { agistackDesktop?: unknown }).agistackDesktop;
});

it('disables update on update_requires_upgrade cards, displays min client version, and triggers desktop updater CTA', () => {
  const checkForUpdates = vi.fn().mockResolvedValue(undefined);
  (window as { agistackDesktop?: unknown }).agistackDesktop = {
    updater: { checkForUpdates },
  };
  const item: MarketPluginSummaryDto = {
    ...baseItem,
    installed: true,
    installed_version: '0.3.6',
    update_available: false,
    resolution: {
      status: 'update_requires_upgrade',
      latest_installable_version: '0.3.6',
      latest_visible_requires_upgrade_version: '0.4.0',
      min_client_version: '0.3.0',
      min_host_version: '0.3.0',
      missing_contracts: ['host.service.bot ^2.1.0 (current: 2.0.0)'],
      reason: 'requires newer client/host: host.service.bot ^2.1.0 (current: 2.0.0)',
    },
  };
  const onInspect = vi.fn();
  render(
    <PluginMarketTab
      market={{ items: [item], categories: ['automation'], total: 1, page: 1, page_size: 24, warnings: [] }}
      packs={[]}
      query=""
      category="all"
      sort="relevance"
      loading={false}
      profile="desktop"
      onQueryChange={vi.fn()}
      onCategoryChange={vi.fn()}
      onSortChange={vi.fn()}
      onSearch={vi.fn()}
      onInspect={onInspect}
      onInstall={vi.fn()}
      onUpdate={vi.fn()}
    />,
  );
  const card = screen.getByTestId('market-card-agistack.bot');
  expect(card).toHaveTextContent('v0.4.0');
  expect(card).toHaveTextContent('0.3.0');
  expect(within(card).getByTestId('market-install-agistack.bot')).toBeDisabled();
  const upgradeCta = within(card).getByTestId('market-client-upgrade-agistack.bot');
  fireEvent.click(upgradeCta);
  expect(checkForUpdates).toHaveBeenCalledTimes(1);
  expect(onInspect).not.toHaveBeenCalled();
});

it('installs verified 0.3.6 while surfacing 0.4.0 upgrade notice, and disables incompatible versions in detail list', async () => {
  const versions: MarketVersionDto[] = [
    {
      version: '0.4.0',
      prerelease: false,
      engine_range: '^0.2.0',
      published_at: '2026-12-23T10:02:55Z',
      download_url: 'https://example.com/0.4.0.agipkg',
      visibility: {
        state: 'requires_upgrade',
        min_client_version: '0.3.0',
        min_host_version: '0.3.0',
        missing_contracts: ['host.service.bot ^2.1.0'],
        reason: 'requires newer client/host',
        hard_blocked: true,
      },
    },
    {
      version: '0.3.7',
      prerelease: false,
      engine_range: '^0.2.0',
      published_at: '2026-12-23T09:17:14Z',
      download_url: 'https://example.com/0.3.7.agipkg',
      visibility: {
        state: 'unsupported_or_unknown',
        reason: 'release 0.3.7 is not verified for desktop-0.2.0',
        hard_blocked: true,
      },
    },
    {
      version: '0.3.6',
      prerelease: false,
      engine_range: '^0.2.0',
      published_at: '2026-12-23T08:00:00Z',
      download_url: 'https://example.com/0.3.6.agipkg',
      visibility: {
        state: 'installable',
        hard_blocked: false,
      },
    },
  ];
  const item: MarketPluginSummaryDto = {
    ...baseItem,
    version: '0.3.6',
    versions,
    resolution: {
      status: 'installable',
      latest_installable_version: '0.3.6',
      latest_visible_requires_upgrade_version: '0.4.0',
      min_client_version: '0.3.0',
      min_host_version: '0.3.0',
    },
  };
  const inspectReport: PluginInspectDto = {
    ...item,
    package_sha256: 'a'.repeat(64),
    signer_key_id: '59bd41e38fbcfd96a988853575e5a3e8',
    trusted: true,
    requires_publisher_trust: true,
    provides: [],
    dependencies: [],
    permissions_required: [],
    declared_permissions: [],
    declared_tools: [],
    declared_routes: [],
    declared_ui_views: [],
    declared_ui_slots: [],
    has_skills: false,
    has_workflows: false,
    has_rules: false,
    has_ui_assets: false,
    entries_valid: true,
    entry_error: null,
    compatibility: baseItem.compatibility!,
    added_permissions: [],
    removed_permissions: [],
    readme_markdown: null,
    config_schema: null,
  };
  const onInspect = vi.fn().mockResolvedValue(inspectReport);
  render(
    <PluginMarketTab
      market={{ items: [item], categories: ['automation'], total: 1, page: 1, page_size: 24, warnings: [] }}
      packs={[]}
      query=""
      category="all"
      sort="relevance"
      loading={false}
      profile="desktop"
      onQueryChange={vi.fn()}
      onCategoryChange={vi.fn()}
      onSortChange={vi.fn()}
      onSearch={vi.fn()}
      onListVersions={vi.fn().mockResolvedValue(versions)}
      onInspect={onInspect}
      onInstall={vi.fn()}
      onUpdate={vi.fn()}
    />,
  );
  const card = screen.getByTestId('market-card-agistack.bot');
  expect(card).toHaveTextContent('v0.4.0');
  expect(card).toHaveTextContent('0.3.0');
  const installBtn = within(card).getByTestId('market-install-agistack.bot');
  expect(installBtn).toBeEnabled();
  fireEvent.click(installBtn);
  expect(onInspect).toHaveBeenCalledWith('agistack.bot@0.3.6');
  await screen.findByTestId('plugin-install-review-card');

  // Open details and verify per-version 3-state disablement.
  fireEvent.click(within(card).getByRole('button', { name: 'Details' }));
  const versionsList = await screen.findByTestId('market-versions-list');
  expect(within(versionsList).getByTestId('market-version-action-0.4.0')).toBeDisabled();
  expect(within(versionsList).getByTestId('market-version-action-0.3.7')).toBeDisabled();
  expect(within(versionsList).getByTestId('market-version-action-0.3.6')).toBeEnabled();
});

it('disables unsupported plugins and excludes client-upgrade-blocked rows from Update All', () => {
  const unsupported: MarketPluginSummaryDto = {
    ...baseItem,
    id: 'agistack.dev-workspace',
    name: 'Dev Workspace',
    version: '0.3.6',
    resolution: {
      status: 'unsupported_or_unknown',
      reason: "supports profiles [desktop], current host profile is 'cloud'",
    },
  };
  render(
    <PluginMarketTab
      market={{ items: [unsupported], categories: ['developer-tools'], total: 1, page: 1, page_size: 24, warnings: [] }}
      packs={[]}
      query=""
      category="all"
      sort="relevance"
      loading={false}
      profile="cloud"
      onQueryChange={vi.fn()}
      onCategoryChange={vi.fn()}
      onSortChange={vi.fn()}
      onSearch={vi.fn()}
      onInspect={vi.fn()}
      onInstall={vi.fn()}
      onUpdate={vi.fn()}
    />,
  );
  const card = screen.getByTestId('market-card-agistack.dev-workspace');
  expect(within(card).getByTestId('market-install-agistack.dev-workspace')).toBeDisabled();

  cleanup();
  const other = { ...baseInstalled, id: 'agistack.rightbar', name: 'Rightbar', version: '0.3.4' };
  const onUpdateAll = vi.fn();
  render(
    <PluginInstalledTab
      plugins={[baseInstalled, other]}
      updates={[
        {
          plugin_id: 'agistack.bot',
          name: 'Bot',
          current_version: '0.3.6',
          latest_version: '0.3.6',
          index_id: 'agistack-github',
          source: 'market:agistack-github',
          is_major_update: false,
          signer_matches_installed: true,
          compatibility: baseInstalled.compatibility,
          available_versions: ['0.4.0', '0.3.6'],
          requires_client_upgrade: true,
          upgrade_version: '0.4.0',
          min_client_version: '0.3.0',
          min_host_version: '0.3.0',
        },
        {
          plugin_id: 'agistack.rightbar',
          name: 'Rightbar',
          current_version: '0.3.4',
          latest_version: '0.3.5',
          index_id: 'agistack-github',
          source: 'market:agistack-github',
          is_major_update: false,
          signer_matches_installed: true,
          compatibility: baseInstalled.compatibility,
          available_versions: ['0.3.5', '0.3.4'],
        },
      ]}
      access={{ can_manage_plugins: true, can_manage_grants: true }}
      onToggle={vi.fn()}
      onUpdatePermissions={vi.fn()}
      onUpdate={vi.fn()}
      onUpdateAll={onUpdateAll}
      onUninstall={vi.fn()}
    />,
  );
  // Update All counts ONLY actionable compatible updates (1, not 2).
  expect(screen.getByTestId('plugin-update-all')).toHaveTextContent('Update All (1)');
  expect(screen.getByTestId('update-upgrade-required-agistack.bot')).toBeDisabled();
  expect(screen.getByTestId('update-upgrade-required-agistack.bot')).toHaveTextContent('0.3.0');
  fireEvent.click(screen.getByTestId('plugin-update-all'));
  expect(onUpdateAll).toHaveBeenCalledWith([
    expect.objectContaining({ plugin_id: 'agistack.rightbar', latest_version: '0.3.5' }),
  ]);
});

it('preserves unversioned install_spec for bundled curated plugins without download URLs', () => {
  const curated: MarketPluginSummaryDto = {
    ...baseItem,
    id: 'agistack-plugin-json-tools',
    name: 'JSON Tools',
    version: '2.0.0',
    index_id: 'agistack-official',
    install_spec: 'agistack-plugin-json-tools',
    versions: [
      {
        version: '2.0.0',
        prerelease: false,
        engine_range: '^0.2.0',
        published_at: '2026-12-23T08:00:00Z',
        download_url: null,
        visibility: { state: 'installable', hard_blocked: false },
      },
    ],
    resolution: {
      status: 'installable',
      latest_installable_version: '2.0.0',
    },
  };
  const onInspect = vi.fn();
  render(
    <PluginMarketTab
      market={{ items: [curated], categories: ['tools'], total: 1, page: 1, page_size: 24, warnings: [] }}
      packs={[]}
      query=""
      category="all"
      sort="relevance"
      loading={false}
      profile="desktop"
      onQueryChange={vi.fn()}
      onCategoryChange={vi.fn()}
      onSortChange={vi.fn()}
      onSearch={vi.fn()}
      onInspect={onInspect}
      onInstall={vi.fn()}
      onUpdate={vi.fn()}
    />,
  );
  const card = screen.getByTestId('market-card-agistack-plugin-json-tools');
  fireEvent.click(within(card).getByTestId('market-install-agistack-plugin-json-tools'));
  expect(onInspect).toHaveBeenCalledWith('agistack-plugin-json-tools');
});
