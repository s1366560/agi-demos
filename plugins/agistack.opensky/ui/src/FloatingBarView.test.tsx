import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { UiAssemblySettingsSectionDto } from '@agistack/plugin-contracts';
import type { HostViewContext, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { OpenskyCommandResponse } from '@agistack/opensky-contracts/generated/OpenskyCommandResponse';
import type { OpenskyDiagnosticsDto } from '@agistack/opensky-contracts/generated/OpenskyDiagnosticsDto';
import type { OpenskyDisplayDto } from '@agistack/opensky-contracts/generated/OpenskyDisplayDto';
import type { OpenskyRecordingDto } from '@agistack/opensky-contracts/generated/OpenskyRecordingDto';
import type { OpenskyStatusDto } from '@agistack/opensky-contracts/generated/OpenskyStatusDto';
import type { OpenskyStreamEvent } from '@agistack/opensky-contracts/generated/OpenskyStreamEvent';
import type { OpenskyWorkflowDto } from '@agistack/opensky-contracts/generated/OpenskyWorkflowDto';

import {
  agistackUi,
  FloatingBarView,
  OpenskyHeaderAction,
  OpenskyLiveTab,
  OpenskySettingsPanel,
  OpenskyWorkbench,
} from './index';

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function baseStatus(overrides: Partial<OpenskyStatusDto> = {}): OpenskyStatusDto {
  return {
    mounted: true,
    active: false,
    mode: 'idle',
    locale: 'en',
    model_bound: true,
    realtime_bound: false,
    active_model: 'openai/gpt-4o',
    active_realtime_model: null,
    window_locked: false,
    locked_window_title: null,
    selected_display_id: 'display-1',
    voice_active: false,
    recording_active: false,
    active_workflow_id: null,
    learning_workflow_name: null,
    updated_at_ms: 1700000000000,
    ...overrides,
  };
}

function createSseController() {
  const queue: OpenskyStreamEvent[] = [];
  let resolver: ((result: IteratorResult<OpenskyStreamEvent>) => void) | null = null;
  let closed = false;

  const push = (event: OpenskyStreamEvent) => {
    if (closed) return;
    if (resolver) {
      const next = resolver;
      resolver = null;
      next({ value: event, done: false });
    } else {
      queue.push(event);
    }
  };

  const close = () => {
    closed = true;
    if (resolver) {
      const next = resolver;
      resolver = null;
      next({ value: undefined as unknown as OpenskyStreamEvent, done: true });
    }
  };

  const eventSource = vi.fn(
    <T = unknown,>(_path: string, options?: { signal?: AbortSignal }): AsyncIterable<T> => {
      options?.signal?.addEventListener('abort', close, { once: true });
      return {
        [Symbol.asyncIterator]() {
          return {
            next(): Promise<IteratorResult<T>> {
              if (queue.length > 0) {
                return Promise.resolve({
                  value: queue.shift() as unknown as T,
                  done: false,
                });
              }
              if (closed) {
                return Promise.resolve({ value: undefined as unknown as T, done: true });
              }
              return new Promise<IteratorResult<T>>((resolve) => {
                resolver = resolve as (result: IteratorResult<OpenskyStreamEvent>) => void;
              });
            },
            return(): Promise<IteratorResult<T>> {
              close();
              return Promise.resolve({ value: undefined as unknown as T, done: true });
            },
          };
        },
      };
    },
  );

  return { eventSource, push, close };
}

function makeSdk(opts: {
  fetch: (path: string, init?: RequestInit) => Promise<unknown>;
  eventSource?: (
    path: string,
    options?: { signal?: AbortSignal; lastEventId?: string },
  ) => AsyncIterable<unknown>;
  settingsGet?: () => Promise<Record<string, unknown>>;
  settingsUpdate?: (config: Record<string, unknown>) => Promise<Record<string, unknown>>;
  navigate?: (viewId: string) => void;
  notify?: (message: string) => void;
}): PluginUiSdk {
  const snapshot = Object.freeze({
    sessionId: 'sess-opensky',
    locale: 'en',
    folderCount: 0,
    projections: Object.freeze({}),
  });
  return {
    pluginId: 'agistack.opensky',
    scope: {
      getSnapshot: () => snapshot,
      subscribe: () => () => {},
    },
    routes: {
      url: (p: string) => `/api/v1/p/agistack.opensky${p}`,
      fetch: opts.fetch as PluginUiSdk['routes']['fetch'],
      eventSource: opts.eventSource as PluginUiSdk['routes']['eventSource'],
      stream: () => {
        throw new Error('stream not implemented in test');
      },
    },
    commands: {
      available: () => false,
      execute: async () => undefined,
    },
    assets: {
      url: (p: string) => p,
    },
    events: {
      publish: async () => ({ delivered: 0 }),
      subscribe: () => () => {},
    },
    settings: {
      get: opts.settingsGet ?? (async () => ({})),
      update: opts.settingsUpdate ?? (async (cfg) => cfg),
    },
    ui: {
      translate: (key: string) => key,
      Markdown: ({ text }: { text: string }) => text,
      navigate: opts.navigate ?? vi.fn(),
      notify: opts.notify ?? vi.fn(),
    },
    auth: {
      getPrincipal: () => null,
    },
  } as unknown as PluginUiSdk;
}

function makeHost(): HostViewContext {
  return {
    principal: null,
    sidebarOpen: false,
    rightbarOpen: false,
    onToggleSidebar: vi.fn(),
    onOpenFile: vi.fn(),
    onOpenChanges: vi.fn(),
    onOpenSettings: vi.fn(),
    onOpenCommandPalette: vi.fn(),
    onNavigateView: vi.fn(),
    onNotify: vi.fn(),
    onAssemblyChanged: vi.fn(async () => {}),
    onCloseView: vi.fn(),
  };
}

describe('agistack.opensky dynamic ESM UI', () => {
  it('renders_floating_bar_submits_command_and_streams_sse_state', async () => {
    const sse = createSseController();
    const fetch = vi.fn(async (path: string, init?: RequestInit) => {
      if (path === '/status') {
        return baseStatus();
      }
      if (path === '/command' && init?.method === 'POST') {
        const resp: OpenskyCommandResponse = {
          command_id: 'cmd-1',
          handled_locally: false,
          status: 'acting',
          message: 'Working on Safari',
          risk_cost: null,
          needs_hand: false,
          actions: [],
        };
        return resp;
      }
      if (path === '/stop' && init?.method === 'POST') {
        return { stopped: true, status: baseStatus({ mode: 'idle', active: false }) };
      }
      throw new Error(`Unexpected fetch: ${path}`);
    });

    const sdk = makeSdk({ fetch, eventSource: sse.eventSource });
    render(<FloatingBarView sdk={sdk} host={makeHost()} />);

    expect(screen.getByTestId('opensky-floating-bar')).toBeTruthy();
    await waitFor(() => expect(sse.eventSource).toHaveBeenCalledWith('/stream', expect.anything()));

    const input = screen.getByTestId('opensky-bar-input') as HTMLInputElement;
    fireEvent.change(input, { target: { value: 'open safari and summarize the page' } });
    fireEvent.submit(screen.getByTestId('opensky-bar-form'));

    await waitFor(() => {
      expect(fetch).toHaveBeenCalledWith(
        '/command',
        expect.objectContaining({
          method: 'POST',
          body: expect.stringContaining('open safari and summarize the page'),
        }),
      );
    });

    // Transition 1: acting
    await act(async () => {
      sse.push({
        kind: 'status',
        status: baseStatus({ mode: 'acting', active: true }),
      });
    });
    await waitFor(() => {
      expect(screen.getByTestId('opensky-bar-mode').textContent).toContain('Working');
    });

    // Transition 2: reply
    await act(async () => {
      sse.push({
        kind: 'note',
        text: 'Summarized the active Safari page.',
        timestamp_ms: 1700000001000,
      });
      sse.push({
        kind: 'status',
        status: baseStatus({ mode: 'reply', active: false }),
      });
    });
    await waitFor(() => {
      expect(screen.getByTestId('opensky-reply-panel').textContent).toContain(
        'Summarized the active Safari page.',
      );
    });

    // Transition 3: trouble recovery sheet
    await act(async () => {
      sse.push({
        kind: 'error',
        code: 'AGENT_UNAVAILABLE',
        message: 'Desktop assistant model disconnected',
      });
      sse.push({
        kind: 'status',
        status: baseStatus({ mode: 'trouble', active: false }),
      });
    });
    await waitFor(() => {
      const sheet = screen.getByTestId('opensky-trouble-sheet');
      expect(sheet.textContent).toContain('Desktop assistant model disconnected');
    });

    // New Session clears trouble/reply and requests a fresh session on next command
    fireEvent.click(screen.getByTestId('opensky-new-session-btn'));
    await waitFor(() => {
      expect(screen.queryByTestId('opensky-trouble-sheet')).toBeNull();
    });

    fireEvent.change(input, { target: { value: 'scroll down' } });
    fireEvent.submit(screen.getByTestId('opensky-bar-form'));
    await waitFor(() => {
      const commandCalls = fetch.mock.calls.filter(([p]) => p === '/command');
      const lastBody = JSON.parse(String(commandCalls[commandCalls.length - 1][1]?.body));
      expect(lastBody.session_id).toBe('new');
      expect(lastBody.text).toBe('scroll down');
    });

    // Emergency Stop triggers POST /stop
    fireEvent.click(screen.getByTestId('opensky-emergency-stop-btn'));
    await waitFor(() => {
      expect(fetch).toHaveBeenCalledWith('/stop', expect.objectContaining({ method: 'POST' }));
    });
  });

  it('workbench_lists_runs_workflows_and_shows_diagnostics_and_onboarding', async () => {
    const workflows: OpenskyWorkflowDto[] = [
      {
        id: 'morning-brief',
        name: 'Morning Brief',
        description: 'Open inbox and review updates',
        version: 1,
        steps: [
          { action: 'open', text: 'mail', raw_line: 'open mail' },
          { action: 'type', text: '{{topic}}', placeholder: 'topic', raw_line: 'type {{topic}}' },
        ],
        variables: ['topic'],
        created_at_ms: 1700000000000,
        updated_at_ms: 1700000000000,
      },
    ];
    const diagnostics: OpenskyDiagnosticsDto = {
      platform: 'macos',
      all_ok: true,
      items: [
        { name: 'desktop_input', ok: true, skipped: false, detail: 'Input driver available' },
        {
          name: 'accessibility',
          ok: true,
          skipped: false,
          detail: 'Accessibility control inspection ready',
        },
        {
          name: 'screen_capture',
          ok: true,
          skipped: false,
          detail: 'Screen capture available',
        },
      ],
      checked_at_ms: 1700000002000,
    };
    const displays: OpenskyDisplayDto[] = [
      {
        id: 'display-1',
        name: 'Built-in Retina Display',
        x: 0,
        y: 0,
        width: 2560,
        height: 1600,
        scale_factor: 2,
        rotation: 0,
        is_primary: true,
        is_selected: true,
      },
    ];
    const recordings: OpenskyRecordingDto[] = [];

    const fetch = vi.fn(async (path: string, init?: RequestInit) => {
      if (path === '/status') return baseStatus();
      if (path === '/workflows' && (!init?.method || init.method === 'GET')) return workflows;
      if (path === '/workflows/morning-brief/run' && init?.method === 'POST') {
        return {
          workflow_id: 'morning-brief',
          run_id: 'run-42',
          steps_executed: 2,
          status: 'completed',
        };
      }
      if (path === '/diagnostics') return diagnostics;
      if (path === '/displays') return displays;
      if (path === '/window-lock') return { window_locked: false, window_id: null, title: null };
      if (path === '/recordings') return recordings;
      if (path === '/permissions') {
        return {
          platform: 'macos',
          surface_bridge_connected: true,
          permissions: { accessibility: 'unknown', screen: 'unknown', microphone: 'unknown' },
          bridge_permissions: {
            platform: 'darwin',
            accessibility: true,
            screen: 'granted',
            microphone: 'not-determined',
          },
          driver_helpers: { screencapture: true, pbcopy: true, pbpaste: true },
        };
      }
      throw new Error(`Unexpected workbench fetch: ${path}`);
    });

    const sdk = makeSdk({ fetch });
    render(<OpenskyWorkbench sdk={sdk} host={makeHost()} />);

    // Onboarding checklist renders
    await waitFor(() => {
      expect(screen.getByTestId('opensky-onboarding')).toBeTruthy();
      expect(screen.getByText('Morning Brief')).toBeTruthy();
    });

    // Bind variable and run workflow
    const varInput = screen.getByTestId('opensky-workflow-var-morning-brief-topic');
    fireEvent.change(varInput, { target: { value: 'quarterly review' } });
    fireEvent.click(screen.getByTestId('opensky-run-workflow-morning-brief'));

    await waitFor(() => {
      expect(fetch).toHaveBeenCalledWith(
        '/workflows/morning-brief/run',
        expect.objectContaining({
          method: 'POST',
          body: expect.stringContaining('quarterly review'),
        }),
      );
      expect(screen.getByTestId('opensky-workbench-notice').textContent).toContain('Morning Brief');
    });

    // Diagnostics section displays platform and checks
    const diagSection = screen.getByTestId('opensky-diagnostics-section');
    expect(diagSection.textContent).toContain('macos');
    expect(diagSection.textContent).toContain('Input driver available');
    expect(diagSection.textContent).toContain('Accessibility control inspection ready');

    fireEvent.click(screen.getByTestId('opensky-run-diagnostics-btn'));
    await waitFor(() => {
      const diagCalls = fetch.mock.calls.filter(([p]) => p === '/diagnostics');
      expect(diagCalls.length).toBeGreaterThanOrEqual(2);
    });
  });

  it('settings_panel_persists_review_mode_sensitivity_display_and_share_controls', async () => {
    const displays: OpenskyDisplayDto[] = [
      {
        id: 'display-1',
        name: 'Primary Monitor',
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        scale_factor: 1,
        rotation: 0,
        is_primary: true,
        is_selected: true,
      },
      {
        id: 'display-2',
        name: 'Studio Display',
        x: 1920,
        y: 0,
        width: 2560,
        height: 1440,
        scale_factor: 2,
        rotation: 0,
        is_primary: false,
        is_selected: false,
      },
    ];
    const fetch = vi.fn(async (path: string, init?: RequestInit) => {
      if (path === '/displays' && (!init?.method || init.method === 'GET')) {
        return displays;
      }
      if (path === '/displays' && init?.method === 'POST') {
        const parsed = JSON.parse(String(init.body));
        return { selected_display_id: parsed.display_id };
      }
      throw new Error(`Unexpected settings fetch: ${path}`);
    });

    const onSave = vi.fn(async () => {});
    const onRefreshAssembly = vi.fn(async () => {});
    const section: UiAssemblySettingsSectionDto = {
      plugin_id: 'agistack.opensky',
      plugin_name: 'Opensky Desktop Assistant',
      description: 'Configure Opensky desktop preferences',
      category: 'skills-mcp',
      placement: 'settings',
      scope: 'tenant',
      schema: null,
      ui_schema: {},
      value: {
        locale: 'auto',
        hotkey: 'CommandOrControl+Shift+Space',
        window_only: false,
        voice_enabled: false,
        selected_display_id: 'display-1',
        show_overlay_marks: true,
        max_recording_seconds: 15,
        require_hand_for_risky: true,
        review_mode: 'matters',
        sensitivity: 'standard',
        share_controls: false,
      },
      secret_fields: [],
      settings_view: null,
      settings_asset_url: null,
    };

    const sdk = makeSdk({ fetch });
    const { container } = render(
      <OpenskySettingsPanel
        sdk={sdk}
        section={section}
        onSave={onSave}
        onRefreshAssembly={onRefreshAssembly}
        canManageConfig
      />,
    );

    await waitFor(() => {
      expect(screen.getByText(/Studio Display/)).toBeTruthy();
    });

    // Zero offline model settings anywhere in DOM
    const html = container.textContent?.toLowerCase() ?? '';
    expect(html).not.toContain('whisper-server');
    expect(html).not.toContain('ggml');
    expect(html).not.toContain('tesseract-wasm');

    fireEvent.change(screen.getByTestId('opensky-setting-review-mode'), {
      target: { value: 'every' },
    });
    fireEvent.change(screen.getByTestId('opensky-setting-sensitivity'), {
      target: { value: 'strict' },
    });
    fireEvent.change(screen.getByTestId('opensky-setting-display'), {
      target: { value: 'display-2' },
    });
    fireEvent.click(screen.getByTestId('opensky-setting-share-controls'));
    fireEvent.click(screen.getByTestId('opensky-settings-save-btn'));

    await waitFor(() => {
      expect(onSave).toHaveBeenCalledWith(
        'agistack.opensky',
        expect.objectContaining({
          review_mode: 'every',
          sensitivity: 'strict',
          require_hand_for_risky: true,
          selected_display_id: 'display-2',
          share_controls: true,
        }),
      );
      expect(fetch).toHaveBeenCalledWith(
        '/displays',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({ display_id: 'display-2' }),
        }),
      );
    });
  });

  it('live_rightbar_tab_shows_window_lock_and_emergency_stop', async () => {
    const sse = createSseController();
    let locked = true;
    const fetch = vi.fn(async (path: string, init?: RequestInit) => {
      if (path === '/status') {
        return baseStatus({
          mode: 'acting',
          active: true,
          window_locked: locked,
          locked_window_title: locked ? 'Notes - Scratchpad' : null,
        });
      }
      if (path === '/window-lock' && (!init?.method || init.method === 'GET')) {
        return {
          window_locked: locked,
          window_id: locked ? 'win-notes-1' : null,
          title: locked ? 'Notes - Scratchpad' : null,
        };
      }
      if (path === '/window-lock' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body));
        locked = !body.release;
        return {
          window_locked: locked,
          window_id: locked ? 'win-notes-1' : null,
          title: locked ? 'Notes - Scratchpad' : null,
        };
      }
      if (path === '/stop' && init?.method === 'POST') {
        return {
          stopped: true,
          status: baseStatus({ mode: 'idle', active: false, window_locked: locked }),
        };
      }
      throw new Error(`Unexpected live tab fetch: ${path}`);
    });

    const sdk = makeSdk({ fetch, eventSource: sse.eventSource });
    render(<OpenskyLiveTab sdk={sdk} />);

    await waitFor(() => {
      const lockCard = screen.getByTestId('opensky-live-window-lock');
      expect(lockCard.textContent).toContain('Notes - Scratchpad');
    });

    // Release window lock
    fireEvent.click(screen.getByTestId('opensky-live-window-lock-toggle'));
    await waitFor(() => {
      expect(fetch).toHaveBeenCalledWith(
        '/window-lock',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({ release: true }),
        }),
      );
    });

    // Stream badges & action proposal
    await act(async () => {
      sse.push({
        kind: 'badges_updated',
        badges: [
          {
            number: 1,
            control_ref: 'c0123456789ab-1',
            label: 'Compose',
            role: 'button',
            x: 100,
            y: 120,
            width: 80,
            height: 30,
            target_x: 140,
            target_y: 135,
          },
        ],
      });
    });
    await waitFor(() => {
      expect(screen.getByTestId('opensky-live-badges').textContent).toContain('Compose');
    });

    // Emergency Stop calls POST /stop
    fireEvent.click(screen.getByTestId('opensky-live-stop-btn'));
    await waitFor(() => {
      expect(fetch).toHaveBeenCalledWith('/stop', expect.objectContaining({ method: 'POST' }));
    });
  });

  it('exports_agistack_ui_contract_with_all_surfaces_and_four_locales', () => {
    expect(agistackUi.sdkVersion).toBe(1);
    expect(agistackUi.views['opensky-bar']).toBe(FloatingBarView);
    expect(agistackUi.views['opensky-workbench']).toBe(OpenskyWorkbench);
    expect(agistackUi.settings['opensky-settings']).toBe(OpenskySettingsPanel);
    expect(OpenskyLiveTab).toBeTypeOf('function');
    expect(OpenskyHeaderAction).toBeTypeOf('function');
    expect(Object.keys(agistackUi.translations).sort()).toEqual(['en', 'ko', 'zh-CN', 'zh-TW']);
  });

  it('floating_bar_live_voice_streams_sse_rms_waveform_without_media_permissions_and_shows_setup_guidance', async () => {
    // 1. Unconfigured realtime model -> displays clear inline setup guidance without offline claims.
    const sse1 = createSseController();
    const host1 = makeHost();
    const fetch1 = vi.fn(async (path: string, init?: RequestInit) => {
      if (path === '/status') return baseStatus({ realtime_bound: false, voice_active: false });
      if (path === '/voice' && init?.method === 'POST') {
        return {
          active: false,
          state: 'unconfigured',
          realtime_bound: false,
          needs_realtime_model: true,
          provider: null,
          model: null,
          sample_rate_hz: null,
          muted: false,
          rms: 0,
          message:
            'No Realtime multimodal model is configured. Configure Gemini Live or OpenAI Realtime in Settings -> Models -> Realtime Multimodal Model.',
          setup_hint:
            'Open Settings -> Models -> Realtime Multimodal Model and select Gemini Live or OpenAI Realtime.',
        };
      }
      throw new Error(`Unexpected fetch1: ${path}`);
    });

    const sdk1 = makeSdk({ fetch: fetch1, eventSource: sse1.eventSource });
    render(<FloatingBarView sdk={sdk1} host={host1} />);

    fireEvent.click(screen.getByTestId('opensky-voice-toggle-btn'));
    await waitFor(() => {
      const guide = screen.getByTestId('opensky-voice-setup-guidance');
      const text = guide.textContent?.toLowerCase() ?? '';
      expect(text).toContain('gemini live');
      expect(text).toContain('openai realtime');
      expect(text).toContain('settings');
      expect(text).not.toContain('whisper-server');
      expect(text).not.toContain('ggml');
    });
    fireEvent.click(screen.getByTestId('opensky-voice-open-settings-btn'));
    expect(host1.onOpenSettings).toHaveBeenCalledTimes(1);
    // Binding a realtime model clears setup guidance automatically.
    await act(async () => {
      sse1.push({ kind: 'status', status: baseStatus({ realtime_bound: true, voice_active: false }) });
    });
    await waitFor(() => {
      expect(screen.queryByTestId('opensky-voice-setup-guidance')).toBeNull();
    });
    cleanup();

    // 2. Bound realtime model -> toggles live voice via /voice and renders SSE RMS waveform + transcript.
    const sse2 = createSseController();
    const fetch2 = vi.fn(async (path: string, init?: RequestInit) => {
      if (path === '/status') {
        return baseStatus({
          realtime_bound: true,
          active_realtime_model: 'google/gemini-2.5-flash-live',
          voice_active: false,
        });
      }
      if (path === '/voice' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body));
        return {
          active: body.action !== 'stop',
          state: body.action === 'stop' ? 'ready' : 'listening',
          realtime_bound: true,
          needs_realtime_model: false,
          provider: 'google',
          model: 'gemini-2.5-flash-live',
          sample_rate_hz: 16000,
          muted: false,
          rms: 0,
          message: body.action === 'stop' ? 'Stopped' : 'Listening',
        };
      }
      throw new Error(`Unexpected fetch2: ${path}`);
    });

    const sdk2 = makeSdk({ fetch: fetch2, eventSource: sse2.eventSource });
    render(<FloatingBarView sdk={sdk2} host={makeHost()} />);

    fireEvent.click(screen.getByTestId('opensky-voice-toggle-btn'));
    await waitFor(() => {
      expect(screen.getByTestId('opensky-voice-waveform')).toBeTruthy();
    });

    await act(async () => {
      sse2.push({
        kind: 'voice_level',
        rms: 0.68,
        active: true,
        muted: false,
        timestamp_ms: 1700000005000,
      });
      sse2.push({ kind: 'transcript', text: 'Open Calendar ', is_final: false, locale: 'en' });
      sse2.push({ kind: 'transcript', text: 'for tomorrow', is_final: false, locale: 'en' });
    });

    await waitFor(() => {
      const meter = screen.getByTestId('opensky-voice-waveform');
      expect(meter.getAttribute('aria-valuenow')).toBe('68');
      expect(screen.getByTestId('opensky-transcript-strip').textContent).toContain(
        'Open Calendar for tomorrow',
      );
    });

    // Pending consent keeps mute badge derived even if a voice_level reports muted=false.
    await act(async () => {
      sse2.push({
        kind: 'consent_required',
        request_id: 'req-mute-1',
        title: 'Confirm click',
        summary: 'Delete draft',
        risk_cost: 'delete',
        needs_hand: true,
      });
      sse2.push({ kind: 'voice_level', rms: 0, active: true, muted: false, timestamp_ms: 1700000006000 });
    });
    await waitFor(() => {
      expect(screen.getByTestId('opensky-transcript-strip').textContent).toContain('Mic muted');
    });

    // Barge-in interrupt sends POST /voice { action: 'interrupt' }
    fireEvent.click(screen.getByTestId('opensky-voice-interrupt-btn'));
    await waitFor(() => {
      expect(fetch2).toHaveBeenCalledWith(
        '/voice',
        expect.objectContaining({
          method: 'POST',
          body: expect.stringContaining('"action":"interrupt"'),
        }),
      );
    });

    // Toggle mic off sends POST /voice { action: 'stop' }
    fireEvent.click(screen.getByTestId('opensky-voice-toggle-btn'));
    await waitFor(() => {
      expect(fetch2).toHaveBeenCalledWith(
        '/voice',
        expect.objectContaining({
          method: 'POST',
          body: expect.stringContaining('"action":"stop"'),
        }),
      );
      expect(screen.queryByTestId('opensky-voice-waveform')).toBeNull();
    });
  });
});
