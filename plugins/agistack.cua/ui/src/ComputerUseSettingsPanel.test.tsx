import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

import { ComputerUseSettingsPanel } from './ComputerUseSettingsPanel';

function makeMockSdk(overrides?: {
  platform?: string;
  blocked?: boolean;
}) {
  const platform = overrides?.platform ?? 'darwin';
  let blocked = overrides?.blocked ?? true;
  let grants = [
    {
      id: 'com.apple.Notes',
      app_name: 'Notes',
      executable_path: '/Applications/Notes.app',
      icon_target: '/Applications/Notes.app',
      decision: 'always_allow' as const,
      updated_at_ms: 1700000000000,
    },
  ];
  let refusals = [
    {
      id: 'com.apple.Mail',
      app_name: 'Mail',
      executable_path: '/Applications/Mail.app',
      icon_target: null,
      decision: 'always_deny' as const,
      updated_at_ms: 1700000000000,
    },
  ];

  const fetch = vi.fn(async (path: string, init?: RequestInit): Promise<unknown> => {
    const method = (init?.method ?? 'GET').toUpperCase();
    const body = typeof init?.body === 'string' ? JSON.parse(init.body) : undefined;
    if (method === 'GET') {
      switch (path) {
        case '/status':
          return {
            mounted: true,
            connected: true,
            mode: 'dsh_wasm_service',
            provider_name: platform === 'darwin' ? 'cua-macos' : 'cua-windows',
            platform,
            helper_bin: 'default',
            system_input_blocked: blocked,
            active_sessions: 1,
          };
        case '/access/system':
          return {
            platform,
            accessibility: 'granted',
            screen_recording: 'denied',
            desktop_locked: platform === 'windows' ? false : null,
            capture_available: platform === 'windows' ? true : null,
            elevated: platform === 'windows' ? false : null,
            helper_available: true,
            helper_error: null,
            recovery_guidance: null,
            responsible_process: {
              name: 'AgiStack Helper',
              path: '/Applications/AgiStack.app',
              bundle_id: 'ai.agistack.desktop',
              pid: 1234,
              parent_pid: 1,
            },
          };
        case '/access/applications':
          return { grants, refusals, persistence_available: true };
        case '/access/icons':
          return {};
        case '/access/system-input':
          return { blocked, writable: true, supported: true };
        default:
          throw new Error(`Unexpected GET ${path}`);
      }
    }
    if (path === '/access/system-input') {
      blocked = (body as { blocked: boolean }).blocked;
      return { blocked, writable: true, supported: true };
    }
    if (path === '/access/revoke') {
      const id = (body as { id: string }).id;
      grants = grants.filter((g) => g.id !== id);
      return { revoked: true, id };
    }
    if (path === '/access/retry-approval') {
      const id = (body as { id: string }).id;
      refusals = refusals.filter((r) => r.id !== id);
      return { cleared: true, id };
    }
    if (path === '/access/request-permission') {
      return fetch('/access/system');
    }
    return { opened: true };
  });

  const snapshot = {
    locale: 'en',
    capabilityGeneration: 1,
    sessionId: null,
    theme: 'dark',
  };
  const sdk = {
    pluginId: 'agistack.cua',
    routes: { fetch },
    scope: {
      getSnapshot: () => snapshot,
      subscribe: () => () => {},
    },
  } as unknown as PluginUiSdk;

  return { sdk, fetch };
}

describe('ComputerUseSettingsPanel', () => {
  it('renders macOS system permissions, toggles system input, and revokes/retries app decisions', async () => {
    const { sdk, fetch } = makeMockSdk({ platform: 'darwin', blocked: true });
    render(<ComputerUseSettingsPanel sdk={sdk} />);

    await waitFor(() => {
      expect(screen.getByTestId('cua-perm-accessibility')).toBeTruthy();
      expect(screen.getByTestId('cua-perm-screen_recording')).toBeTruthy();
      expect(screen.getByTestId('cua-app-row-com.apple.Notes')).toBeTruthy();
      expect(screen.getByTestId('cua-app-row-com.apple.Mail')).toBeTruthy();
    });

    const toggle = screen.getByTestId('cua-system-input-toggle') as HTMLInputElement;
    expect(toggle.checked).toBe(false);
    fireEvent.click(toggle);
    await waitFor(() => {
      expect(fetch).toHaveBeenCalledWith(
        '/access/system-input',
        expect.objectContaining({ method: 'POST', body: JSON.stringify({ blocked: false }) }),
      );
      expect(toggle.checked).toBe(true);
    });

    fireEvent.click(screen.getByTestId('cua-ask-again-com.apple.Notes'));
    await waitFor(() => {
      expect(fetch).toHaveBeenCalledWith(
        '/access/revoke',
        expect.objectContaining({ method: 'POST', body: JSON.stringify({ id: 'com.apple.Notes' }) }),
      );
    });

    fireEvent.click(screen.getByTestId('cua-ask-again-com.apple.Mail'));
    await waitFor(() => {
      expect(fetch).toHaveBeenCalledWith(
        '/access/retry-approval',
        expect.objectContaining({ method: 'POST', body: JSON.stringify({ id: 'com.apple.Mail' }) }),
      );
    });
  });

  it('renders Windows guidance layout when platform is windows', async () => {
    const { sdk } = makeMockSdk({ platform: 'windows' });
    render(<ComputerUseSettingsPanel sdk={sdk} />);

    await waitFor(() => {
      expect(screen.getByTestId('cua-windows-guidance')).toBeTruthy();
    });
    expect(screen.queryByTestId('cua-perm-accessibility')).toBeNull();
  });
});
