import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { UiSurfaceProvider, type UiSurface } from '@agistack/plugin-ui-sdk';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { RealtimeModelCard } from './RealtimeModelCard';
import { en } from '../locale';

import type { ReactNode } from 'react';
import type { ConfigureRealtimeModelRequest } from '@agistack/llm-router-contracts/generated/ConfigureRealtimeModelRequest';
import type { RealtimeModelStatusDto } from '@agistack/llm-router-contracts/generated/RealtimeModelStatusDto';

function formatTemplate(template: string, params?: Record<string, string | number>): string {
  if (!params) return template;
  return Object.entries(params).reduce(
    (acc, [k, v]) => acc.replaceAll(`{${k}}`, String(v)),
    template,
  );
}

const testSurface: UiSurface = {
  i18n: {
    locale: 'en',
    t: (key: string, params?: Record<string, string | number>): string =>
      formatTemplate((en as Record<string, string>)[key] ?? key, params),
    formatDuration: (ms: number) => `${ms}ms`,
    formatRelativeTime: (ts: number) => new Date(ts).toISOString(),
  },
  Outlet: ({ children, fallback }) => children ?? fallback ?? null,
};

function renderWithSurface(node: ReactNode) {
  return render(<UiSurfaceProvider value={testSurface}>{node}</UiSurfaceProvider>);
}

function makeUnboundStatus(overrides?: Partial<RealtimeModelStatusDto>): RealtimeModelStatusDto {
  return {
    can_configure: true,
    configured: false,
    bound: false,
    provider: null,
    model: null,
    base_url: null,
    effective_base_url: null,
    key_available: false,
    key_source: 'none',
    providers: [
      {
        id: 'google',
        name: 'Gemini Live',
        default_model: 'gemini-2.5-flash-native-audio-preview',
        default_base_url:
          'wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent',
        key_available: true,
        key_source: 'vault',
      },
      {
        id: 'openai',
        name: 'OpenAI Realtime',
        default_model: 'gpt-realtime',
        default_base_url: 'wss://api.openai.com/v1/realtime',
        key_available: false,
        key_source: 'none',
      },
    ],
    ...overrides,
  };
}

