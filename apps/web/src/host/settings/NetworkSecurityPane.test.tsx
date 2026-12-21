import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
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
