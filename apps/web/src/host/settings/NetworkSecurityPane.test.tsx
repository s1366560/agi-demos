import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { NetworkSecurityPane } from '@/host/settings/NetworkSecurityPane';
import { hostApiClient } from '@/services/hostApiClient';

import type { GlobalNetworkPolicyDto } from '@/generated/GlobalNetworkPolicyDto';

vi.mock('@/services/hostApiClient', () => ({
  hostApiClient: {
    getGlobalNetworkPolicy: vi.fn(),
    updateGlobalNetworkPolicy: vi.fn(),
    testGlobalNetworkPolicy: vi.fn(),
  },
}));

const mockedClient = vi.mocked(hostApiClient);

function makePolicy(overrides: Partial<GlobalNetworkPolicyDto> = {}): GlobalNetworkPolicyDto {
  return {
    profile: 'desktop',
    can_manage: true,
    revision: 0,
    policy: {
      mode: 'unrestricted',
      allow_loopback: true,
      allow_private_ips: true,
      allow_synthetic_dns: true,
      allow_special_ips: true,
      allow_redirects: true,
      allow_system_proxy: true,
      allowed_hosts: [],
      blocked_hosts: [],
    },
    ...overrides,
  };
}

describe('NetworkSecurityPane', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  afterEach(() => {
    cleanup();
  });

  it('loads default unrestricted policy, switches to custom on toggle, and saves', async () => {
    const initial = makePolicy();
    mockedClient.getGlobalNetworkPolicy.mockResolvedValueOnce(initial);
    mockedClient.updateGlobalNetworkPolicy.mockResolvedValueOnce(
      makePolicy({
        revision: 1,
        policy: {
          ...initial.policy,
          mode: 'custom',
          allow_private_ips: false,
          blocked_hosts: ['blocked.example.com'],
        },
      }),
    );

    const onNotify = vi.fn();
    render(<NetworkSecurityPane onNotify={onNotify} />);

    await waitFor(() => {
      expect(screen.getByTestId('network-mode-unrestricted')).toHaveAttribute('aria-checked', 'true');
    });

    expect(screen.getByTestId('network-save-btn')).toBeDisabled();

    // Toggling a granular switch automatically switches mode to custom
    fireEvent.click(screen.getByTestId('network-toggle-allow_private_ips'));
    expect(screen.getByTestId('network-mode-custom')).toHaveAttribute('aria-checked', 'true');

    fireEvent.change(screen.getByTestId('network-blocklist'), {
      target: { value: 'blocked.example.com' },
    });
    expect(screen.getByTestId('network-save-btn')).toBeEnabled();

    fireEvent.click(screen.getByTestId('network-save-btn'));
    await waitFor(() => {
      expect(mockedClient.updateGlobalNetworkPolicy).toHaveBeenCalledWith({
        revision: 0,
        policy: expect.objectContaining({
          mode: 'custom',
          allow_private_ips: false,
          blocked_hosts: ['blocked.example.com'],
        }),
      });
    });
    expect(screen.getByTestId('network-policy-saved')).toBeInTheDocument();
    expect(onNotify).toHaveBeenCalled();
  });

  it('runs the live URL policy tester against the draft policy', async () => {
    mockedClient.getGlobalNetworkPolicy.mockResolvedValueOnce(makePolicy());
    mockedClient.testGlobalNetworkPolicy.mockResolvedValueOnce({
      allowed: false,
      reason: 'SSRF_DENIED: loopback address (127.0.0.0/8)',
      resolved_addresses: [],
    });

    render(<NetworkSecurityPane />);
    await waitFor(() => {
      expect(screen.getByTestId('network-mode-strict')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByTestId('network-mode-strict'));
    fireEvent.change(screen.getByTestId('network-test-url'), {
      target: { value: 'http://127.0.0.1:11434/v1' },
    });
    fireEvent.click(screen.getByTestId('network-test-btn'));

    await waitFor(() => {
      expect(screen.getByTestId('network-test-result')).toHaveTextContent('SSRF_DENIED');
    });
  });

  it('keeps the official links specific to the market, and tests each purpose separately', async () => {
    const initial = makePolicy({ profile: 'cloud', dev_market_fake_dns: true });
    initial.policy = { ...initial.policy, mode: 'custom', allow_redirects: false, allow_system_proxy: false, allow_synthetic_dns: false,
      synthetic_dns_grants: { market: ['mirror.example.com'], web_fetch: [], mcp: [] } };
    mockedClient.getGlobalNetworkPolicy.mockResolvedValueOnce(initial);
    mockedClient.updateGlobalNetworkPolicy.mockImplementationOnce(async ({ policy }) => ({ ...initial, policy, revision: 1 }));
    mockedClient.testGlobalNetworkPolicy.mockResolvedValue({ allowed: true, reason: null, resolved_addresses: ['198.18.0.1'] });
    render(<NetworkSecurityPane />);
    expect(await screen.findByTestId('network-dev-market')).toHaveTextContent('s1366560.github.io');
    expect(screen.getByTestId('network-save-btn')).toBeDisabled();
    fireEvent.click(screen.getByTestId('network-add-official-market'));
    fireEvent.click(screen.getByTestId('network-add-official-market'));
    fireEvent.change(screen.getByTestId('network-grant-web_fetch'), { target: { value: ' docs.example.com  \n' } });
    fireEvent.change(screen.getByTestId('network-grant-mcp'), { target: { value: 'mcp.example.com' } });
    const grants = {
      market: ['mirror.example.com', 's1366560.github.io', 'github.com', 'release-assets.githubusercontent.com'],
      web_fetch: ['docs.example.com'], mcp: ['mcp.example.com'],
    };
    const policy = { ...initial.policy, synthetic_dns_grants: grants };
    const url = 'https://github.com';
    fireEvent.change(screen.getByTestId('network-test-url'), { target: { value: url } });
    for (const purpose of ['general', 'market', 'web_fetch', 'mcp']) {
      fireEvent.change(screen.getByTestId('network-test-purpose'), { target: { value: purpose } });
      expect(screen.queryByTestId('network-test-result')).toBeNull();
      fireEvent.click(screen.getByTestId('network-test-btn'));
      expect(await screen.findByTestId('network-test-result')).toHaveTextContent('198.18.0.1');
      expect(mockedClient.testGlobalNetworkPolicy).toHaveBeenLastCalledWith({ url, purpose, policy });
    }
    fireEvent.click(screen.getByTestId('network-save-btn'));
    await screen.findByTestId('network-policy-saved');
    expect(mockedClient.updateGlobalNetworkPolicy).toHaveBeenCalledWith({ revision: 0, policy });
    expect(screen.getByTestId('network-save-btn')).toBeDisabled();
    expect(screen.getByTestId('network-grant-web_fetch')).toHaveValue('docs.example.com');
  });

  it('resets Cloud to strict, removes scoped grants and discards edits', async () => {
    const initial = makePolicy({ profile: 'cloud' });
    initial.policy = { ...initial.policy, mode: 'custom', allow_redirects: false, allow_system_proxy: false, allow_synthetic_dns: false,
      synthetic_dns_grants: { market: ['mirror.example.com'], web_fetch: [], mcp: [] } };
    mockedClient.getGlobalNetworkPolicy.mockResolvedValueOnce(initial);
    mockedClient.updateGlobalNetworkPolicy.mockImplementationOnce(async ({ policy }) => ({ ...initial, policy, revision: 1 }));
    render(<NetworkSecurityPane />);
    fireEvent.click(await screen.findByTestId('network-reset-btn'));
    expect(screen.getByTestId('network-mode-strict')).toHaveAttribute('aria-checked', 'true');
    expect(screen.getByTestId('network-reset-btn')).toBeDisabled();
    fireEvent.click(screen.getByTestId('network-discard-btn'));
    expect(screen.getByTestId('network-grant-market')).toHaveValue('mirror.example.com');
    fireEvent.click(screen.getByTestId('network-reset-btn'));
    fireEvent.click(screen.getByTestId('network-save-btn'));
    await screen.findByTestId('network-policy-saved');
    const { policy } = mockedClient.updateGlobalNetworkPolicy.mock.calls[0][0];
    expect(policy.mode).toBe('strict');
    expect(policy.allow_synthetic_dns).toBe(false);
    expect(policy.synthetic_dns_grants).toBeUndefined();
  });

  it('does not submit malformed grant hosts, or enable global Fake-IP when adding market domains', async () => {
    mockedClient.getGlobalNetworkPolicy.mockResolvedValueOnce(makePolicy());
    render(<NetworkSecurityPane />);
    fireEvent.click(await screen.findByTestId('network-mode-custom'));
    expect(screen.getByTestId('network-add-official-market')).toBeDisabled();
    fireEvent.click(screen.getByTestId('network-toggle-allow_synthetic_dns'));
    for (const key of ['allow_redirects', 'allow_system_proxy']) {
      expect(screen.getByTestId('network-add-official-market')).toBeDisabled();
      fireEvent.click(screen.getByTestId('network-toggle-' + key));
    }
    const tooMany = Array.from({ length: 65 }, (_, i) => 'n' + i + '.example.org').join('\n');
    for (const invalid of ['*.example.org', 'http://example.org/path', 'example.org:443', '127.0.0.1',
      'example.org.', 'localhost', 'metadata.google.internal', '域名.example', tooMany]) {
      fireEvent.change(screen.getByTestId('network-grant-market'), { target: { value: invalid } });
      expect(screen.getByTestId('network-grant-market')).toHaveAttribute('aria-invalid', 'true');
      expect(screen.getByTestId('network-save-btn')).toBeDisabled();
    }
    fireEvent.change(screen.getByTestId('network-grant-market'), { target: { value: '' } });
    fireEvent.click(screen.getByTestId('network-add-official-market'));
    expect(screen.getByTestId('network-save-btn')).toBeEnabled();
    expect(screen.getByTestId('network-toggle-allow_synthetic_dns')).not.toBeChecked();
    for (const key of ['allow_redirects', 'allow_system_proxy', 'allow_synthetic_dns']) {
      expect(screen.getByTestId('network-toggle-' + key)).toBeDisabled();
    }
    fireEvent.click(screen.getByTestId('network-reset-btn'));
    expect(screen.getByTestId('network-mode-unrestricted')).toHaveAttribute('aria-checked', 'true');
    expect(screen.getByTestId('network-save-btn')).toBeDisabled();
  });

  it('discards a delayed result for a different purpose or URL', async () => {
    mockedClient.getGlobalNetworkPolicy.mockResolvedValueOnce(makePolicy());
    let finish!: () => void;
    mockedClient.testGlobalNetworkPolicy.mockImplementationOnce(() => new Promise(resolve => {
      finish = () => resolve({ allowed: true, reason: null, resolved_addresses: ['198.18.0.2'] });
    }));
    render(<NetworkSecurityPane />);
    fireEvent.change(await screen.findByTestId('network-test-url'), { target: { value: 'https://github.com' } });
    fireEvent.click(screen.getByTestId('network-test-btn'));
    fireEvent.change(screen.getByTestId('network-test-purpose'), { target: { value: 'market' } });
    expect(screen.getByTestId('network-test-btn')).toBeEnabled();
    await act(async () => finish());
    expect(screen.queryByTestId('network-test-result')).toBeNull();
  });

  it('never sends the policy of a read-only user and keeps grants read-only', async () => {
    const initial = makePolicy({ can_manage: false, profile: 'cloud' });
    initial.policy = { ...initial.policy, mode: 'custom', allow_synthetic_dns: false, allow_redirects: false, allow_system_proxy: false };
    mockedClient.getGlobalNetworkPolicy.mockResolvedValueOnce(initial);
    mockedClient.testGlobalNetworkPolicy.mockResolvedValueOnce({ allowed: false, reason: null, resolved_addresses: [] });
    render(<NetworkSecurityPane />);
    expect(await screen.findByTestId('network-grant-market')).toBeDisabled();
    expect(screen.getByTestId('network-add-official-market')).toBeDisabled();
    const url = 'https://github.com';
    fireEvent.change(screen.getByTestId('network-test-url'), { target: { value: url } });
    fireEvent.change(screen.getByTestId('network-test-purpose'), { target: { value: 'market' } });
    fireEvent.click(screen.getByTestId('network-test-btn'));
    await screen.findByTestId('network-test-result');
    expect(mockedClient.testGlobalNetworkPolicy).toHaveBeenCalledWith({ url, purpose: 'market', policy: null });
  });

  it('renders read-only mode when user cannot manage network policy', async () => {
    mockedClient.getGlobalNetworkPolicy.mockResolvedValueOnce(makePolicy({ can_manage: false }));
    render(<NetworkSecurityPane />);

    await waitFor(() => {
      expect(screen.getByTestId('network-policy-readonly')).toBeInTheDocument();
    });
    expect(screen.queryByTestId('network-save-btn')).not.toBeInTheDocument();
    expect(screen.getByTestId('network-toggle-allow_loopback')).toBeDisabled();
  });
});

it('keeps a read failure separate from policy values and never displays backend text', async () => {
  mockedClient.getGlobalNetworkPolicy.mockRejectedValueOnce(new Error('private backend diagnostic'));
  render(<NetworkSecurityPane />);
  const message = await screen.findByRole('alert');
  expect(message).not.toHaveTextContent('private backend diagnostic');
  expect(screen.queryByRole('radio')).toBeNull();
  mockedClient.getGlobalNetworkPolicy.mockResolvedValueOnce(makePolicy());
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  expect(await screen.findByTestId('network-save-btn')).toBeDisabled();
});
