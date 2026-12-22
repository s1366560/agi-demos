import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { useSessionDynamicPlugins } from '@/host/useSessionDynamicPlugins';
import { sampleInspection } from '@/components/PluginsPanel.fixtures';
import { NotificationStore } from './notifications/store';
import { PanelIssues } from './notifications/panels';
import { PluginTaskProvider } from './notifications/pluginTasks';
import { hostApiClient, subscribeHostEvents } from '@/services/hostApiClient';
import {
  SlotHost,
  SlotRegistry,
  SlotRegistryProvider,
  SlotSessionProvider,
} from '@/slots/SlotRegistry';
import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';
import type { PluginTaskDto } from '@/generated/PluginTaskDto';

vi.mock('@/services/hostApiClient', () => ({
  hostApiClient: {
    listSessionPlugins: vi.fn().mockResolvedValue({ plugins: [] }),
    listPluginTasks: vi.fn().mockResolvedValue([]),
    approveSessionPlugin: vi.fn().mockResolvedValue({ status: 'mounted' }),
    denySessionPlugin: vi.fn().mockResolvedValue({ status: 'denied' }),
    reportSessionPluginRenderError: vi.fn().mockResolvedValue({ recorded: true, session_id: 's1' }),
    installPlugin: vi.fn().mockResolvedValue({ task_id: 't1' }),
    inspectPlugin: vi.fn(),
    togglePlugin: vi.fn().mockResolvedValue({ id: 'agistack.observability', enabled: true }),
  },
  subscribeHostEvents: vi.fn(),
}));

function Harness({
  registry,
  sessionId,
  notices,
  tasks,
  reviewNotifications,
  onNotify,
  onAssemblyChanged,
}: {
  registry: SlotRegistry;
  sessionId: string | null;
  notices?: NotificationStore;
  tasks?: ReturnType<PanelIssues['for']>;
  reviewNotifications?: boolean;
  onNotify: (msg: string) => void;
  onAssemblyChanged: () => Promise<void>;
}) {
  useSessionDynamicPlugins(true, sessionId, registry, onNotify, onAssemblyChanged, false, 'default', notices, reviewNotifications);
  return (
    <SlotRegistryProvider registry={registry}>
      <PluginTaskProvider panel={tasks}>
        <SlotSessionProvider value={sessionId}>
          <SlotHost name="conversation.composer" props={{ sessionId }}>
            <textarea data-testid="composer-base" aria-label="Message" />
          </SlotHost>
          <SlotHost name="conversation.chat.turnTail" props={{ sessionId }} />
        </SlotSessionProvider>
      </PluginTaskProvider>
    </SlotRegistryProvider>
  );
}