describe('RealtimeModelCard', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it('shows vault key availability, confirms custom wss origin, configures, and clears slot', async () => {
    const requests: ConfigureRealtimeModelRequest[] = [];
    let current = makeUnboundStatus();

    const { sdk } = createTestUiSdk('agistack.llm-router', {
      fetch: async (path, init) => {
        if (path === '/realtime' && (!init?.method || init.method === 'GET')) {
          return current;
        }
        if (path === '/realtime' && init?.method === 'POST') {
          const payload = JSON.parse(String(init.body)) as ConfigureRealtimeModelRequest;
          requests.push(payload);
          if (payload.clear) {
            current = makeUnboundStatus();
          } else {
            current = makeUnboundStatus({
              configured: true,
              bound: true,
              provider: payload.provider,
              model: payload.model,
              base_url: payload.base_url,
              effective_base_url: payload.base_url,
              key_available: true,
              key_source: 'vault',
            });
          }
          return current;
        }
        throw new Error(`Unexpected path: ${path}`);
      },
    });

    renderWithSurface(<RealtimeModelCard sdk={sdk} canConfigure />);

    expect(await screen.findByTestId('llm-realtime-card')).toBeTruthy();
    expect(screen.getByTestId('llm-realtime-status-pill').textContent).toBe('Not configured');
    expect(screen.getByTestId('llm-realtime-key-status').textContent).toContain('Vault key available');
    expect(screen.queryByTestId('llm-realtime-clear-btn')).toBeNull();

    // Switching to OpenAI (no vault key) disables Save cleanly.
    fireEvent.change(screen.getByTestId('llm-realtime-provider-select'), {
      target: { value: 'openai' },
    });
    expect((screen.getByTestId('llm-realtime-model-input') as HTMLInputElement).value).toBe('gpt-realtime');
    expect((screen.getByTestId('llm-realtime-save-btn') as HTMLButtonElement).disabled).toBe(true);

    // Switch back to Gemini Live (vault key saved) and configure with non-default wss:// URL.
    fireEvent.change(screen.getByTestId('llm-realtime-provider-select'), {
      target: { value: 'google' },
    });
    expect((screen.getByTestId('llm-realtime-save-btn') as HTMLButtonElement).disabled).toBe(false);
    fireEvent.change(screen.getByTestId('llm-realtime-base-url-input'), {
      target: { value: 'wss://gateway.example.com/live?token=should-not-show' },
    });
    fireEvent.click(screen.getByTestId('llm-realtime-save-btn'));

    // ConfirmDialog opens with sanitized origin only and cancelling aborts the POST.
    const cancelDlg = screen.getByRole('dialog');
    expect(cancelDlg.textContent).toContain('gateway.example.com');
    expect(cancelDlg.textContent).not.toContain('should-not-show');
    fireEvent.click(Array.from(cancelDlg.querySelectorAll('button'))[0]);
    expect(requests).toHaveLength(0);

    // Submitting again and confirming sends POST /realtime.
    fireEvent.click(screen.getByTestId('llm-realtime-save-btn'));
    const confirmDlg = screen.getByRole('dialog');
    const confirmBtns = Array.from(confirmDlg.querySelectorAll('button'));
    fireEvent.click(confirmBtns[confirmBtns.length - 1]);

    await waitFor(() => {
      expect(screen.getByTestId('llm-realtime-status-pill').textContent).toBe('Active');
      expect(screen.getByTestId('llm-realtime-summary').textContent).toContain(
        'gemini-2.5-flash-native-audio-preview',
      );
    });
    expect(requests[0]).toEqual({
      provider: 'google',
      model: 'gemini-2.5-flash-native-audio-preview',
      base_url: 'wss://gateway.example.com/live?token=should-not-show',
      clear: false,
    });

    // Clear the realtime slot cleanly.
    fireEvent.click(screen.getByTestId('llm-realtime-clear-btn'));
    await waitFor(() => {
      expect(screen.getByTestId('llm-realtime-status-pill').textContent).toBe('Not configured');
      expect(screen.queryByTestId('llm-realtime-clear-btn')).toBeNull();
    });
    expect(requests[1]).toEqual({
      provider: null,
      model: null,
      base_url: null,
      clear: true,
    });
  });

  it('prevents a stale GET /realtime response from overwriting newer POST state', async () => {
    let getCount = 0;
    let resolveStaleGet!: (val: RealtimeModelStatusDto) => void;
    const { sdk } = createTestUiSdk('agistack.llm-router', {
      fetch: async (path, init) => {
        if (path === '/realtime' && (!init?.method || init.method === 'GET')) {
          getCount += 1;
          if (getCount === 1) return makeUnboundStatus();
          return new Promise<RealtimeModelStatusDto>((resolve) => {
            resolveStaleGet = resolve;
          });
        }
        if (path === '/realtime' && init?.method === 'POST') {
          return makeUnboundStatus({
            configured: true,
            bound: true,
            provider: 'google',
            model: 'gemini-2.5-flash-native-audio-preview',
            key_available: true,
            key_source: 'vault',
          });
        }
        throw new Error(`Unexpected path: ${path}`);
      },
    });

    const { rerender } = renderWithSurface(<RealtimeModelCard sdk={sdk} canConfigure refreshKey={0} />);
    await screen.findByTestId('llm-realtime-save-btn');

    // Trigger a slow refresh GET /realtime.
    rerender(
      <UiSurfaceProvider value={testSurface}>
        <RealtimeModelCard sdk={sdk} canConfigure refreshKey={1} />
      </UiSurfaceProvider>,
    );
    expect(getCount).toBe(2);

    // Submit POST /realtime while GET #2 is still in flight.
    fireEvent.click(screen.getByTestId('llm-realtime-save-btn'));
    await waitFor(() => {
      expect(screen.getByTestId('llm-realtime-status-pill').textContent).toBe('Active');
    });

    // Resolving the stale GET with unbound data MUST NOT overwrite the Active POST result.
    await act(async () => {
      resolveStaleGet(makeUnboundStatus());
    });
    expect(screen.getByTestId('llm-realtime-status-pill').textContent).toBe('Active');
  });

  it('does not deadlock saving or clobber POST state when refreshKey increments mid-submit', async () => {
    let getCount = 0;
    let committed = false;
    let resolvePost!: (val: RealtimeModelStatusDto) => void;
    const activeAfterPost = makeUnboundStatus({
      configured: true,
      bound: true,
      provider: 'google',
      model: 'gemini-2.5-flash-native-audio-preview',
      key_available: true,
      key_source: 'vault',
    });

    const { sdk } = createTestUiSdk('agistack.llm-router', {
      fetch: async (path, init) => {
        if (path === '/realtime' && (!init?.method || init.method === 'GET')) {
          getCount += 1;
          return committed ? activeAfterPost : makeUnboundStatus();
        }
        if (path === '/realtime' && init?.method === 'POST') {
          return new Promise<RealtimeModelStatusDto>((resolve) => {
            resolvePost = (val) => {
              committed = true;
              resolve(val);
            };
          });
        }
        throw new Error(`Unexpected path: ${path}`);
      },
    });

    const { rerender } = renderWithSurface(<RealtimeModelCard sdk={sdk} canConfigure refreshKey={0} />);
    const saveBtn = (await screen.findByTestId('llm-realtime-save-btn')) as HTMLButtonElement;
    expect(getCount).toBe(1);

    // Start POST /realtime and hold it in flight.
    fireEvent.click(saveBtn);
    expect(saveBtn.disabled).toBe(true);

    // Increment refreshKey while POST is still pending -> GET must be deferred until POST settles.
    rerender(
      <UiSurfaceProvider value={testSurface}>
        <RealtimeModelCard sdk={sdk} canConfigure refreshKey={1} />
      </UiSurfaceProvider>,
    );
    expect(getCount).toBe(1);

    // Resolve POST -> controls re-enable (no saving deadlock), Active status applies, and deferred GET runs post-commit.
    await act(async () => {
      resolvePost(activeAfterPost);
    });
    await waitFor(() => {
      expect(screen.getByTestId('llm-realtime-status-pill').textContent).toBe('Active');
      expect((screen.getByTestId('llm-realtime-save-btn') as HTMLButtonElement).disabled).toBe(false);
      expect(getCount).toBe(2);
    });
  });

  it('renders a distinct Inactive pill when configured with available key but currently unbound', async () => {
    const { sdk } = createTestUiSdk('agistack.llm-router', {
      fetch: async () =>
        makeUnboundStatus({
          configured: true,
          bound: false,
          provider: 'google',
          model: 'gemini-2.5-flash-native-audio-preview',
          key_available: true,
          key_source: 'vault',
        }),
    });

    renderWithSurface(<RealtimeModelCard sdk={sdk} canConfigure />);
    expect(await screen.findByTestId('llm-realtime-card')).toBeTruthy();
    expect(screen.getByTestId('llm-realtime-status-pill').textContent).toBe('Inactive');
  });

  it('respects RBAC by hiding mutation controls when configure permission is unavailable', async () => {
    const { sdk } = createTestUiSdk('agistack.llm-router', {
      fetch: async (path) => {
        if (path === '/realtime') {
          return makeUnboundStatus({
            can_configure: false,
            configured: true,
            bound: true,
            provider: 'google',
            model: 'gemini-2.5-flash-native-audio-preview',
            key_available: true,
            key_source: 'vault',
          });
        }
        throw new Error(`Unexpected path: ${path}`);
      },
    });

    renderWithSurface(<RealtimeModelCard sdk={sdk} canConfigure={false} />);

    expect(await screen.findByTestId('llm-realtime-card')).toBeTruthy();
    expect(screen.getByTestId('llm-realtime-status-pill').textContent).toBe('Active');
    expect(screen.queryByTestId('llm-realtime-provider-select')).toBeNull();
    expect(screen.queryByTestId('llm-realtime-save-btn')).toBeNull();
    expect(screen.queryByTestId('llm-realtime-clear-btn')).toBeNull();
  });

  it('shows sanitized error feedback without echoing raw server errors', async () => {
    const { sdk } = createTestUiSdk('agistack.llm-router', {
      fetch: async (path, init) => {
        if (path === '/realtime' && (!init?.method || init.method === 'GET')) {
          return makeUnboundStatus();
        }
        if (path === '/realtime' && init?.method === 'POST') {
          throw { status: 400, message: 'raw internal error sk-never-echo' };
        }
        throw new Error(`Unexpected path: ${path}`);
      },
    });

    renderWithSurface(<RealtimeModelCard sdk={sdk} canConfigure />);

    await screen.findByTestId('llm-realtime-save-btn');
    fireEvent.click(screen.getByTestId('llm-realtime-save-btn'));

    const feedback = await screen.findByTestId('llm-realtime-feedback');
    expect(feedback.textContent).toContain('Could not update realtime model');
    expect(feedback.textContent).not.toContain('sk-never-echo');
  });
});
