// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';

import { marketIssue } from './marketIssues';
import { PluginInstalledTab } from './PluginInstalledTab';
import { PluginInstallReview } from './PluginInstallReview';
import { PluginMarketTab } from './PluginMarketTab';
import { PluginsPanel } from './PluginsPanel';
import { admin, mockPluginPanel, sampleInspection, sampleOverview } from './PluginsPanel.fixtures';
import { hostApiClient } from '@/services/hostApiClient';
import { HttpError } from '@/services/httpBase';
import type { InstalledPluginDto } from '@/generated/InstalledPluginDto';
import type { MarketPluginSummaryDto } from '@/generated/MarketPluginSummaryDto';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';
import type { PluginUpdateCandidateDto } from '@/generated/PluginUpdateCandidateDto';

const SHA_036 = 'a'.repeat(64);
const SIGNER = '59bd41e38fbcfd96a988853575e5a3e8';

const installedBot037: InstalledPluginDto = {
  ...sampleOverview.plugins[0],
  id: 'agistack.bot',
  name: 'Bot',
  version: '0.3.7',
  description: 'Bot plugin',
  kind: 'wasm_module',
  state: 'active',
  enabled: true,
  source: 'market:agistack-github',
  can_uninstall: true,
  permissions_required: ['host_service:bot'],
  permissions_optional: [],
  permissions_granted: ['host_service:bot'],
  release: undefined,
};

const botInspect036: PluginInspectDto = {
  ...sampleInspection,
  id: 'agistack.bot',
  name: 'Bot',
  version: '0.3.6',
  description: 'Bot plugin',
  kind: 'wasm_module',
  permissions_required: ['host_service:bot'],
  permissions_optional: [],
  entries_valid: true,
  entry_error: null,
  compatibility: {
    ...sampleInspection.compatibility,
    state: 'compatible',
    reason: null,
  },
  installed: true,
  installed_version: '0.3.7',
  added_permissions: [],
  removed_permissions: [],
  trusted: true,
  requires_publisher_trust: true,
  signer_key_id: SIGNER,
  package_sha256: SHA_036,
  update_review: undefined,
};

const upgradeBlockedCandidate: PluginUpdateCandidateDto = {
  plugin_id: 'agistack.bot',
  name: 'Bot',
  current_version: '0.3.7',
  latest_version: '0.3.7',
  index_id: 'agistack-github',
  source: 'market:agistack-github',
  is_major_update: false,
  signer_matches_installed: true,
  compatibility: installedBot037.compatibility,
  available_versions: ['0.4.0', '0.3.7', '0.3.6'],
  requires_client_upgrade: true,
  upgrade_version: '0.4.0',
  min_client_version: '0.3.0',
  min_host_version: '0.3.0',
};

const botMarketItem: MarketPluginSummaryDto = {
  id: 'agistack.bot',
  name: 'Bot',
  version: '0.3.7',
  description: 'Bot plugin',
  author: 'AGI Stack',
  category: 'automation',
  kind: 'wasm_module',
  keywords: ['bot'],
  index_id: 'agistack-github',
  engine_range: '^0.2.0',
  platforms: ['*'],
  stars: 10,
  forks: 2,
  homepage: null,
  repository: null,
  icon_url: null,
  updated_at: '2026-12-23T09:00:00Z',
  install_spec: 'agistack.bot',
  installed: true,
  installed_version: '0.3.7',
  update_available: false,
  compatibility: installedBot037.compatibility,
  versions: [
    {
      version: '0.4.0',
      prerelease: false,
      engine_range: '^0.2.0',
      published_at: '2026-12-23T10:02:55Z',
      download_url: 'https://example.org/agistack.bot-0.4.0.agipkg',
      visibility: {
        state: 'requires_upgrade',
        min_client_version: '0.3.0',
        min_host_version: '0.3.0',
        hard_blocked: true,
      },
    },
    {
      version: '0.3.7',
      prerelease: false,
      engine_range: '^0.2.0',
      published_at: '2026-12-22T09:00:00Z',
      download_url: 'https://example.org/agistack.bot-0.3.7.agipkg',
      visibility: { state: 'installable', hard_blocked: false },
    },
    {
      version: '0.3.6',
      prerelease: false,
      engine_range: '^0.2.0',
      published_at: '2026-12-21T09:00:00Z',
      download_url: 'https://example.org/agistack.bot-0.3.6.agipkg',
      visibility: { state: 'installable', hard_blocked: false },
    },
  ],
  resolution: {
    status: 'update_requires_upgrade',
    latest_installable_version: '0.3.7',
    latest_visible_requires_upgrade_version: '0.4.0',
    min_client_version: '0.3.0',
    min_host_version: '0.3.0',
  },
};

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  delete (window as { agistackDesktop?: unknown }).agistackDesktop;
});

