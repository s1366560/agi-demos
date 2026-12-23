import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { createPluginUiSdk } from '@/host/PluginUiSdk';
import { SandboxIframeHost } from '@/host/SandboxIframeHost';
import { localeRuntime } from '@/i18n/localeRuntime';
import { hostApiClient } from '@/services/hostApiClient';
import { setHostAuthToken } from '@/services/httpBase';
import { themeRuntime } from '@/theme/themeRuntime';

describe('SandboxIframeHost cloud JWT asset-ticket auth', () => {
  beforeEach(() => {
    themeRuntime.resetDefaults();
    localeRuntime.setLocale('en');
    setHostAuthToken(null);
  });

  afterEach(() => {
    setHostAuthToken(null);
    cleanup();
    vi.restoreAllMocks();
  });

  it('mints a scoped asset ticket before mounting the iframe when cloud JWT auth is active', async () => {
    setHostAuthToken('cloud-jwt-token-test');
    let resolveMint!: () => void;
    const mintPromise = new Promise<void>((resolve) => {
      resolveMint = resolve;
    });
    const mintSpy = vi
      .spyOn(hostApiClient, 'mintPluginAssetTicket')
      .mockReturnValue(mintPromise);

    const sdk = createPluginUiSdk('demo.sandbox', {
      getPrincipal: () => null,
      navigate: vi.fn(),
      notify: vi.fn(),
    });

    const { container } = render(
      <SandboxIframeHost
        pluginId="demo.sandbox"
        title="JSON Tools"
        assetUrl="/api/v1/plugins/demo.sandbox/assets/ui/index.html"
        sdk={sdk}
      />,
    );

    // Must not mount iframe before ticket cookie is minted (avoids 401 inside iframe).
    expect(mintSpy).toHaveBeenCalledTimes(1);
    expect(mintSpy).toHaveBeenCalledWith('demo.sandbox', expect.any(AbortSignal));
    expect(container.querySelector('iframe')).toBeNull();

    resolveMint();
    await waitFor(() => {
      const iframe = container.querySelector('iframe');
      expect(iframe).not.toBeNull();
      expect(iframe?.getAttribute('src')).toBe(
        '/api/v1/plugins/demo.sandbox/assets/ui/index.html',
      );
      expect(iframe?.getAttribute('sandbox')).toBe('allow-scripts');
    });
  });

  it('shows a retryable error state if asset-ticket minting fails and mounts after retry succeeds', async () => {
    setHostAuthToken('cloud-jwt-token-test');
    const mintSpy = vi
      .spyOn(hostApiClient, 'mintPluginAssetTicket')
      .mockRejectedValueOnce(new Error('network error'))
      .mockResolvedValueOnce(undefined);

    const sdk = createPluginUiSdk('demo.sandbox', {
      getPrincipal: () => null,
      navigate: vi.fn(),
      notify: vi.fn(),
    });

    const { container } = render(
      <SandboxIframeHost
        pluginId="demo.sandbox"
        title="JSON Tools"
        assetUrl="/api/v1/plugins/demo.sandbox/assets/ui/index.html"
        sdk={sdk}
      />,
    );

    const retryBtn = await screen.findByRole('button', { name: /retry/i });
    expect(container.querySelector('iframe')).toBeNull();

    fireEvent.click(retryBtn);
    await waitFor(() => {
      expect(mintSpy).toHaveBeenCalledTimes(2);
      expect(container.querySelector('iframe')).not.toBeNull();
    });
  });
});
