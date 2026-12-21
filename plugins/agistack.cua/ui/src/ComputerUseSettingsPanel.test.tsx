import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { PluginUiSdk, PluginNotice } from '@agistack/plugin-ui-sdk';
import type { CuaApplicationGrantDto } from '@agistack/cua-contracts/generated/CuaApplicationGrantDto';

import { ComputerUseSettingsPanel } from './ComputerUseSettingsPanel';

function makeMockSdk(overrides?: {
  platform?: string;
  blocked?: boolean;
  persistence?: boolean;
  decisionError?: string;
  supportsSystemInput?: boolean;
  helperAvailable?: boolean;
  recoveryGuidance?: string;
  inputError?: string;
}) {
  const platform = overrides?.platform ?? 'darwin';
  let blocked = overrides?.blocked ?? true;
  let grants: CuaApplicationGrantDto[] = [
    {
      id: 'com.apple.Notes',
      app_name: 'Notes',
      executable_path: '/Applications/Notes.app',
      icon_target: '/Applications/Notes.app',
      decision: 'always_allow' as const,
      updated_at_ms: 1700000000000,
    },
  ];
  let refusals: CuaApplicationGrantDto[] = [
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
            helper_available: overrides?.helperAvailable ?? true,
            supports_system_input: overrides?.supportsSystemInput ?? true,
            helper_error: overrides?.helperAvailable === false ? 'No desktop helper' : null,
            recovery_guidance: overrides?.recoveryGuidance ?? null,
            responsible_process: {
              name: 'AgiStack Helper',
              path: '/Applications/AgiStack.app',
              bundle_id: 'ai.agistack.desktop',
              pid: 1234,
              parent_pid: 1,
            },
          };
        case '/access/applications':
          return { grants, refusals, persistence_available: overrides?.persistence ?? true };
        case '/access/icons':
          return {};
        case '/access/system-input':
          if (overrides?.inputError) throw new Error(overrides.inputError);
          return { blocked, writable: true, supported: true };
        default:
          throw new Error(`Unexpected GET ${path}`);
      }
    }
    if (path === '/access/system-input') {
      blocked = (body as { blocked: boolean }).blocked;
      return { blocked, writable: true, supported: true };
    }
    if (path === '/access/decision') {
      if (overrides?.decisionError) throw new Error(overrides.decisionError);
      grants = grants.filter((g) => g.id !== body.id);
      refusals = refusals.filter((r) => r.id !== body.id);
      const next = body.decision === 'always_allow' ? grants : refusals;
      next.push({
        id: body.id, app_name: body.id, decision: body.decision, executable_path: null,
        icon_target: null, updated_at_ms: 1700000000000,
      });
      return { grants, refusals, persistence_available: true };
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
  it('prevents enabling unsupported system input but lets the user turn off a saved permission', async () => {
    const { sdk, fetch } = makeMockSdk({ supportsSystemInput: false, blocked: false });
    render(<ComputerUseSettingsPanel sdk={sdk} />);
    const toggle = screen.getByTestId('cua-system-input-toggle') as HTMLInputElement;
    expect(await screen.findByText(/helper does not support system input/i)).toBeTruthy();
    expect(toggle.checked).toBe(true);
    fireEvent.click(toggle);
    await waitFor(() => {
      expect(toggle.checked).toBe(false);
      expect(toggle.disabled).toBe(true);
    });
    fireEvent.click(toggle);
    expect(fetch).not.toHaveBeenCalledWith('/access/system-input', expect.objectContaining({
      method: 'POST', body: JSON.stringify({ blocked: false }),
    }));
  });

  it('shows the recovery guidance, disables unavailable OS actions and reports policy errors', async () => {
    const { sdk } = makeMockSdk({
      helperAvailable: false, recoveryGuidance: 'Check helper path', inputError: '/private/diagnostic',
    });
    render(<ComputerUseSettingsPanel sdk={sdk} />);
    expect(await screen.findByText('Check helper path')).toBeTruthy();
    expect(await screen.findByRole('alert')).toHaveProperty('textContent', 'Could not load the system input policy.');
    for (const testId of ['cua-system-input-toggle', 'cua-request-screen_recording', 'cua-open-settings-screen_recording']) {
      expect(screen.getByTestId(testId)).toHaveProperty('disabled', true);
    }
  });

  it('shows provider permission guidance even when the helper is running', async () => {
    const { sdk } = makeMockSdk({ recoveryGuidance: 'Check OS permissions' });
    render(<ComputerUseSettingsPanel sdk={sdk} />);
    expect(await screen.findByText('Check OS permissions')).toBeTruthy();
  });

  it('saves only explicit decisions for the entered bundle ID and updates the displayed decision', async () => {
    const { sdk, fetch } = makeMockSdk();
    render(<ComputerUseSettingsPanel sdk={sdk} />);
    const field = await screen.findByRole('textbox', { name: 'Bundle ID' }) as HTMLInputElement;
    const allow = screen.getByRole('button', { name: 'Always allow' }) as HTMLButtonElement;
    expect(allow.disabled).toBe(true);
    const id = 'com.demo.Example';
    fireEvent.change(field, { target: { value: id } });
    expect(fetch).not.toHaveBeenCalledWith('/access/decision', expect.anything());
    fireEvent.click(allow);
    const row = await screen.findByTestId('cua-app-row-' + id);
    expect(row.textContent).toContain('Always allow');
    expect(field.value).toBe('');
    fireEvent.change(field, { target: { value: id } });
    fireEvent.click(screen.getByRole('button', { name: 'Always deny' }));
    await waitFor(() => expect(row.textContent).toContain('Always deny'));
    for (const decision of ['always_allow', 'always_deny']) {
      expect(fetch).toHaveBeenCalledWith('/access/decision', expect.objectContaining({
        method: 'POST', body: JSON.stringify({ id, decision }),
      }));
    }
  });

  it('keeps the ID for correction and shows server refusal without a false grant', async () => {
    const { sdk } = makeMockSdk({ decisionError: 'APP_TARGET_FORBIDDEN' });
    render(<ComputerUseSettingsPanel sdk={sdk} />);
    const field = await screen.findByRole('textbox', { name: 'Bundle ID' }) as HTMLInputElement;
    fireEvent.change(field, { target: { value: 'com.apple.Passwords' } });
    fireEvent.click(screen.getByRole('button', { name: 'Always allow' }));
    expect(await screen.findByRole('alert')).toHaveProperty('textContent', 'Application permission unconfirmed. Refresh the list before deciding again.');
    expect(screen.queryByText('APP_TARGET_FORBIDDEN')).toBeNull();
    expect(field.value).toBe('com.apple.Passwords');
    expect(screen.queryByTestId('cua-app-row-com.apple.Passwords')).toBeNull();
  });

  it('does not offer durable decisions without persistence', async () => {
    const { sdk } = makeMockSdk({ persistence: false });
    render(<ComputerUseSettingsPanel sdk={sdk} />);
    expect(await screen.findByText(/only available in the desktop app/i)).toBeTruthy();
    expect(screen.queryByRole('textbox', { name: 'Bundle ID' })).toBeNull();
  });

  it('renders macOS system permissions, toggles system input, and revokes/retries app decisions', async () => {
    const { sdk, fetch } = makeMockSdk({ platform: 'darwin', blocked: true });
    render(<ComputerUseSettingsPanel sdk={sdk} />);

    await waitFor(() => {
      expect(screen.getByTestId('cua-perm-accessibility')).toBeTruthy();
      expect(screen.getByTestId('cua-perm-screen_recording')).toBeTruthy();
      expect(screen.getByTestId('cua-app-row-com.apple.Notes')).toBeTruthy();
      expect(screen.getByTestId('cua-app-row-com.apple.Mail')).toBeTruthy();
      expect(screen.getByText('1 allowed · 1 denied')).toBeTruthy();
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

it('keeps CUA issues across navigation, routes to the permissions view and only rechecks reads', async () => {
  const options = {inputError:'private diagnostic', decisionError:'private diagnostic'};
  const {sdk,fetch} = makeMockSdk(options);
  const active = new Map<string,PluginNotice>();
  const navigate = vi.fn();
  const owner = {...sdk,ui:{...sdk.ui,navigate,
    publishNotice:(item:PluginNotice) => {active.set(item.id,item);},
    withdrawNotice:(id:string) => {active.delete(id);},
  }};
  const page = render(<ComputerUseSettingsPanel sdk={owner}/>);
  const field = await screen.findByRole('textbox',{name:'Bundle ID'});
  fireEvent.change(field,{target:{value:'com.example.Demo'}});
  fireEvent.click(screen.getByRole('button',{name:'Always allow'}));
  await waitFor(()=>expect(active.size).toBe(2));
  page.unmount();
  const issue = [...active.values()][0];
  expect(JSON.stringify(issue)).not.toMatch(/private|com.example/);
  await issue.action?.run();
  expect(navigate).toHaveBeenCalledWith('agistack.cua:computer-use');
  options.inputError = '';
  render(<ComputerUseSettingsPanel sdk={owner}/>);
  await waitFor(()=>expect(active.size).toBe(0));
  expect(fetch.mock.calls.filter(([,init])=>init?.method==='POST')).toHaveLength(1);
});