describe('C3-fix: Custom Install authoritative rejection messages (P2-1)', () => {
  it('extracts specific client-upgrade, unsupported-env, downgrade, and trust codes while stripping secret URLs', () => {
    const upgradeErr = new HttpError(
      400,
      JSON.stringify({
        error: "ERR_CLIENT_UPGRADE_REQUIRED: incompatible guest service contract for 'bot' (requires ^2.1.0) from https://secret.example/pkg.agipkg?token=abc",
      }),
    );
    const parsedUpgrade = marketIssue(upgradeErr);
    expect(parsedUpgrade?.key).toBe('plugin.error.clientUpgradeRequired');
    expect(parsedUpgrade?.detail).toContain('bot');
    expect(parsedUpgrade?.detail).not.toContain('token=abc');

    const envErr = new HttpError(
      400,
      JSON.stringify({
        error: "ERR_UNSUPPORTED_ENVIRONMENT: plugin 'agistack.cua' v0.3.0 does not ship a signed MCP program for target 'linux-aarch64'",
      }),
    );
    const parsedEnv = marketIssue(envErr);
    expect(parsedEnv?.key).toBe('plugin.error.unsupportedEnvironment');
    expect(parsedEnv?.detail).toContain('linux-aarch64');

    const downgradeErr = new HttpError(
      400,
      JSON.stringify({ error: "version downgrade rejected for 'agistack.bot': v0.3.7 -> v0.3.6" }),
    );
    expect(marketIssue(downgradeErr)?.key).toBe('plugin.error.downgradeRejected');

    const trustErr = new HttpError(
      400,
      JSON.stringify({ error: 'update requires trusted signed packages' }),
    );
    expect(marketIssue(trustErr)?.key).toBe('plugin.error.untrustedPackage');
  });

  it('displays specific upgrade-required alert in Custom Install tab instead of generic reviewAction', async () => {
    mockPluginPanel();
    vi.spyOn(hostApiClient, 'getPluginsOverview').mockResolvedValue({
      ...sampleOverview,
      patchRevision: 1,
      plugins: [installedBot037],
      tasks: [],
    });
    vi.spyOn(hostApiClient, 'inspectPlugin').mockRejectedValueOnce(
      new HttpError(
        400,
        JSON.stringify({ error: "ERR_CLIENT_UPGRADE_REQUIRED: incompatible guest service contract for 'bot' (^2.1.0)" }),
      ),
    );

    render(
      <PluginsPanel
        access={admin}
        navigation={{ tab: 'custom', select: vi.fn() }}
      />,
    );
    const input = await screen.findByLabelText('Custom plugin spec or local path');
    fireEvent.change(input, { target: { value: 'agistack.bot@0.4.0' } });
    fireEvent.click(screen.getByRole('button', { name: 'Preflight Inspect' }));

    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent(/Client\/Host upgrade required/i);
    expect(alert).toHaveTextContent(/bot/i);
    expect(alert).not.toHaveTextContent(/Review the details and try again/i);
  });
});

