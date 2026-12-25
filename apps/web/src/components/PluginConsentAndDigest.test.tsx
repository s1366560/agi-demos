// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react';

import { LocalBuildInfo } from './LocalMarketInfo';
import { PluginInstalledTab } from './PluginInstalledTab';
import { PluginInstallReview } from './PluginInstallReview';
import { PluginMarketTab } from './PluginMarketTab';
import { PluginsPanel } from './PluginsPanel';
import { admin, mockPluginPanel, sampleInspection, sampleMarket, sampleOverview } from './PluginsPanel.fixtures';
import { localeRuntime } from '@/i18n/localeRuntime';
import { hostApiClient } from '@/services/hostApiClient';
import { HttpError } from '@/services/httpBase';
import type { InstalledPluginDto } from '@/generated/InstalledPluginDto';
import type { MarketPluginSummaryDto } from '@/generated/MarketPluginSummaryDto';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';

const FULL_SHA = 'abcdef0123456789'.repeat(4);
const LONG_KEY = 'ed25519-publisher-key-9876543210';

const firstInstallInspect: PluginInspectDto = {
  ...sampleInspection,
  id: 'demo.consent',
  name: 'Consent Demo',
  version: '1.0.0',
  trusted: true,
  signer_key_id: LONG_KEY,
  package_sha256: FULL_SHA,
  installed: false,
  installed_version: null,
  permissions_required: ['storage:kv:self', 'route:register:/status'],
  permissions_optional: ['llm:use'],
  entries_valid: true,
  entry_error: null,
};

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  localeRuntime.setLocale('en');
});

