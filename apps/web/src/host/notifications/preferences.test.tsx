import { act, cleanup, fireEvent, render, renderHook, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { NotificationPreferencesDto } from '@/generated/NotificationPreferencesDto';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import { localeRuntime } from '@/i18n/localeRuntime';
import { SettingsModal } from '../SettingsModal';
import { useNotificationPreferences } from './preferences';

const plugin = 'agistack.bot';
const principal: PrincipalDto = {
  tenant_id: 'team', user_id: 'alice', role: 'member', email: '', permissions: [], auth_method: 'jwt',
};
function assembly(granted = true): UiAssemblyDto {
  return {
    active_plugins: [plugin], views: [], slots: [], commands: [], settings_sections: [],
    notification_policies: { [plugin]: { granted, types: ['notice'], actions: [], reasons: [] } },
  };
}
const snapshot = (enabled?: boolean, revision = 1, user = 'alice'): NotificationPreferencesDto => ({
  tenant_id: 'team', user_id: user,
  preferences: enabled === undefined ? [] : [{ plugin_id: plugin, enabled, revision }],
});
const reply = (value: NotificationPreferencesDto) => Response.json(value);
const setup = () => {
  const fetcher = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', fetcher);
  return fetcher;
};
const usePrefs = (user = 'alice', granted = true) =>
  useNotificationPreferences({ ...principal, user_id: user }, 'cloud', assembly(granted));

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  localeRuntime.setLocale('en');
});