describe('C3-fix: Installed Advanced Update guard when update_requires_upgrade (P2-2)', () => {
  it('disables Advanced Update button in PluginInstalledTab when client upgrade is required', () => {
    const onUpdate = vi.fn();
    render(
      <PluginInstalledTab
        plugins={[installedBot037]}
        updates={[upgradeBlockedCandidate]}
        access={admin}
        onToggle={vi.fn()}
        onUpdatePermissions={vi.fn()}
        onUpdate={onUpdate}
        onUninstall={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByTestId('details-agistack.bot'));
    fireEvent.click(screen.getByText('Advanced'));
    const advBtn = screen.getByTestId('advanced-update-agistack.bot');
    expect(advBtn).toBeDisabled();
    fireEvent.click(advBtn);
    expect(onUpdate).not.toHaveBeenCalled();
  });

  it('prevents PluginsPanel Advanced Update from opening a same-version review before Check Updates', async () => {
    mockPluginPanel();
    vi.spyOn(hostApiClient, 'getPluginsOverview').mockResolvedValue({
      ...sampleOverview,
      patchRevision: 1,
      plugins: [installedBot037],
      tasks: [],
    });
    vi.spyOn(hostApiClient, 'checkPluginUpdates').mockResolvedValue([upgradeBlockedCandidate]);
    const inspectSpy = vi.spyOn(hostApiClient, 'inspectPlugin');

    render(<PluginsPanel access={admin} />);
    fireEvent.click(await screen.findByTestId('details-agistack.bot'));
    fireEvent.click(screen.getByText('Advanced'));
    const advBtn = screen.getByTestId('advanced-update-agistack.bot');
    await waitFor(() => expect(advBtn).toBeEnabled());
    await act(async () => {
      fireEvent.click(advBtn);
    });

    expect(hostApiClient.checkPluginUpdates).toHaveBeenCalledWith(true);
    expect(inspectSpy).not.toHaveBeenCalled();
    expect(screen.queryByTestId('installed-update-review-card')).toBeNull();
    expect(screen.getByTestId('update-upgrade-required-agistack.bot')).toBeDisabled();
  });
});

describe('C3-fix: Explicit Market Details downgrade confirmation & gate preservation (P2-3)', () => {
  it('requires explicit downgrade checkbox and sends allow_downgrade=true with expected_sha256', async () => {
    const onUpdate = vi.fn().mockResolvedValue(undefined);
    render(
      <PluginInstallReview
        spec="agistack.bot@0.3.6"
        report={botInspect036}
        profile="desktop"
        mode="update"
        canManageGrants
        installedPlugins={[installedBot037]}
        onInstall={vi.fn()}
        onUpdate={onUpdate}
      />,
    );
    const submit = screen.getByTestId('plugin-confirm-install');
    const confirmBox = screen.getByTestId('plugin-downgrade-confirm');
    expect(confirmBox).not.toBeChecked();
    expect(submit).toBeDisabled();

    fireEvent.click(confirmBox);
    expect(submit).toBeEnabled();
    await act(async () => {
      fireEvent.click(submit);
    });
    expect(onUpdate).toHaveBeenCalledWith(
      'agistack.bot',
      expect.objectContaining({
        target_version: '0.3.6',
        allow_downgrade: true,
        expected_sha256: SHA_036,
        allow_incompatible: false,
        accept_risk: false,
      }),
    );
  });

  it('blocks downgrade when older version requests ungranted added permissions or fails publisher trust', () => {
    const onUpdate = vi.fn();
    render(
      <PluginInstallReview
        spec="agistack.bot@0.3.6"
        report={{
          ...botInspect036,
          permissions_required: ['host_service:bot', 'fs:write'],
          added_permissions: ['fs:write'],
        }}
        profile="desktop"
        mode="update"
        canManageGrants
        installedPlugins={[installedBot037]}
        onInstall={vi.fn()}
        onUpdate={onUpdate}
      />,
    );
    expect(screen.getByTestId('downgrade-perms-blocked')).toBeInTheDocument();
    expect(screen.getByTestId('plugin-confirm-install')).toBeDisabled();

    cleanup();
    render(
      <PluginInstallReview
        spec="agistack.bot@0.3.6"
        report={{ ...botInspect036, trusted: false, signer_key_id: null }}
        profile="cloud"
        mode="update"
        canManageGrants
        installedPlugins={[installedBot037]}
        onInstall={vi.fn()}
        onUpdate={onUpdate}
      />,
    );
    fireEvent.click(screen.getByTestId('plugin-downgrade-confirm'));
    expect(screen.getByTestId('plugin-confirm-install')).toBeDisabled();
  });

  it('allows downgrade when a newly required permission is already present in effective grants', async () => {
    const onUpdate = vi.fn().mockResolvedValue(undefined);
    const installedWithOptionalGrant: InstalledPluginDto = {
      ...installedBot037,
      permissions_optional: ['fs:read'],
      permissions_granted: ['host_service:bot', 'fs:read'],
    };
    render(
      <PluginInstallReview
        spec="agistack.bot@0.3.6"
        report={{
          ...botInspect036,
          permissions_required: ['host_service:bot', 'fs:read'],
          added_permissions: ['fs:read'],
        }}
        profile="desktop"
        mode="update"
        canManageGrants
        installedPlugins={[installedWithOptionalGrant]}
        onInstall={vi.fn()}
        onUpdate={onUpdate}
      />,
    );
    expect(screen.queryByTestId('downgrade-perms-blocked')).toBeNull();
    const confirmBox = screen.getByTestId('plugin-downgrade-confirm');
    fireEvent.click(confirmBox);
    const submit = screen.getByTestId('plugin-confirm-install');
    expect(submit).toBeEnabled();
    await act(async () => {
      fireEvent.click(submit);
    });
    expect(onUpdate).toHaveBeenCalledWith(
      'agistack.bot',
      expect.objectContaining({ target_version: '0.3.6', allow_downgrade: true, expected_sha256: SHA_036 }),
    );
  });

  it('disables the already-installed version in online Market Details while allowing Switch to older compatible version', async () => {
    const onInspect = vi.fn().mockResolvedValue(botInspect036);
    render(
      <PluginMarketTab
        market={{ items: [botMarketItem], categories: ['automation'], total: 1, page: 1, page_size: 24, warnings: [] }}
        packs={[]}
        query=""
        category="all"
        sort="relevance"
        loading={false}
        profile="desktop"
        installedPlugins={[installedBot037]}
        onQueryChange={vi.fn()}
        onCategoryChange={vi.fn()}
        onSortChange={vi.fn()}
        onSearch={vi.fn()}
        onListVersions={vi.fn().mockResolvedValue(botMarketItem.versions)}
        onInspect={onInspect}
        onInstall={vi.fn()}
        onUpdate={vi.fn()}
      />,
    );
    const card = screen.getByTestId('market-card-agistack.bot');
    fireEvent.click(within(card).getByRole('button', { name: 'Details' }));
    const list = await screen.findByTestId('market-versions-list');
    expect(within(list).getByTestId('market-version-action-0.4.0')).toBeDisabled();
    expect(within(list).getByTestId('market-version-action-0.3.7')).toBeDisabled();
    expect(within(list).getByTestId('market-version-action-0.3.6')).toBeEnabled();
  });
});

describe('C3-fix: Installed & Web upgrade guidance (P3-1)', () => {
  it('shows Desktop update CTA on Desktop and Web upgrade guidance on Web in both Installed and Market tabs', () => {
    const checkForUpdates = vi.fn().mockResolvedValue(undefined);
    (window as { agistackDesktop?: unknown }).agistackDesktop = { updater: { checkForUpdates } };

    render(
      <PluginInstalledTab
        plugins={[installedBot037]}
        updates={[upgradeBlockedCandidate]}
        access={admin}
        onToggle={vi.fn()}
        onUpdatePermissions={vi.fn()}
        onUpdate={vi.fn()}
        onUninstall={vi.fn()}
      />,
    );
    const cta = screen.getByTestId('installed-client-upgrade-agistack.bot');
    fireEvent.click(cta);
    expect(checkForUpdates).toHaveBeenCalledTimes(1);

    cleanup();
    delete (window as { agistackDesktop?: unknown }).agistackDesktop;

    render(
      <PluginInstalledTab
        plugins={[installedBot037]}
        updates={[upgradeBlockedCandidate]}
        access={admin}
        onToggle={vi.fn()}
        onUpdatePermissions={vi.fn()}
        onUpdate={vi.fn()}
        onUninstall={vi.fn()}
      />,
    );
    expect(screen.queryByTestId('installed-client-upgrade-agistack.bot')).toBeNull();
    expect(screen.getByTestId('installed-upgrade-guidance-agistack.bot')).toHaveTextContent('0.3.0');

    cleanup();
    render(
      <PluginMarketTab
        market={{ items: [botMarketItem], categories: ['automation'], total: 1, page: 1, page_size: 24, warnings: [] }}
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
    expect(screen.queryByTestId('market-client-upgrade-agistack.bot')).toBeNull();
    expect(screen.getByTestId('market-web-upgrade-guidance-agistack.bot')).toHaveTextContent('0.3.0');
  });
});