describe('Track A: First-install permission disclosure, invalid entry alerts, and SHA-256 clarity', () => {
  it('lists all required and optional permissions on first install and discloses verified package SHA-256', () => {
    render(
      <PluginInstallReview
        spec="demo.consent@1.0.0"
        report={firstInstallInspect}
        profile="desktop"
        mode="install"
        canManageGrants
        onInstall={vi.fn()}
      />,
    );

    const summary = screen.getByTestId('install-permissions-summary');
    expect(summary).toHaveTextContent('Required permissions (2)');
    expect(summary).toHaveTextContent('Optional permissions (1)');
    const listItems = within(summary).getAllByRole('listitem');
    expect(listItems.map((el) => el.textContent)).toEqual([
      'storage:kv:self',
      'route:register:/status',
      'llm:use',
    ]);
    expect(screen.getByText(new RegExp(`Verified package SHA-256\\s+${FULL_SHA}`))).toBeInTheDocument();

    act(() => localeRuntime.setLocale('zh-CN'));
    expect(summary).toHaveTextContent('必需权限（2）');
    expect(summary).toHaveTextContent('可选权限（1）');
    expect(screen.getByText(new RegExp(`已校验插件包 SHA-256\\s+${FULL_SHA}`))).toBeInTheDocument();
  });

  it('shows a clear no-permissions note on first install when none are declared and omits summary on updates', () => {
    const { rerender } = render(
      <PluginInstallReview
        spec="demo.none@1.0.0"
        report={{
          ...firstInstallInspect,
          permissions_required: [],
          permissions_optional: [],
        }}
        profile="desktop"
        mode="install"
        onInstall={vi.fn()}
      />,
    );

    expect(screen.getByTestId('install-permissions-summary')).toHaveTextContent(
      'No host permissions requested.',
    );

    rerender(
      <PluginInstallReview
        spec="demo.none@1.1.0"
        report={{
          ...firstInstallInspect,
          installed: true,
          installed_version: '1.0.0',
          version: '1.1.0',
        }}
        profile="desktop"
        mode="update"
        onInstall={vi.fn()}
        onUpdate={vi.fn()}
      />,
    );
    expect(screen.queryByTestId('install-permissions-summary')).toBeNull();
  });

  it('renders an explicit alert and disables install when package entries are invalid', () => {
    render(
      <PluginInstallReview
        spec="demo.broken@1.0.0"
        report={{
          ...firstInstallInspect,
          entries_valid: false,
          entry_error: 'missing wasm entry',
        }}
        profile="desktop"
        mode="install"
        onInstall={vi.fn()}
      />,
    );

    const alert = screen.getByTestId('plugin-entry-invalid-alert');
    expect(alert).toHaveAttribute('role', 'alert');
    expect(alert).toHaveTextContent(/Package entries failed validation/i);
    expect(screen.getByTestId('plugin-confirm-install')).toBeDisabled();
  });

  it('renders collapsible required and optional permissions in Market Details using native details/summary', async () => {
    const onInspect = vi.fn().mockResolvedValue(firstInstallInspect);
    render(
      <PluginMarketTab
        market={{ ...sampleMarket, items: [sampleMarket.items[0]!] }}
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

    const card = screen.getByTestId('market-card-agistack-plugin-text-metrics');
    fireEvent.click(within(card).getByRole('button', { name: 'Details' }));

    const details = await screen.findByTestId('plugin-detail-permissions');
    expect(details.tagName).toBe('DETAILS');
    expect(details.firstElementChild?.tagName).toBe('SUMMARY');
    expect(details.firstElementChild).toHaveTextContent('Required permissions (2)');
    expect(details).toHaveTextContent('Optional permissions (1)');
    expect(details).toHaveTextContent('storage:kv:self');
    expect(details).toHaveTextContent('route:register:/status');
    expect(details).toHaveTextContent('llm:use');

    cleanup();
    const onInspectOptionalOnly = vi.fn().mockResolvedValue({
      ...firstInstallInspect,
      permissions_required: [],
      permissions_optional: ['llm:use'],
    });
    render(
      <PluginMarketTab
        market={{ ...sampleMarket, items: [sampleMarket.items[0]!] }}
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
        onInspect={onInspectOptionalOnly}
        onInstall={vi.fn()}
        onUpdate={vi.fn()}
      />,
    );
    const optCard = screen.getByTestId('market-card-agistack-plugin-text-metrics');
    fireEvent.click(within(optCard).getByRole('button', { name: 'Details' }));
    const optDetails = await screen.findByTestId('plugin-detail-permissions');
    expect(optDetails.firstElementChild).toHaveTextContent('Optional permissions (1)');
    expect(optDetails).toHaveTextContent('llm:use');
  });

  it('labels Package SHA-256 and Artifact SHA-256 unambiguously with ellipsis on truncated digests', () => {
    const marketItem: MarketPluginSummaryDto = {
      ...sampleMarket.items[0]!,
      version: '1.1.0',
      versions: [
        {
          version: '1.1.0',
          prerelease: false,
          engine_range: '^0.2.0',
          published_at: '2026-12-23T09:00:00Z',
          download_url: 'https://example.org/demo.agipkg',
          sha256: FULL_SHA,
          signer_key_id: LONG_KEY,
        },
      ],
    };

    const { unmount } = render(<LocalBuildInfo item={marketItem} />);
    expect(screen.getByText('Package SHA-256')).toBeInTheDocument();
    expect(screen.getByTitle(FULL_SHA)).toHaveTextContent(`${FULL_SHA.slice(0, 16)}…`);
    expect(screen.getByTitle(LONG_KEY)).toHaveTextContent(`${LONG_KEY.slice(0, 16)}…`);

    act(() => localeRuntime.setLocale('zh-CN'));
    expect(screen.getByText('插件包 SHA-256')).toBeInTheDocument();
    unmount();

    act(() => localeRuntime.setLocale('en'));
    const installedWithRelease: InstalledPluginDto = {
      ...sampleOverview.plugins[0]!,
      release: {
        revision: 'rev-1',
        artifact: FULL_SHA,
        previous_artifact: null,
        unavailable_optional: [],
      },
    };
    render(
      <PluginInstalledTab
        plugins={[installedWithRelease]}
        access={admin}
        onToggle={vi.fn()}
        onUpdatePermissions={vi.fn()}
        onUpdate={vi.fn()}
        onUninstall={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByTestId(`details-${installedWithRelease.id}`));
    expect(screen.getByText(/Artifact SHA-256/)).toBeInTheDocument();
    expect(screen.getByTitle(FULL_SHA)).toHaveTextContent(`${FULL_SHA.slice(0, 12)}…`);

    act(() => localeRuntime.setLocale('zh-CN'));
    expect(screen.getByText(/制品 SHA-256/)).toBeInTheDocument();
  });

  it('surfaces explicit permission-denied (403) and rejected (400/409) notices on install failure while preserving C3 authoritative codes', async () => {
    mockPluginPanel();
    vi.spyOn(hostApiClient, 'inspectPlugin').mockResolvedValue(firstInstallInspect);
    const installSpy = vi
      .spyOn(hostApiClient, 'installPlugin')
      .mockRejectedValueOnce(new HttpError(403, JSON.stringify({ error: 'forbidden' })))
      .mockRejectedValueOnce(new HttpError(409, JSON.stringify({ error: 'already staged' })))
      .mockRejectedValueOnce(
        new HttpError(
          400,
          JSON.stringify({
            error: "ERR_CLIENT_UPGRADE_REQUIRED: requires contract '^2.0.0'",
          }),
        ),
      );

    render(<PluginsPanel access={admin} navigation={{ tab: 'custom', select: vi.fn() }} />);
    const input = await screen.findByLabelText('Custom plugin spec or local path');
    fireEvent.change(input, { target: { value: 'demo.consent@1.0.0' } });
    fireEvent.click(screen.getByRole('button', { name: 'Preflight Inspect' }));

    const confirmBtn = await screen.findByTestId('plugin-confirm-install');

    await act(async () => {
      fireEvent.click(confirmBtn);
    });
    expect(await screen.findByRole('alert')).toHaveTextContent(/Permission denied: plugin installation was rejected/i);

    await act(async () => {
      fireEvent.click(confirmBtn);
    });
    expect(await screen.findByRole('alert')).toHaveTextContent(/Plugin installation was rejected by the host/i);

    await act(async () => {
      fireEvent.click(confirmBtn);
    });
    expect(await screen.findByRole('alert')).toHaveTextContent(/Client\/Host upgrade required/i);
    expect(installSpy).toHaveBeenCalledTimes(3);
  });
});
