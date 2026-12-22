import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { DesktopUpdateCard } from '@/host/settings/DesktopUpdateCard';
import { localeRuntime } from '@/i18n/localeRuntime';
import type {
  DesktopUpdatePreferences,
  DesktopUpdateState,
  DesktopUpdaterBridge,
} from '@/types/desktop';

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
    releaseRepo: 's1366560/agi-stack-releases',
    ...overrides,
  };
}

interface MockUpdaterController {
  updater: DesktopUpdaterBridge;
  emit: (next: DesktopUpdateState) => void;
  unsubscribe: ReturnType<typeof vi.fn>;
}

function createMockUpdater(initial: DesktopUpdateState): MockUpdaterController {
  let listener: ((state: DesktopUpdateState) => void) | null = null;
  const unsubscribe = vi.fn(() => {
    listener = null;
  });
  let currentPrefs: DesktopUpdatePreferences = { ...initial.preferences };

  const updater: DesktopUpdaterBridge = {
    getState: vi.fn().mockResolvedValue(initial),
    checkForUpdates: vi.fn().mockResolvedValue({ ...initial, phase: 'checking' }),
    downloadUpdate: vi.fn().mockResolvedValue({ ...initial, phase: 'downloading' }),
    installAndRestart: vi.fn().mockResolvedValue(true),
    setPreferences: vi.fn().mockImplementation(async (patch: Partial<DesktopUpdatePreferences>) => {
      currentPrefs = { ...currentPrefs, ...patch };
      return currentPrefs;
    }),
    openReleasePage: vi.fn().mockResolvedValue(true),
    onStateChange: vi.fn((cb: (state: DesktopUpdateState) => void) => {
      listener = cb;
      return unsubscribe;
    }),
  };

  return {
    updater,
    emit: (next: DesktopUpdateState) => {
      listener?.(next);
    },
    unsubscribe,
  };
}

function installDesktopUpdater(updater?: DesktopUpdaterBridge): void {
  if (!updater) {
    delete window.agistackDesktop;
    return;
  }
  window.agistackDesktop = {
    getInfo: vi.fn().mockResolvedValue({
      platform: 'darwin',
      appVersion: '0.2.0',
      hostUrl: 'http://127.0.0.1:8000',
      profile: 'desktop',
    }),
    openExternal: vi.fn().mockResolvedValue(true),
    updater,
  };
}