function renderSessions(notices?: NotificationStore, canReadTasks = true, reviewNotifications = false) {
  const registry = new SlotRegistry();
  registry.defineSlot('conversation.composer', 'chain');
  registry.defineSlot('conversation.chat.turnTail', 'list');
  const open = vi.fn();
  const tasks = notices && canReadTasks ? new PanelIssues(notices, open).for('plugins:tasks') : undefined;
  const props = { registry, notices, tasks, reviewNotifications, onNotify: vi.fn(), onAssemblyChanged: vi.fn().mockResolvedValue(undefined) };
  let listener: ((frame: EventStreamFrameDto) => void) | undefined;
  vi.mocked(subscribeHostEvents).mockImplementation((_topics, receive) => {
    listener = receive;
    return () => { listener = undefined; };
  });
  const { rerender } = render(<Harness {...props} sessionId="s1" />);
  let seq = 0;
  function emit(topic: string, payload: EventStreamFrameDto['payload']) {
    act(() => {
      if (!listener) throw new Error('No active host event subscription');
      seq++;
      listener({
        seq, event_id: `e${seq}`, topic, source_plugin: 'host', tenant_id: 'default',
        trace_id: `tr${seq}`, timestamp_ms: 1000 + seq, payload,
      });
    });
  }
  return {
    ...props, open,
    recommend: (title = 'Observability', source: string | null = '/private/package.agipkg') => emit('host.plugin.recommended', {
      session_id: 's1', recommendation_id: 'rec-1', plugin_id: 'agistack.observability',
      title, reason: 'Inspect telemetry', action: 'install', source, version: '0.1.0', permissions: ['ui:notify'],
    }),
    select: (sessionId: string | null) => rerender(<Harness {...props} sessionId={sessionId} />),
    authorize: (allow: boolean) => rerender(<Harness {...props} sessionId="s1" reviewNotifications={allow} />),
    mount: (sessionId: string, slot = 'conversation.composer') =>
      emit('host.session_plugin.mounted', {
        session_id: sessionId, plugin_id: 'acme.chart', rev: 'v1', title: 'Chart',
        ui_slot: { slot, entry_id: 'chart-entry', html: `<p>${sessionId}</p>`, order: 10 },
      }),
    dispose: (sessionId: string) =>
      emit('host.session_plugin.disposed', { session_id: sessionId, disposed_count: 1 }),
    showCards: () => {
      emit('host.session_plugin.proposed', {
        session_id: 's1', plugin_id: 'acme.other', rev: 'v1', title: 'Other plugin',
      });
      emit('host.plugin.recommended', {
        session_id: 's1', recommendation_id: 'rec-1', plugin_id: 'agistack.observability',
        title: 'Observability', reason: 'Inspect telemetry', action: 'enable', permissions: [],
      });
    },
  };
}

const receipt: PluginTaskDto = {
  id: 'abc', kind: 'install', plugin_id: 'agistack.observability', spec: '/private/package.agipkg',
  status: 'done', progress: 100, stage: 'complete', lines: ['private diagnostics'], error: null,
  needs_restart: false, needs_reload: false, created_at_ms: 1, started_at_ms: 2, finished_at_ms: 3,
};

