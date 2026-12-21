import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { CuaLiveTab } from './CuaLiveTab';

describe('CuaLiveTab', () => {
  it('displays live status and invokes POST /reset when Stop / Take Over is clicked', async () => {
    const fetch = vi.fn(async (path: string, init?: RequestInit) => {
      if (path === '/status') {
        return {
          mounted: true,
          connected: true,
          mode: 'dsh_wasm_service',
          provider_name: 'cua-macos',
          platform: 'darwin',
          helper_bin: 'default',
          system_input_blocked: true,
          active_sessions: 1,
        };
      }
      if (path === '/reset' && init?.method === 'POST') {
        return { reset: true };
      }
      throw new Error(`Unexpected ${path}`);
    });
    const snapshot = { locale: 'en', sessionId: 'sess-cua' };
    const sdk = {
      pluginId: 'agistack.cua',
      routes: { fetch },
      scope: {
        getSnapshot: () => snapshot,
        subscribe: () => () => {},
      },
    } as unknown as PluginUiSdk;

    render(<CuaLiveTab sdk={sdk} />);
    await waitFor(() => expect(screen.getByText('cua-macos')).toBeTruthy());

    fireEvent.click(screen.getByTestId('cua-stop-takeover-btn'));
    await waitFor(() => {
      expect(fetch).toHaveBeenCalledWith(
        '/reset',
        expect.objectContaining({ method: 'POST', body: JSON.stringify({ session_id: 'sess-cua' }) }),
      );
      expect(screen.getByRole('status')).toBeTruthy();
    });
  });
});