describe('DesktopUpdateCard', () => {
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

  it('renders null in browser/cloud mode when window.agistackDesktop is absent', () => {
    const { container } = render(<DesktopUpdateCard />);
    expect(container.firstChild).toBeNull();
  });

  it('renders null when window.agistackDesktop exists without updater bridge', () => {
    window.agistackDesktop = {
      getInfo: vi.fn(),
      openExternal: vi.fn(),
    };
    const { container } = render(<DesktopUpdateCard />);
    expect(container.firstChild).toBeNull();
  });

  it('loads initial state, shows v0.2.0, and checks for updates on button click', async () => {
    const mock = createMockUpdater(
      makeState({ lastCheckedAt: '2026-12-22T02:00:00.000Z' }),
    );
    installDesktopUpdater(mock.updater);

    const { unmount } = render(<DesktopUpdateCard />);

    expect(await screen.findByText('v0.2.0')).toBeInTheDocument();
    expect(screen.getByText('Up to date')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Check for updates' }));
    expect(mock.updater.checkForUpdates).toHaveBeenCalledTimes(1);
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Checking...' })).toBeDisabled();
    });

    unmount();
    expect(mock.unsubscribe).toHaveBeenCalledTimes(1);
  });

  it('reflects live onStateChange transitions across downloading, downloaded, available, notify-only, and error', async () => {
    const mock = createMockUpdater(makeState());
    installDesktopUpdater(mock.updater);

    render(<DesktopUpdateCard />);
    expect(await screen.findByText('v0.2.0')).toBeInTheDocument();

    // 1. downloading -> progressbar with aria-valuenow="42" and formatted MB stats
    act(() => {
      mock.emit(
        makeState({
          phase: 'downloading',
          availableVersion: '0.3.0',
          progress: {
            percent: 42.2,
            transferred: 42 * 1024 * 1024,
            total: 100 * 1024 * 1024,
            bytesPerSecond: 2.5 * 1024 * 1024,
          },
        }),
      );
    });

    const bar = screen.getByRole('progressbar');
    expect(bar).toHaveAttribute('aria-valuenow', '42');
    expect(screen.getByText(/42\.0 MB \/ 100\.0 MB/)).toBeInTheDocument();
    expect(screen.getByText(/2\.5 MB\/s/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Downloading...' })).toBeDisabled();

    // 2. downloaded -> Restart to update CTA
    act(() => {
      mock.emit(
        makeState({
          phase: 'downloaded',
          availableVersion: '0.3.0',
          downloadedVersion: '0.3.0',
          progress: null,
        }),
      );
    });

    const restartBtn = screen.getByRole('button', { name: 'Restart to update' });
    fireEvent.click(restartBtn);
    expect(mock.updater.installAndRestart).toHaveBeenCalledTimes(1);

    // 3. available + autoDownload: false -> Download update CTA
    act(() => {
      mock.emit(
        makeState({
          phase: 'available',
          availableVersion: '0.3.0',
          preferences: { track: 'stable', autoCheck: true, autoDownload: false },
        }),
      );
    });

    const downloadBtn = screen.getByRole('button', { name: 'Download update' });
    fireEvent.click(downloadBtn);
    expect(mock.updater.downloadUpdate).toHaveBeenCalledTimes(1);
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Downloading...' })).toBeDisabled();
    });

    // 4. available + capability: notify-only -> Open release page CTA & disabled autoDownload toggle
    act(() => {
      mock.emit(
        makeState({
          capability: 'notify-only',
          phase: 'available',
          availableVersion: '0.3.0',
          releaseUrl: 'https://github.com/s1366560/agi-stack-releases/releases/tag/v0.3.0',
        }),
      );
    });

    const releaseBtn = screen.getByRole('button', { name: 'Open release page' });
    fireEvent.click(releaseBtn);
    expect(mock.updater.openReleasePage).toHaveBeenCalledTimes(1);
    expect(screen.getByRole('switch', { name: 'Download automatically' })).toBeDisabled();

    // 5. error (verification_failed) -> inline role="alert" message + release link
    act(() => {
      mock.emit(
        makeState({
          capability: 'auto',
          phase: 'error',
          errorCode: 'verification_failed',
          errorMessage: 'manifest signature mismatch',
          releaseUrl: 'https://github.com/s1366560/agi-stack-releases/releases/tag/v0.3.0',
        }),
      );
    });

    const alert = screen.getByRole('alert');
    expect(alert).toHaveTextContent(/signature or checksum verification failed/i);
    expect(alert).toHaveTextContent('manifest signature mismatch');
  });

  it('updates track, autoCheck, and autoDownload via updater.setPreferences', async () => {
    const mock = createMockUpdater(makeState());
    installDesktopUpdater(mock.updater);

    render(<DesktopUpdateCard />);
    expect(await screen.findByText('v0.2.0')).toBeInTheDocument();

    fireEvent.change(screen.getByLabelText('Release channel'), {
      target: { value: 'beta' },
    });
    await waitFor(() => {
      expect(mock.updater.setPreferences).toHaveBeenCalledWith({ track: 'beta' });
    });

    fireEvent.click(screen.getByRole('switch', { name: 'Check automatically' }));
    await waitFor(() => {
      expect(mock.updater.setPreferences).toHaveBeenCalledWith({ autoCheck: false });
    });

    fireEvent.click(screen.getByRole('switch', { name: 'Download automatically' }));
    await waitFor(() => {
      expect(mock.updater.setPreferences).toHaveBeenCalledWith({ autoDownload: false });
    });
  });

  it('displays version info with disabled controls when capability is disabled', async () => {
    const mock = createMockUpdater(
      makeState({ capability: 'disabled', phase: 'unsupported' }),
    );
    installDesktopUpdater(mock.updater);

    render(<DesktopUpdateCard />);
    expect(await screen.findByText('v0.2.0')).toBeInTheDocument();
    expect(screen.getByText('Updates disabled')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Check for updates' })).toBeNull();
    expect(screen.getByLabelText('Release channel')).toBeDisabled();
    expect(screen.getByRole('switch', { name: 'Check automatically' })).toBeDisabled();
    expect(screen.getByRole('switch', { name: 'Download automatically' })).toBeDisabled();
  });

  it('renders localized zh-CN labels and formats sub-1MB/s speeds in KB/s', async () => {
    localeRuntime.setLocale('zh-CN');
    const mock = createMockUpdater(
      makeState({
        phase: 'downloading',
        availableVersion: '0.3.0',
        progress: {
          percent: 15,
          transferred: 1.5 * 1024 * 1024,
          total: 10 * 1024 * 1024,
          bytesPerSecond: 512 * 1024,
        },
      }),
    );
    installDesktopUpdater(mock.updater);

    render(<DesktopUpdateCard />);
    expect(await screen.findByText('桌面端更新')).toBeInTheDocument();
    expect(screen.getByText('下载中 15%')).toBeInTheDocument();
    expect(screen.getByText(/1\.5 MB \/ 10\.0 MB（512 KB\/s）/)).toBeInTheDocument();
  });

  it('ignores stale action promise resolution after a newer onStateChange push and falls back on unknown errorCode', async () => {
    const mock = createMockUpdater(makeState());
    let resolveLateCheck: ((s: DesktopUpdateState) => void) | null = null;
    mock.updater.checkForUpdates = vi.fn().mockImplementation(
      () => new Promise<DesktopUpdateState>((resolve) => { resolveLateCheck = resolve; }),
    );
    installDesktopUpdater(mock.updater);

    render(<DesktopUpdateCard />);
    expect(await screen.findByText('v0.2.0')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Check for updates' }));
    expect(mock.updater.checkForUpdates).toHaveBeenCalledTimes(1);

    // Newer push arrives before checkForUpdates() resolves.
    act(() => {
      mock.emit(
        makeState({
          phase: 'downloaded',
          availableVersion: '0.3.0',
          downloadedVersion: '0.3.0',
        }),
      );
    });
    expect(screen.getByRole('button', { name: 'Restart to update' })).toBeInTheDocument();

    // Late resolution of checkForUpdates() with older state must NOT overwrite the newer push.
    await act(async () => {
      resolveLateCheck?.(makeState({ phase: 'checking' }));
      await Promise.resolve();
    });
    expect(screen.getByRole('button', { name: 'Restart to update' })).toBeInTheDocument();

    // Unknown runtime errorCode falls back cleanly to update.error.unknown.
    act(() => {
      mock.emit(
        makeState({
          phase: 'error',
          errorCode: 'future_unrecognized_code' as unknown as DesktopUpdateState['errorCode'],
          errorMessage: 'unexpected failure',
        }),
      );
    });
    const alert = screen.getByRole('alert');
    expect(alert).toHaveTextContent(localeRuntime.translate('update.error.unknown'));
    expect(alert).toHaveTextContent('unexpected failure');
  });
});