describe('Personal notification preferences', () => {
  it('starts closed and applies remote changes on focus without elevating host grants', async () => {
    const fetcher = setup().mockResolvedValueOnce(reply(snapshot())).mockResolvedValueOnce(reply(snapshot(false)));
    const { result, rerender } = renderHook(({ granted }) => usePrefs('alice', granted), { initialProps: { granted: true } });
    expect(result.current.enabled(plugin)).toBe(false);
    await waitFor(() => expect(result.current.enabled(plugin)).toBe(true));
    expect(result.current.enabled('other')).toBe(false);
    act(() => window.dispatchEvent(new Event('focus')));
    await waitFor(() => expect(result.current.enabled(plugin)).toBe(false));
    rerender({ granted: false });
    act(() => result.current.setEnabled(plugin, true));
    expect(result.current.enabled(plugin)).toBe(false);
    expect(fetcher.mock.calls.filter(([, init]) => init?.method === 'PUT')).toHaveLength(0);
  });

  it('holds only newly authorized channels until a fresh preference read, including after reauthorization', async () => {
    const second = 'agistack.plan-todo';
    const muted = { ...snapshot(), preferences: [{ plugin_id: second, revision: 1, enabled: false }] };
    let finish!: (value: Response) => void;
    const fetcher = setup().mockResolvedValueOnce(reply(snapshot()))
      .mockReturnValueOnce(new Promise<Response>(resolve => { finish = resolve; }))
      .mockResolvedValueOnce(reply(snapshot()))
      .mockRejectedValueOnce(new TypeError('offline'));
    const { result, rerender } = renderHook((granted: boolean) => {
      const config = assembly();
      config.notification_policies![second] = { ...config.notification_policies![plugin], granted };
      return useNotificationPreferences(principal, 'cloud', config);
    }, { initialProps: false });
    await waitFor(() => expect(result.current.enabled(plugin)).toBe(true));
    rerender(true);
    expect(result.current.decision(plugin)).toBe(true);
    expect(result.current.decision(second)).toBeUndefined();
    act(() => result.current.setEnabled(second, false));
    expect(fetcher).toHaveBeenCalledTimes(2);
    await act(async () => finish(reply(muted)));
    expect(result.current.decision(second)).toBe(false);
    rerender(false);
    await waitFor(() => expect(fetcher).toHaveBeenCalledTimes(3));
    rerender(true);
    await waitFor(() => expect(result.current.issue).toBe('unavailable'));
    expect(result.current.decision(second)).toBeUndefined();
    expect(result.current.decision(plugin)).toBe(true);
  });

  it('mutes locally on a failed save, checks the revision on reconnect and never sends notice contents', async () => {
    const fetcher = setup().mockResolvedValueOnce(reply(snapshot()))
      .mockRejectedValueOnce(new TypeError('offline'))
      .mockResolvedValueOnce(reply(snapshot()))
      .mockResolvedValueOnce(reply(snapshot(false)));
    const { result } = renderHook(() => usePrefs());
    await waitFor(() => expect(result.current.ready).toBe(true));
    act(() => result.current.setEnabled(plugin, false));
    expect(result.current.enabled(plugin)).toBe(false);
    await waitFor(() => expect(result.current.issue).toBe('pending'));
    act(() => window.dispatchEvent(new Event('online')));
    await waitFor(() => expect(result.current.issue).toBeUndefined());
    expect(result.current.enabled(plugin)).toBe(false);
    expect(fetcher.mock.calls.map(([, init]) => init?.method ?? 'GET')).toEqual(['GET', 'PUT', 'GET', 'PUT']);
    expect(JSON.parse(String(fetcher.mock.calls[3][1]?.body))).toEqual({
      expected_tenant_id: 'team', expected_user_id: 'alice', plugin_id: plugin, enabled: false, expected_revision: 0,
    });
  });

  it('does not overwrite a newer remote switch, including a mute/unmute round trip', async () => {
    const fetcher = setup().mockResolvedValueOnce(reply(snapshot()))
      .mockRejectedValueOnce(new TypeError('offline'))
      .mockResolvedValueOnce(reply(snapshot(true, 2)));
    const { result } = renderHook(() => usePrefs());
    await waitFor(() => expect(result.current.ready).toBe(true));
    act(() => result.current.setEnabled(plugin, false));
    await waitFor(() => expect(result.current.issue).toBe('pending'));
    act(() => window.dispatchEvent(new Event('online')));
    await waitFor(() => expect(result.current.issue).toBe('conflict'));
    expect(result.current.enabled(plugin)).toBe(true);
    expect(fetcher).toHaveBeenCalledTimes(3);
  });

  it('drops stale reads, pending writes and controls when changing accounts', async () => {
    let finish!: (value: Response) => void;
    const fetcher = setup().mockResolvedValueOnce(reply(snapshot()))
      .mockReturnValueOnce(new Promise<Response>(resolve => { finish = resolve; }))
      .mockResolvedValueOnce(reply(snapshot(undefined, 1, 'bob')))
      .mockResolvedValueOnce(reply(snapshot(undefined, 1, 'bob')));
    const { result, rerender } = renderHook((user: string) => usePrefs(user), { initialProps: 'alice' });
    await waitFor(() => expect(result.current.ready).toBe(true));
    const stale = result.current;
    act(() => stale.setEnabled(plugin, false));
    rerender('bob');
    expect(result.current.ready).toBe(false);
    await waitFor(() => expect(result.current.enabled(plugin)).toBe(true));
    await act(async () => {
      finish(reply(snapshot(false)));
      stale.setEnabled(plugin, false);
      window.dispatchEvent(new Event('online'));
    });
    expect(result.current.enabled(plugin)).toBe(true);
    expect(fetcher.mock.calls.filter(([, init]) => init?.method === 'PUT')).toHaveLength(1);
    expect(fetcher.mock.calls[1][1]?.signal?.aborted).toBe(true);
  });

  it('rejects another tenant’s snapshot and reloads on conflict before enabling', async () => {
    setup().mockResolvedValueOnce(reply({ ...snapshot(), tenant_id: 'other' }))
      .mockResolvedValueOnce(reply(snapshot(false)))
      .mockResolvedValueOnce(new Response('', { status: 409 }))
      .mockResolvedValueOnce(reply(snapshot(false, 3)));
    const { result } = renderHook(() => usePrefs());
    await waitFor(() => expect(result.current.issue).toBe('unavailable'));
    expect(result.current.ready).toBe(false);
    act(() => result.current.retry());
    await waitFor(() => expect(result.current.ready).toBe(true));
    act(() => result.current.setEnabled(plugin, true));
    expect(result.current.enabled(plugin)).toBe(false);
    await waitFor(() => expect(result.current.issue).toBe('conflict'));
    expect(result.current.enabled(plugin)).toBe(false);
  });

  it('closes a revoked switch immediately, even if the old assembly is still visible', async () => {
    const fetcher = setup().mockResolvedValueOnce(reply(snapshot()))
      .mockResolvedValueOnce(new Response('', { status: 403 }))
      .mockResolvedValueOnce(reply(snapshot()))
      .mockResolvedValueOnce(reply(snapshot()));
    const { result } = renderHook(() => usePrefs());
    await waitFor(() => expect(result.current.ready).toBe(true));
    act(() => result.current.setEnabled(plugin, false));
    await waitFor(() => expect(result.current.issue).toBe('denied'));
    expect(result.current.enabled(plugin)).toBe(false);
    act(() => window.dispatchEvent(new Event('focus')));
    await waitFor(() => expect(fetcher).toHaveBeenCalledTimes(4));
    expect(result.current.enabled(plugin)).toBe(false);
  });

  it('recovers a coalesced re-grant only after a new host check and a fresh preference read', async () => {
    let finish!: (response: Response) => void;
    const fetcher = setup().mockResolvedValueOnce(reply(snapshot()))
      .mockResolvedValueOnce(new Response('', { status: 403 }))
      .mockResolvedValueOnce(reply(snapshot()))
      .mockReturnValueOnce(new Promise<Response>(resolve => { finish = resolve; }));
    const { result } = renderHook(() => usePrefs());
    await waitFor(() => expect(result.current.enabled(plugin)).toBe(true));
    const oldCheck = result.current.beginGrantCheck();
    act(() => result.current.setEnabled(plugin, false));
    await waitFor(() => expect(result.current.issue).toBe('denied'));
    act(() => oldCheck(assembly()));
    act(() => result.current.beginGrantCheck()(assembly(false)));
    expect(result.current.plugins[0].granted).toBe(false);
    expect(fetcher).toHaveBeenCalledTimes(3);

    act(() => result.current.beginGrantCheck()(assembly()));
    expect(result.current.enabled(plugin)).toBe(false);
    await act(async () => finish(reply(snapshot(false))));
    expect(result.current.plugins[0].granted).toBe(true);
    expect(result.current.enabled(plugin)).toBe(false);
    expect(result.current.issue).toBeUndefined();
    expect(fetcher.mock.calls.map(([, init]) => init?.method)).toEqual(['GET', 'PUT', 'GET', 'GET']);
  });

  it('reconciles a lost save receipt before another plugin is muted', async () => {
    const second = 'agistack.plan-todo';
    const snapshot2 = { ...snapshot(false), preferences: [
      ...snapshot(false).preferences, { plugin_id: second, revision: 1, enabled: false },
    ] };
    const fetcher = setup().mockResolvedValueOnce(reply(snapshot()))
      .mockRejectedValueOnce(new TypeError('lost response'))
      .mockResolvedValueOnce(reply(snapshot(false)))
      .mockResolvedValueOnce(reply(snapshot2));
    const { result } = renderHook(() => {
      const config = assembly();
      config.notification_policies![second] = config.notification_policies![plugin];
      return useNotificationPreferences(principal, 'cloud', config);
    });
    await waitFor(() => expect(result.current.ready).toBe(true));
    act(() => result.current.setEnabled(plugin, false));
    await waitFor(() => expect(result.current.issue).toBe('pending'));
    act(() => result.current.setEnabled(second, false));
    await waitFor(() => expect(result.current.saving).toBe(false));
    expect(result.current.enabled(second)).toBe(false);
    expect(fetcher.mock.calls.map(([, init]) => init?.method)).toEqual(['GET', 'PUT', 'GET', 'PUT']);
  });

  it('exposes a personal switch in settings and marks a revoked permission as unavailable', async () => {
    setup().mockResolvedValueOnce(reply(snapshot())).mockResolvedValueOnce(reply(snapshot(false)));
    function Shell({ granted }: { granted: boolean }) {
      const preferences = useNotificationPreferences(principal, 'desktop', assembly(granted));
      return <SettingsModal open principal={principal} notificationPreferences={preferences}
        sections={[]} onNotify={vi.fn()} onRefreshAssembly={vi.fn()} onNavigateView={vi.fn()} onClose={vi.fn()} />;
    }
    const { rerender } = render(<Shell granted />);
    fireEvent.click(screen.getByTestId('settings-cat-notifications'));
    const toggle = screen.getByRole('switch', { name: 'Bot' });
    await waitFor(() => expect(toggle).toBeChecked());
    fireEvent.click(toggle);
    await waitFor(() => expect(toggle).not.toBeChecked());
    rerender(<Shell granted={false} />);
    expect(toggle).toBeDisabled();
    expect(screen.getByText(/on this device/)).toBeInTheDocument();
  });
});