describe('useSessionDynamicPlugins (Section 3.6.2 & 3.6.3)', () => {
  afterEach(() => {
    vi.clearAllMocks();
  });

  const inspected = { ...sampleInspection, id: 'agistack.observability', permissions_optional: ['ui:notify'],
    trusted: true, signer_key_id: 'trusted' };

  it('binds an optional recommendation grant to the inspected package only after an explicit choice', async () => {
    const { recommend } = renderSessions(undefined, true, true);
    vi.mocked(hostApiClient.inspectPlugin).mockResolvedValueOnce(inspected);
    recommend();
    expect(hostApiClient.inspectPlugin).not.toHaveBeenCalled();
    expect(screen.queryByTestId('notification-grant')).toBeNull();
    fireEvent.click(screen.getByTestId('recommend-review-notifications'));
    expect(screen.getByTestId('plugin-recommend-confirm-btn')).toBeDisabled();
    const toggle = await screen.findByTestId('notification-grant');
    expect(toggle).not.toBeChecked();
    expect(hostApiClient.inspectPlugin).toHaveBeenCalledWith({ spec: '/private/package.agipkg' });
    fireEvent.click(toggle);
    await act(async () => { fireEvent.click(screen.getByTestId('plugin-recommend-confirm-btn')); });
    expect(hostApiClient.installPlugin).toHaveBeenCalledWith(expect.objectContaining({
      spec: '/private/package.agipkg', expected_sha256: inspected.package_sha256, allow_notifications: true,
    }));
  });

  it.each([{id:'other'}, {version:'1.0.0'}, {trusted:false}, {package_sha256:'x'}, {permissions_optional:[]}])(
    'never offers a recommendation grant from an unverifiable inspection %o', async override => {
      const { recommend } = renderSessions(undefined, true, true);
      vi.mocked(hostApiClient.inspectPlugin).mockResolvedValueOnce({ ...inspected, ...override });
      recommend();
      await act(async () => { fireEvent.click(screen.getByTestId('recommend-review-notifications')); });
      expect(screen.queryByTestId('notification-grant')).toBeNull();
      expect(hostApiClient.installPlugin).not.toHaveBeenCalled();
    });

  it('drops the previous opt-in when the same recommendation is replaced', async () => {
    const { recommend } = renderSessions(undefined, true, true);
    vi.mocked(hostApiClient.inspectPlugin).mockResolvedValueOnce(inspected);
    recommend();
    fireEvent.click(screen.getByTestId('recommend-review-notifications'));
    fireEvent.click(await screen.findByTestId('notification-grant'));
    recommend('Replacement', '/other/package.agipkg');
    expect(screen.queryByTestId('notification-grant')).toBeNull();
    await act(async () => { fireEvent.click(screen.getByTestId('plugin-recommend-confirm-btn')); });
    expect(vi.mocked(hostApiClient.installPlugin).mock.calls[0][0]).not.toHaveProperty('allow_notifications');
  });

  it('invalidates an in-flight inspection when authority is withdrawn, without removing the card', async () => {
    const { recommend, authorize } = renderSessions(undefined, true, true);
    let finish!: (value: typeof inspected) => void;
    vi.mocked(hostApiClient.inspectPlugin).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    recommend();
    fireEvent.click(screen.getByTestId('recommend-review-notifications'));
    authorize(false);
    expect(screen.queryByTestId('recommend-review-notifications')).toBeNull();
    expect(screen.getByTestId('plugin-recommend-confirm-btn')).toBeEnabled();
    authorize(true);
    await act(async () => finish(inspected));
    expect(screen.queryByTestId('notification-grant')).toBeNull();
    expect(screen.getByTestId('recommend-review-notifications')).toBeEnabled();
  });

  it('keeps the inspected digest and omits an untouched grant', async () => {
    const { recommend } = renderSessions(undefined, true, true);
    vi.mocked(hostApiClient.inspectPlugin).mockResolvedValueOnce(inspected);
    recommend();
    fireEvent.click(screen.getByTestId('recommend-review-notifications'));
    expect(await screen.findByTestId('notification-grant')).not.toBeChecked();
    await act(async () => { fireEvent.click(screen.getByTestId('plugin-recommend-confirm-btn')); });
    const request = vi.mocked(hostApiClient.installPlugin).mock.calls[0][0];
    expect(request.expected_sha256).toBe(inspected.package_sha256);
    expect(request).not.toHaveProperty('allow_notifications');
  });

  it.each([true, false])('routes recommendation enablement through the host (restart %s)', async needs_restart => {
    const notices = new NotificationStore();
    const { showCards, open, onNotify } = renderSessions(notices);
    vi.mocked(hostApiClient.togglePlugin).mockResolvedValueOnce({
      plugin_id: 'agistack.observability', enabled: true, state: 'active',
      needs_restart, needs_reload: false, affected_plugins: ['agistack.observability'],
    });
    showCards();
    await act(async () => { fireEvent.click(screen.getByTestId('plugin-recommend-confirm-btn')); });
    if (needs_restart) {
      expect(notices.read().current).toMatchObject([{ title: expect.stringMatching(/restart/i) }]);
      notices.read().current[0].action?.run();
      expect(open).toHaveBeenCalledExactlyOnceWith('plugins:tasks');
    } else {
      expect(notices.read().current).toHaveLength(0);
      expect(notices.read().recent[0]?.title).toMatch(/enabled/i);
    }
    expect(onNotify).not.toHaveBeenCalled();
    expect(hostApiClient.togglePlugin).toHaveBeenCalledOnce();
  });

  it('tracks an install once across composer remounts and keeps a replacement recommendation', async () => {
    const notices = new NotificationStore();
    const { select, recommend, onNotify, open } = renderSessions(notices);
    let finish!: (task: PluginTaskDto) => void;
    vi.mocked(hostApiClient.installPlugin).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    recommend();
    const confirm = () => screen.getByTestId('plugin-recommend-confirm-btn');
    fireEvent.click(confirm());
    expect(confirm()).toBeDisabled();
    select('s2');
    select('s1');
    expect(confirm()).toBeDisabled();
    fireEvent.click(confirm());
    expect(hostApiClient.installPlugin).toHaveBeenCalledTimes(1);
    recommend('New recommendation');
    await act(async () => finish({ ...receipt, needs_restart: true }));
    expect(screen.getByText('New recommendation')).toBeVisible();
    expect(confirm()).toBeEnabled();
    expect(notices.read().current).toMatchObject([{ title: expect.stringMatching(/restart/i) }]);
    notices.read().current[0].action?.run();
    expect(open).toHaveBeenCalledExactlyOnceWith('plugins:tasks');
    expect(JSON.stringify(notices.read())).not.toContain('private');
    expect(onNotify).not.toHaveBeenCalled();
  });

  it('routes unconfirmed submissions to tasks without retrying the installation or showing a toast', async () => {
    const notices = new NotificationStore();
    const { recommend, open, onNotify, onAssemblyChanged } = renderSessions(notices);
    vi.mocked(hostApiClient.installPlugin).mockRejectedValueOnce(new Error('private source'));
    recommend();
    await act(async () => { fireEvent.click(screen.getByTestId('plugin-recommend-confirm-btn')); });
    expect(notices.read().current).toMatchObject([{ id: 'submission' }]);
    expect(screen.queryByTestId('plugin-recommend-confirm-btn')).toBeNull();
    notices.read().current[0].action?.run();
    expect(open).toHaveBeenCalledExactlyOnceWith('plugins:tasks');
    expect(hostApiClient.installPlugin).toHaveBeenCalledTimes(1);
    expect(JSON.stringify(notices.read())).not.toContain('private');
    expect(onNotify).not.toHaveBeenCalled();
    expect(onAssemblyChanged).not.toHaveBeenCalled();
  });

  it('rejects missing or blank install sources without falling back to enable', () => {
    const { recommend } = renderSessions();
    for (const source of [null, '', '  ']) {
      recommend('Invalid installation', source);
      expect(screen.queryByTestId('plugin-recommend-confirm-btn')).toBeNull();
    }
    expect(hostApiClient.installPlugin).not.toHaveBeenCalled();
    expect(hostApiClient.togglePlugin).not.toHaveBeenCalled();
  });

  it('follows a pending install to completion after its recommendation closes', async () => {
    const notices = new NotificationStore();
    const { recommend, select, onNotify } = renderSessions(notices);
    vi.mocked(hostApiClient.installPlugin).mockResolvedValueOnce({ ...receipt, status: 'pending' });
    recommend();
    await act(async () => { fireEvent.click(screen.getByTestId('plugin-recommend-confirm-btn')); });
    expect(screen.queryByTestId('plugin-recommendation-card')).toBeNull();
    expect(notices.read()).toMatchObject({ recent: [], current: [] });
    select('s2');
    vi.mocked(hostApiClient.listPluginTasks).mockResolvedValueOnce([receipt]);
    fireEvent(window, new Event('online'));
    await waitFor(() => expect(notices.read().recent).toMatchObject([{ title: expect.stringMatching(/completed/i) }]));
    expect(hostApiClient.installPlugin).toHaveBeenCalledTimes(1);
    expect(onNotify).not.toHaveBeenCalled();
  });

  it('keeps a successful install separate from a rejected assembly refresh and only retries the read', async () => {
    const notices = new NotificationStore();
    const { recommend, onNotify, onAssemblyChanged } = renderSessions(notices);
    vi.mocked(hostApiClient.installPlugin).mockResolvedValueOnce(receipt);
    onAssemblyChanged.mockRejectedValueOnce(new Error('private diagnostics'));
    recommend();
    await act(async () => { fireEvent.click(screen.getByTestId('plugin-recommend-confirm-btn')); });
    expect(screen.queryByTestId('plugin-recommendation-card')).toBeNull();
    expect(notices.read().recent).toMatchObject([{ title: expect.stringMatching(/completed/i) }]);
    expect(notices.read().current).toMatchObject([{ title: expect.stringMatching(/refresh/i) }]);
    await act(async () => { await notices.read().current[0].action?.run(); });
    expect(notices.read().current).toHaveLength(0);
    expect(hostApiClient.installPlugin).toHaveBeenCalledTimes(1);
    expect(onAssemblyChanged).toHaveBeenCalledTimes(2);
    expect(onNotify).not.toHaveBeenCalled();
  });

  it('accepts a late install receipt without reviving disposed session controls', async () => {
    const notices = new NotificationStore();
    const { dispose, recommend, onNotify } = renderSessions(notices);
    let finish!: (task: PluginTaskDto) => void;
    vi.mocked(hostApiClient.installPlugin).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    recommend();
    fireEvent.click(screen.getByTestId('plugin-recommend-confirm-btn'));
    dispose('s1');
    await act(async () => finish({ ...receipt, status: 'failed' }));
    expect(notices.read().current).toMatchObject([{ title: expect.stringMatching(/failed/i) }]);
    expect(screen.queryByTestId('plugin-recommendation-card')).toBeNull();
    expect(onNotify).not.toHaveBeenCalled();
  });

  it('can install from a standalone composer without a task provider', async () => {
    const { recommend, onNotify, onAssemblyChanged } = renderSessions();
    vi.mocked(hostApiClient.installPlugin).mockResolvedValueOnce(receipt);
    recommend();
    expect(screen.queryByTestId('recommend-review-notifications')).toBeNull();
    expect(screen.queryByTestId('notification-grant')).toBeNull();
    await act(async () => { fireEvent.click(screen.getByTestId('plugin-recommend-confirm-btn')); });
    expect(vi.mocked(hostApiClient.installPlugin).mock.calls[0][0]).not.toHaveProperty('allow_notifications');
    expect(onAssemblyChanged).toHaveBeenCalledOnce();
    expect(onNotify).not.toHaveBeenCalled();
  });

  it('keeps an unconfirmed install in the bell without exposing tasks to a restricted account', async () => {
    const notices = new NotificationStore();
    const { recommend, onNotify, open } = renderSessions(notices, false);
    vi.mocked(hostApiClient.installPlugin).mockRejectedValueOnce(new Error('private diagnostics'));
    recommend();
    await act(async () => { fireEvent.click(screen.getByTestId('plugin-recommend-confirm-btn')); });
    expect(notices.read().current).toMatchObject([{ title: expect.stringMatching(/Change unconfirmed/i) }]);
    expect(JSON.stringify(notices.read())).not.toContain('private');
    notices.read().current[0].action?.run();
    expect(notices.read().current).toHaveLength(0);
    expect(hostApiClient.listPluginTasks).not.toHaveBeenCalled();
    expect(open).not.toHaveBeenCalled();
    expect(onNotify).not.toHaveBeenCalled();
  });

  it('keeps background restore failures out of toasts and retires the retry after a session change', async () => {
    const notices = new NotificationStore();
    const props = { notices, registry:new SlotRegistry(), onNotify:vi.fn(), onAssemblyChanged:vi.fn() };
    vi.mocked(hostApiClient.listSessionPlugins).mockRejectedValueOnce(new Error('private diagnostics'));
    const {rerender} = render(<Harness {...props} sessionId="s1" />);
    await waitFor(() => expect(notices.read().current).toHaveLength(1));
    expect(props.onNotify).not.toHaveBeenCalled();
    const current = notices.read().current[0];
    expect(current.title).not.toContain('private diagnostics');
    vi.mocked(hostApiClient.listSessionPlugins).mockResolvedValueOnce({ session_id:'s1', plugins:[] });
    await act(async () => { await current.action?.run(); });
    expect(notices.read().current).toHaveLength(0);
    expect(notices.read().recent).toHaveLength(1);
    rerender(<Harness {...props} sessionId="s2" />);
    expect(notices.read().recent).toHaveLength(0);
    await current.action?.run();
    expect(hostApiClient.listSessionPlugins).toHaveBeenCalledTimes(3);
  });

  it('restores only active approvals and mounted panels for the current tenant and session on reload', async () => {
    const panel: import('@/generated/SessionPluginView').SessionPluginView = {
      title: 'Chart', description: '', tools: [], denial_reason: null, last_render_error: null,
      tenant_id: 'default', session_id: 's1', status: 'mounted', plugin_id: 'chart', rev: 'v1',
      ui_slot: { slot: 'conversation.composer', entry_id: 'entry', html: 'restored panel', match_key: null, order: 10 },
    };
    vi.mocked(hostApiClient.listSessionPlugins).mockResolvedValueOnce({
      session_id: 's1',
      plugins: [
        panel, { ...panel, rev: 'v2', status: 'pending_approval' },
        { ...panel, rev: 'old', status: 'superseded' },
        { ...panel, rev: 'other', status: 'denied' },
        { ...panel, plugin_id: 'foreign', tenant_id: 'another' },
        { ...panel, plugin_id: 'unrelated', session_id: 's2' },
      ],
    });
    const { select } = renderSessions();
    expect(await screen.findByTestId('session-plugin-iframe')).toHaveAttribute('data-rev', 'v1');
    expect(screen.getByTestId('session-plugin-approval-card')).toHaveAttribute('data-rev', 'v2');
    expect(screen.getByRole('textbox')).toBeEnabled();
    select('s2');
    expect(screen.queryByTestId('session-plugin-iframe')).toBeNull();
    expect(screen.queryByTestId('session-plugin-approval-card')).toBeNull();
  });

  it('does not reattach stale panels when disposal races with session recovery', async () => {
    vi.mocked(hostApiClient.listSessionPlugins).mockResolvedValueOnce({
      session_id: 's1',
      plugins: [{
        title: 'Chart', description: '', tools: [], denial_reason: null, last_render_error: null,
        tenant_id: 'default', session_id: 's1', status: 'mounted', plugin_id: 'chart', rev: 'old',
        ui_slot: { slot: 'conversation.composer', entry_id: 'entry', html: 'stale panel', match_key: null, order: 10 },
      }],
    });
    const { dispose } = renderSessions();
    expect(hostApiClient.listSessionPlugins).toHaveBeenCalledWith('s1');
    await act(async () => dispose('s1'));
    expect(screen.queryByTestId('session-plugin-iframe')).toBeNull();
  });

  it('keeps the composer editable and downstream actions usable after mounting an earlier entry', () => {
    const { mount, showCards } = renderSessions();
    showCards();
    mount('s1');
    expect(screen.getByTestId('session-plugin-iframe')).toHaveAttribute('sandbox', 'allow-scripts');
    const panel = screen.getByTestId('session-plugin-iframe');
    expect(panel).toHaveAttribute('srcdoc', expect.stringContaining('name="color-scheme"'));
    const input = screen.getByRole('textbox', { name: 'Message' });
    fireEvent.change(input, { target: { value: 'Continue conversation' } });
    expect(input).toHaveValue('Continue conversation');
    fireEvent.click(screen.getByTestId('session-plugin-approve-btn'));
    expect(hostApiClient.approveSessionPlugin).toHaveBeenCalledWith('s1', {
      plugin_id: 'acme.other', rev: 'v1', reason: null,
    });
    fireEvent.click(screen.getByTestId('plugin-recommend-dismiss-btn'));
    expect(screen.queryByTestId('plugin-recommendation-card')).toBeNull();
    expect(screen.getByRole('textbox', { name: 'Message' })).toBeEnabled();
  });

  it.each(['conversation.composer', 'conversation.chat.turnTail'])(
    'keeps identical plugin entries isolated across session changes and disposal in %s',
    (slot) => {
      const { mount, select, dispose } = renderSessions();
      const frame = () => screen.getByTestId('session-plugin-iframe');
      mount('s1', slot);
      expect(frame()).toHaveAttribute('srcdoc', expect.stringContaining('<p>s1</p>'));
      select('s2');
      expect(screen.queryByTestId('session-plugin-iframe')).toBeNull();
      mount('s2', slot);
      expect(frame()).toHaveAttribute('srcdoc', expect.stringContaining('<p>s2</p>'));
      select(null);
      expect(screen.queryByTestId('session-plugin-iframe')).toBeNull();
      expect(screen.getByRole('textbox', { name: 'Message' })).toBeEnabled();
      select('s1');
      expect(frame()).toHaveAttribute('srcdoc', expect.stringContaining('<p>s1</p>'));
      dispose('s2');
      expect(frame()).toHaveAttribute('srcdoc', expect.stringContaining('<p>s1</p>'));
      select('s2');
      expect(screen.queryByTestId('session-plugin-iframe')).toBeNull();
      select('s1');
      expect(frame()).toHaveAttribute('srcdoc', expect.stringContaining('<p>s1</p>'));
      dispose('s1');
      expect(screen.queryByTestId('session-plugin-iframe')).toBeNull();
    },
  );

  it('does not replace the active entry when the same plugin mounts in a background session', () => {
    const { mount, select, dispose } = renderSessions();
    mount('s1');
    mount('s2');
    expect(screen.getByTestId('session-plugin-iframe')).toHaveAttribute('srcdoc', expect.stringContaining('<p>s1</p>'));
    dispose('s1');
    expect(screen.queryByTestId('session-plugin-iframe')).toBeNull();
    select('s2');
    expect(screen.getByTestId('session-plugin-iframe')).toHaveAttribute('srcdoc', expect.stringContaining('<p>s2</p>'));
  });

  it('hides session actions in other and new conversations and removes them on disposal', () => {
    const { showCards, select, dispose } = renderSessions();
    const expectNoCards = () => {
      expect(screen.queryByTestId('session-plugin-approval-card')).toBeNull();
      expect(screen.queryByTestId('plugin-recommendation-card')).toBeNull();
      expect(screen.getByRole('textbox', { name: 'Message' })).toBeEnabled();
    };
    showCards();
    select('s2');
    expectNoCards();
    select(null);
    expectNoCards();
    select('s1');
    expect(screen.getByTestId('session-plugin-approval-card')).toBeVisible();
    expect(screen.getByTestId('plugin-recommendation-card')).toBeVisible();
    dispose('s1');
    expectNoCards();
  });

  it('approves, mounts, revises, disposes session dynamic plugins and confirms recommendation ActionCards', async () => {
    let listener: ((frame: EventStreamFrameDto) => void) | null = null;
    vi.mocked(subscribeHostEvents).mockImplementation((_topics, cb) => {
      listener = cb;
      return () => {
        listener = null;
      };
    });

    const registry = new SlotRegistry();
    registry.defineSlot('conversation.composer', 'chain');
    registry.defineSlot('conversation.chat.turnTail', 'list');
    const onNotify = vi.fn();
    const onAssemblyChanged = vi.fn().mockResolvedValue(undefined);

    render(
      <Harness
        registry={registry}
        sessionId="s1"
        onNotify={onNotify}
        onAssemblyChanged={onAssemblyChanged}
      />,
    );

    // 1. Propose session dynamic plugin v1 -> approval card in conversation.composer
    act(() => {
      listener?.({
        seq: 1,
        event_id: 'e1',
        topic: 'host.session_plugin.proposed',
        source_plugin: 'host',
        tenant_id: 'default',
        trace_id: 'tr1',
        timestamp_ms: 1000,
        payload: {
          plugin_id: 'acme.dyn',
          rev: 'v1',
          session_id: 's1',
          title: 'Dynamic Chart',
          description: 'Renders chart',
          tools: ['chart_calc'],
          ui_slot: {
            slot: 'conversation.chat.turnTail',
            entry_id: 'chart-entry',
            html: '<p>v1</p>',
          },
        },
      });
    });

    await waitFor(() => {
      expect(screen.getByTestId('session-plugin-approval-card')).toBeTruthy();
    });
    fireEvent.click(screen.getByTestId('session-plugin-approve-btn'));
    expect(hostApiClient.approveSessionPlugin).toHaveBeenCalledWith('s1', {
      plugin_id: 'acme.dyn',
      rev: 'v1',
      reason: null,
    });

    // 2. Mounted event mounts sandboxed iframe and removes approval card
    act(() => {
      listener?.({
        seq: 2,
        event_id: 'e2',
        topic: 'host.session_plugin.mounted',
        source_plugin: 'host',
        tenant_id: 'default',
        trace_id: 'tr2',
        timestamp_ms: 1001,
        payload: {
          plugin_id: 'acme.dyn',
          rev: 'v1',
          session_id: 's1',
          title: 'Dynamic Chart',
          description: 'Renders chart',
          tools: ['chart_calc'],
          ui_slot: {
            slot: 'conversation.chat.turnTail',
            entry_id: 'chart-entry',
            html: '<p>v1</p>',
          },
        },
      });
    });

    await waitFor(() => {
      const iframe = screen.getByTestId('session-plugin-iframe');
      expect(iframe.getAttribute('data-rev')).toBe('v1');
      expect(screen.queryByTestId('session-plugin-approval-card')).toBeNull();
    });

    // 3. Render error reported to Host for next Agent turn
    act(() => {
      registry.recordRenderError({
        slot: 'conversation.chat.turnTail',
        entry_id: 'chart-entry',
        plugin_id: 'acme.dyn',
        rev: 'v1',
        session_id: 's1',
        error_name: 'TypeError',
        message: 'chart data undefined',
        timestamp_ms: 1002,
      });
    });
    expect(hostApiClient.reportSessionPluginRenderError).toHaveBeenCalledTimes(1);

    // 4. Session disposal unmounts iframe
    act(() => {
      listener?.({
        seq: 3,
        event_id: 'e3',
        topic: 'host.session_plugin.disposed',
        source_plugin: 'host',
        tenant_id: 'default',
        trace_id: 'tr3',
        timestamp_ms: 1003,
        payload: { session_id: 's1', disposed_count: 1 },
      });
    });
    await waitFor(() => {
      expect(screen.queryByTestId('session-plugin-iframe')).toBeNull();
    });

    // 5. Plugin recommendation ActionCard triggers Host togglePlugin on confirmation
    act(() => {
      listener?.({
        seq: 4,
        event_id: 'e4',
        topic: 'host.plugin.recommended',
        source_plugin: 'host',
        tenant_id: 'default',
        trace_id: 'tr4',
        timestamp_ms: 1004,
        payload: {
          recommendation_id: 'rec-1',
          session_id: 's1',
          plugin_id: 'agistack.observability',
          title: 'Observability',
          reason: 'Inspect live telemetry',
          action: 'enable',
          permissions: [],
        },
      });
    });
    await waitFor(() => {
      expect(screen.getByTestId('plugin-recommendation-card')).toBeTruthy();
    });
    fireEvent.click(screen.getByTestId('plugin-recommend-confirm-btn'));
    await waitFor(() => {
      expect(hostApiClient.togglePlugin).toHaveBeenCalledWith('agistack.observability', {
        enabled: true,
      });
      expect(onAssemblyChanged).toHaveBeenCalledTimes(1);
    });
  });
});
