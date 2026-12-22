import { act, cleanup, render, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { NotificationStore } from '@/host/notifications/store';
import { useDesktopUpdater } from '@/host/useDesktopUpdater';
import { useViewCommands } from '@/host/useViewCommands';
import { localeRuntime } from '@/i18n/localeRuntime';
import type { DesktopUpdateState, DesktopUpdaterBridge } from '@/types/desktop';

function makeState(overrides: Partial<DesktopUpdateState> = {}): DesktopUpdateState {
  return {
    currentVersion: '0.2.0',
    capability: 'auto',
    phase: 'idle',
    availableVersion: null,
    downloadedVersion: null,
    releaseUrl: null,
    progress: null,
    lastCheckedAt: null,
    errorCode: null,
    errorMessage: null,
    preferences: {
      track: 'stable',
      autoCheck: true,
      autoDownload: true,
    },
    osSigned: true,
    releaseRepo: 's1366560/agi-demos-releases',
    ...overrides,
  };
}

function Harness({
  notices,
  openSettings,
}: {
  notices: NotificationStore;
  openSettings: (category?: string) => void;
}) {
  useDesktopUpdater(notices, openSettings);
  return null;
}

function CommandsHarness({ settings, settingsOpen = false }: { settings: () => void; settingsOpen?: boolean }) {
  useViewCommands(undefined, undefined, vi.fn(), settings, settingsOpen);
  return null;
}

describe('useDesktopUpdater', () => {
  beforeEach(() => {
    localeRuntime.setLocale('en');
    delete window.agistackDesktop;
  });

  afterEach(() => {
    cleanup();
    delete window.agistackDesktop;
    localeRuntime.setLocale('en');
    vi.restoreAllMocks();
  });

  it('is a complete no-op when window.agistackDesktop.updater is undefined', () => {
    const notices = new NotificationStore();
    const openSettings = vi.fn();

    render(<Harness notices={notices} openSettings={openSettings} />);

    expect(notices.read().current).toHaveLength(0);
    expect(openSettings).not.toHaveBeenCalled();
  });

  it('publishes a ready notice on downloaded state with working restart action', async () => {
    const notices = new NotificationStore();
    const openSettings = vi.fn();
    let listener: ((state: DesktopUpdateState) => void) | null = null;
    const unsubscribe = vi.fn();

    const updater: DesktopUpdaterBridge = {
      getState: vi.fn().mockResolvedValue(
        makeState({
          phase: 'downloaded',
          availableVersion: '0.3.0',
          downloadedVersion: '0.3.0',
        }),
      ),
      checkForUpdates: vi.fn(),
      downloadUpdate: vi.fn(),
      installAndRestart: vi.fn().mockResolvedValue(true),
      setPreferences: vi.fn(),
      openReleasePage: vi.fn(),
      onStateChange: vi.fn((cb) => {
        listener = cb;
        return unsubscribe;
      }),
    };
    window.agistackDesktop = {
      getInfo: vi.fn(),
      openExternal: vi.fn(),
      updater,
    };

    const { unmount } = render(<Harness notices={notices} openSettings={openSettings} />);

    await waitFor(() => {
      expect(notices.read().current).toHaveLength(1);
    });

    const [item] = notices.read().current;
    expect(item.source).toBe('host.desktop-updater');
    expect(localeRuntime.translate('notice.source.host.desktop-updater')).toBe('Desktop Update');
    expect(item.id).toBe('desktop-update');
    expect(item.title).toContain('0.3.0');
    expect(item.detail).toBeTruthy();
    expect(item.action?.label).toBe('Restart to update');

    // Live locale switch re-translates active desktop update notice
    act(() => {
      localeRuntime.setLocale('zh-CN');
    });
    expect(localeRuntime.translate('notice.source.host.desktop-updater')).toBe('桌面端更新');
    expect(notices.read().current[0].title).toContain('0.3.0');
    expect(notices.read().current[0].action?.label).toBe('重启并更新');
    act(() => {
      localeRuntime.setLocale('en');
    });

    await notices.read().current[0].action?.run();
    expect(updater.installAndRestart).toHaveBeenCalledTimes(1);

    // Transition back to not-available withdraws notice
    act(() => {
      listener?.(makeState({ phase: 'not-available' }));
    });
    expect(notices.read().current).toHaveLength(0);

    unmount();
    expect(unsubscribe).toHaveBeenCalledTimes(1);
  });

  it('publishes available notice for notify-only and manual autoDownload=false, and withdraws on unmount', async () => {
    const notices = new NotificationStore();
    const openSettings = vi.fn();
    let listener: ((state: DesktopUpdateState) => void) | null = null;
    const unsubscribe = vi.fn();

    const updater: DesktopUpdaterBridge = {
      getState: vi.fn().mockResolvedValue(makeState({ phase: 'idle' })),
      checkForUpdates: vi.fn(),
      downloadUpdate: vi.fn().mockResolvedValue(makeState({ phase: 'downloading' })),
      installAndRestart: vi.fn(),
      setPreferences: vi.fn(),
      openReleasePage: vi.fn().mockResolvedValue(true),
      onStateChange: vi.fn((cb) => {
        listener = cb;
        return unsubscribe;
      }),
    };
    window.agistackDesktop = {
      getInfo: vi.fn(),
      openExternal: vi.fn(),
      updater,
    };

    const { unmount } = render(<Harness notices={notices} openSettings={openSettings} />);
    await waitFor(() => {
      expect(updater.getState).toHaveBeenCalledTimes(1);
    });
    expect(notices.read().current).toHaveLength(0);

    // 1. available + autoDownload: true + auto capability -> silent (no notice)
    act(() => {
      listener?.(
        makeState({
          phase: 'available',
          availableVersion: '0.3.0',
          capability: 'auto',
          preferences: { track: 'stable', autoCheck: true, autoDownload: true },
        }),
      );
    });
    expect(notices.read().current).toHaveLength(0);

    // 2. available + notify-only -> Open release page notice
    act(() => {
      listener?.(
        makeState({
          phase: 'available',
          availableVersion: '0.3.0',
          capability: 'notify-only',
          releaseUrl: 'https://github.com/s1366560/agi-demos-releases/releases/tag/v0.3.0',
        }),
      );
    });
    expect(notices.read().current).toHaveLength(1);
    expect(notices.read().current[0].title).toContain('0.3.0');
    expect(notices.read().current[0].action?.label).toBe('Open release page');
    await notices.read().current[0].action?.run();
    expect(updater.openReleasePage).toHaveBeenCalledTimes(1);

    // 3. available + autoDownload: false -> Download update notice
    act(() => {
      listener?.(
        makeState({
          phase: 'available',
          availableVersion: '0.3.1',
          capability: 'auto',
          preferences: { track: 'stable', autoCheck: true, autoDownload: false },
        }),
      );
    });
    expect(notices.read().current).toHaveLength(1);
    expect(notices.read().current[0].title).toContain('0.3.1');
    expect(notices.read().current[0].action?.label).toBe('Download update');
    await notices.read().current[0].action?.run();
    expect(updater.downloadUpdate).toHaveBeenCalledTimes(1);
    expect(openSettings).toHaveBeenCalledWith('general');

    // 4. Unmount aborts controller and removes notice
    unmount();
    expect(unsubscribe).toHaveBeenCalledTimes(1);
    expect(notices.read().current).toHaveLength(0);
  });

  it('routes open-update-settings menu command to settings via useViewCommands even when settings is already open', () => {
    let menuHandler: ((command: string) => void) | null = null;
    window.agistackDesktop = {
      getInfo: vi.fn(),
      openExternal: vi.fn(),
      onMenuCommand: vi.fn((cb) => {
        menuHandler = cb;
        return () => {
          menuHandler = null;
        };
      }),
    };
    const settings = vi.fn();

    const { rerender } = render(<CommandsHarness settings={settings} settingsOpen={false} />);
    act(() => {
      menuHandler?.('open-update-settings');
    });
    expect(settings).toHaveBeenCalledTimes(1);

    rerender(<CommandsHarness settings={settings} settingsOpen={true} />);
    act(() => {
      menuHandler?.('open-settings');
      menuHandler?.('open-update-settings');
    });
    expect(settings).toHaveBeenCalledTimes(2);
  });
});
