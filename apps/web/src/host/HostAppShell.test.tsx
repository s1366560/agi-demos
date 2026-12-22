import React from 'react';
import { usePluginSdk } from '@agistack/plugin-ui-sdk';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { DeclarativeViewRenderer } from '@/host/DeclarativeViewRenderer';
import { HostAppShell } from '@/host/HostAppShell';
import { usePanel } from './notifications/panels';
import {
  clientPluginRegistry,
  createPluginUiSdk,
  type HostViewContext,
  type PluginUiSdk,
} from '@/host/PluginUiSdk';
import { SandboxIframeHost } from '@/host/SandboxIframeHost';
import { UnifiedSettingsAssembler } from '@/host/UnifiedSettingsAssembler';
import { hostApiClient } from '@/services/hostApiClient';
import { SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';

const samplePrincipal: PrincipalDto = {
  user_id: 'usr-admin',
  email: 'admin@agistack.local',
  tenant_id: 'default',
  role: 'owner',
  permissions: ['*'],
  auth_method: 'local',
};

const baseAssembly: UiAssemblyDto = {
  active_plugins: ['demo.alpha', 'demo.declarative', 'demo.sandbox'],
  views: [
    {
      plugin_id: 'demo.alpha',
      plugin_name: 'Alpha Plugin',
      full_view_id: 'demo.alpha:main',
      view: {
        id: 'main',
        title: 'Alpha Studio',
        description: 'Client module plugin view',
        icon: 'box',
        nav_group: 'workspace',
        order: 10,
        chrome: 'standard',
        renderer: 'client_module',
        entry: null,
        declarative_spec: null,
      },
      asset_url: null,
      module_url: null,
    },
    {
      plugin_id: 'demo.declarative',
      plugin_name: 'Text Metrics',
      full_view_id: 'demo.declarative:analyzer',
      view: {
        id: 'analyzer',
        title: 'Text Analyzer',
        description: 'Zero-code declarative plugin view',
        icon: 'file-text',
        nav_group: 'workspace',
        order: 20,
        chrome: 'standard',
        renderer: 'declarative',
        entry: null,
        declarative_spec: {
          title: 'Text Metrics Analyzer',
          action: {
            label: 'Analyze',
            method: 'POST',
            path: '/analyze',
            fields: [
              { name: 'text', label: 'Input Text', type: 'textarea', placeholder: 'Enter text...' },
            ],
          },
        },
      },
      asset_url: null,
      module_url: null,
    },
    {
      plugin_id: 'demo.sandbox',
      plugin_name: 'JSON Playground',
      full_view_id: 'demo.sandbox:playground',
      view: {
        id: 'playground',
        title: 'JSON Playground',
        description: 'Sandboxed third-party HTML UI',
        icon: 'braces',
        nav_group: 'workspace',
        order: 30,
        chrome: 'standard',
        renderer: 'sandbox_iframe',
        entry: 'ui/index.html',
        declarative_spec: null,
      },
      asset_url: '/api/v1/plugins/demo.sandbox/assets/ui/index.html',
      module_url: null,
    },
  ],
  slots: [],
  commands: [
    {
      plugin_id: 'demo.alpha',
      command: {
        id: 'open-alpha',
        title: 'Open Alpha Studio',
        keywords: ['alpha'],
        view_id: 'main',
        event_topic: null,
      },
    },
  ],
  settings_sections: [
    {
      plugin_id: 'demo.alpha',
      plugin_name: 'Alpha Plugin',
      description: 'Alpha plugin settings',
      scope: 'tenant',
      category: 'extensions',
      schema: {
        type: 'object',
        properties: {
          endpoint: { type: 'string', title: 'Endpoint URL' },
          api_token: { type: 'string', title: 'API Token' },
        },
      },
      ui_schema: {},
      secret_fields: ['api_token'],
      settings_view: null,
      settings_asset_url: null,
      value: { endpoint: 'https://alpha.example', api_token: '[REDACTED]' },
    },
  ],
};

class StubWebSocket {
  static OPEN = 1;
  readyState = 1;
  onopen: (() => void) | null = null;
  onclose: (() => void) | null = null;
  onmessage: ((ev: { data: string }) => void) | null = null;
  onerror: (() => void) | null = null;
  send = vi.fn();
  close = vi.fn();
}

describe('HostAppShell & Zero-Privilege Frontend Assembly', () => {
  const disposers: (() => void)[] = [];
  const origWebSocket = globalThis.WebSocket;

  beforeEach(() => {
    vi.restoreAllMocks();
    (globalThis as unknown as { WebSocket: unknown }).WebSocket = StubWebSocket;
    vi.spyOn(hostApiClient, 'getHealth').mockResolvedValue({
      status: 'ok',
      profile: 'desktop',
      version: '0.2.0',
      active_capabilities: [],
      active_plugins: ['demo.alpha', 'demo.declarative', 'demo.sandbox'],
    });
    vi.spyOn(hostApiClient, 'getPrincipal').mockResolvedValue(samplePrincipal);
    vi.spyOn(hostApiClient, 'getUiAssembly').mockResolvedValue(baseAssembly);
  });

  afterEach(() => {
    while (disposers.length > 0) {
      disposers.pop()?.();
    }
    (globalThis as unknown as { WebSocket: unknown }).WebSocket = origWebSocket;
  });

  it('keeps a settings issue addressable after removing an unrelated provider', async () => {
    disposers.push(clientPluginRegistry.registerProvider({ pluginId:'demo.declarative', order:1, provider:({children}) => <>{children}</> }));
    disposers.push(clientPluginRegistry.registerView('demo.alpha:main', ({ host }) => {
      const panel = usePanel('config:demo.alpha', false);
      return <><button onClick={() => { panel.report('write','notice.checkChange'); void host.onAssemblyChanged(); }}>Change plugins</button>
        <button onClick={() => panel.resolve('write')}>Verify change</button></>;
    }));
    const next = { ...baseAssembly, active_plugins:['demo.alpha'], views:[baseAssembly.views[0]] };
    vi.mocked(hostApiClient.getUiAssembly).mockResolvedValueOnce(baseAssembly).mockResolvedValue(next);
    render(<SlotRegistryProvider registry={new SlotRegistry()}><HostAppShell /></SlotRegistryProvider>);
    fireEvent.click(await screen.findByText('Change plugins'));
    await waitFor(() => expect(screen.queryByTestId('nav-view-demo.declarative:analyzer')).toBeNull());
    expect(screen.getByRole('button', {name:/Notifications, items/})).toBeVisible();
    fireEvent.click(screen.getByText('Verify change'));
    expect(screen.getByRole('button', {name:'Notifications'})).toBeVisible();
  });

  it('opens notifications without the sidebar and keeps identity verification in the active layer', async () => {
    disposers.push(clientPluginRegistry.registerView('demo.alpha:main', () => <div>Editor</div>));
    render(<SlotRegistryProvider registry={new SlotRegistry()}><HostAppShell /></SlotRegistryProvider>);
    const bell = await screen.findByRole('button', { name:'Notifications' });
    fireEvent.click(screen.getByRole('button', { name:'Collapse sidebar' }));
    fireEvent.keyDown(window, { ctrlKey:true, key:'k' });
    const search = screen.getByLabelText('Filter commands');
    fireEvent.change(search, { target:{ value:'notifications' } });
    fireEvent.keyDown(search, { key:'Enter' });
    const panel = screen.getByRole('dialog', { name:'Notifications' });
    fireEvent.keyDown(panel, {key:'Escape'});
    expect(bell).toHaveFocus();
    act(() => window.dispatchEvent(new Event('agistack:identity-check')));
    expect(screen.getByRole('alert')).toHaveTextContent('Writes are paused.');
    fireEvent.keyDown(window, { ctrlKey:true, key:',' });
    expect(screen.getByTestId('settings-modal')).toContainElement(screen.getByRole('alert'));
    expect(screen.getAllByText(/Writes are paused/)).toHaveLength(1);
    await act(async () => { window.dispatchEvent(new Event('agistack:identity-ok')); });
    expect(screen.queryByText(/Writes are paused/)).toBeNull();
  });

  it('dynamically assembles plugin views, sandboxed iframes, declarative views, and sidebar widgets from /api/v1/ui/assembly', async () => {
    disposers.push(
      clientPluginRegistry.registerView('demo.alpha:main', ({ sdk }) => (
        <div data-testid="alpha-client-view">Alpha Mounted ({sdk.pluginId}) via {usePluginSdk().pluginId}</div>
      )),
    );
    disposers.push(
      clientPluginRegistry.registerSidebarWidget({
        pluginId: 'demo.alpha',
        id: 'alpha-sidebar',
        order: 1,
        component: () => <div data-testid="alpha-sidebar-widget">Alpha Sidebar {usePluginSdk().pluginId}</div>,
      }),
    );

    const reg = new SlotRegistry();
    render(
      <SlotRegistryProvider registry={reg}>
        <HostAppShell />
      </SlotRegistryProvider>,
    );

    await waitFor(() => {
      expect(screen.getByTestId('nav-view-demo.alpha:main')).toBeInTheDocument();
      expect(screen.getByTestId('nav-view-demo.declarative:analyzer')).toBeInTheDocument();
      expect(screen.getByTestId('nav-view-demo.sandbox:playground')).toBeInTheDocument();
      expect(screen.getByTestId('alpha-client-view')).toHaveTextContent('Alpha Mounted (demo.alpha) via demo.alpha');
      expect(screen.getByTestId('alpha-sidebar-widget')).toHaveTextContent('Alpha Sidebar demo.alpha');
    });

    // Switch to sandbox_iframe view and verify strict opaque sandbox without allow-same-origin
    fireEvent.click(screen.getByTestId('nav-view-demo.sandbox:playground'));
    const iframeHost = await screen.findByTestId('sandbox-iframe-host-demo.sandbox');
    const iframe = iframeHost.querySelector('iframe');
    expect(iframe).not.toBeNull();
    expect(iframe?.getAttribute('sandbox')).toBe('allow-scripts');
    expect(iframe?.getAttribute('src')).toBe('/api/v1/plugins/demo.sandbox/assets/ui/index.html');

    // Switch to declarative view
    fireEvent.click(screen.getByTestId('nav-view-demo.declarative:analyzer'));
    expect(await screen.findByTestId('declarative-view-demo.declarative')).toBeInTheDocument();

    // Switch to Host Unified Settings Assembler
    fireEvent.click(screen.getByTestId('nav-host:settings'));
    expect(await screen.findByTestId('general-settings-pane')).toBeInTheDocument();
    expect(screen.queryByTestId('schema-settings-demo.alpha')).toBeNull();
  });

  it('isolates crashing plugin views via SlotEntryBoundary without crashing Host navigation', async () => {
    const consoleSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    const CrashingView = (): React.JSX.Element => {
      throw new Error('simulated plugin crash');
    };
    disposers.push(clientPluginRegistry.registerView('demo.alpha:main', CrashingView));

    render(
      <SlotRegistryProvider registry={new SlotRegistry()}>
        <HostAppShell />
      </SlotRegistryProvider>,
    );

    await waitFor(() => {
      expect(screen.getByTestId('plugin-view-crashed')).toBeInTheDocument();
    });

    // Host Platform navigation remains completely responsive
    fireEvent.click(screen.getByTestId('nav-host:settings'));
    expect(await screen.findByTestId('general-settings-pane')).toBeInTheDocument();
    consoleSpy.mockRestore();
  });

  it('dispatches DeclarativeViewRenderer submissions through PluginUiSdk scoped route', async () => {
    const fetchMock = vi.fn().mockResolvedValue({ words: 3, chars: 15 });
    const sdk: PluginUiSdk = {
      ...createPluginUiSdk('demo.declarative', {
        getPrincipal: () => samplePrincipal,
        navigate: vi.fn(),
        notify: vi.fn(),
      }),
      routes: {
        stream: vi.fn(),
        url: (p) => `/api/v1/p/demo.declarative${p}`,
        fetch: fetchMock,
      },
    };

    render(
      <DeclarativeViewRenderer
        pluginId="demo.declarative"
        title="Text Analyzer"
        spec={baseAssembly.views[1].view.declarative_spec}
        sdk={sdk}
      />,
    );

    fireEvent.change(screen.getByLabelText('Input Text'), {
      target: { value: 'hello zero priv' },
    });
    fireEvent.click(screen.getByText('Analyze'));

    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledWith(
        '/analyze',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({ text: 'hello zero priv' }),
        }),
      );
      expect(screen.getByTestId('declarative-result-demo.declarative')).toHaveTextContent(
        '"words": 3',
      );
    });
  });

  it('bridges SandboxIframeHost postMessage SDK requests and responds cleanly', async () => {
    const notifySpy = vi.fn();
    const sdk = createPluginUiSdk('demo.sandbox', {
      getPrincipal: () => samplePrincipal,
      navigate: vi.fn(),
      notify: notifySpy,
    });

    const { container } = render(
      <SandboxIframeHost
        pluginId="demo.sandbox"
        title="JSON Playground"
        assetUrl="/api/v1/plugins/demo.sandbox/assets/ui/index.html"
        sdk={sdk}
      />,
    );

    const iframe = container.querySelector('iframe') as HTMLIFrameElement;
    expect(iframe.getAttribute('sandbox')).toBe('allow-scripts');
    const mockPostMessage = vi.fn();
    Object.defineProperty(iframe, 'contentWindow', {
      value: { postMessage: mockPostMessage },
      configurable: true,
    });

    act(() => {
      window.dispatchEvent(
        new MessageEvent('message', {
          source: iframe.contentWindow,
          data: {
            type: 'agistack:sdk:request',
            id: 42,
            method: 'ui.notify',
            params: { message: 'hello from sandbox iframe' },
          },
        }),
      );
    });

    await waitFor(() => {
      expect(notifySpy).not.toHaveBeenCalled();
      expect(mockPostMessage).toHaveBeenCalledWith(
        { type: 'agistack:sdk:response', id: 42, result: { ok: true } },
        '*',
      );
    });
  });

  it('removes disabled surfaces immediately and restores the selected view after a hot upgrade', async () => {
    disposers.push(
      clientPluginRegistry.registerView('demo.alpha:main', ({ host }) => (
        <button
          type="button"
          data-testid="trigger-assembly-refresh"
          onClick={() => void host.onAssemblyChanged()}
        >
          Refresh Assembly
        </button>
      )),
    );
    disposers.push(
      clientPluginRegistry.registerSidebarWidget({
        pluginId: 'demo.alpha',
        id: 'alpha-sidebar',
        order: 1,
        component: () => <div data-testid="alpha-sidebar-widget">Alpha Sidebar</div>,
      }),
    );

    const reducedAssembly: UiAssemblyDto = {
      ...baseAssembly,
      active_plugins: ['demo.declarative'],
      views: [baseAssembly.views[1]],
      settings_sections: [],
    };
    const asmSpy = vi
      .spyOn(hostApiClient, 'getUiAssembly')
      .mockResolvedValueOnce(baseAssembly)
      .mockResolvedValueOnce(reducedAssembly)
      .mockResolvedValue(baseAssembly);

    render(
      <SlotRegistryProvider registry={new SlotRegistry()}>
        <HostAppShell />
      </SlotRegistryProvider>,
    );

    await waitFor(() => {
      expect(screen.getByTestId('nav-view-demo.alpha:main')).toBeInTheDocument();
      expect(screen.getByTestId('alpha-sidebar-widget')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByTestId('trigger-assembly-refresh'));

    await waitFor(() => {
      expect(asmSpy).toHaveBeenCalledTimes(2);
      expect(screen.queryByTestId('nav-view-demo.alpha:main')).not.toBeInTheDocument();
      expect(screen.queryByTestId('alpha-sidebar-widget')).not.toBeInTheDocument();
      expect(screen.getByTestId('declarative-view-demo.declarative')).toBeInTheDocument();
    });
    fireEvent(window, new Event('online'));
    await screen.findByTestId('trigger-assembly-refresh');
    expect(screen.queryByTestId('declarative-view-demo.declarative')).not.toBeInTheDocument();
  });

  it('saves plugin settings through UnifiedSettingsAssembler and refreshes assembly', async () => {
    vi.spyOn(hostApiClient, 'getPluginConfigVersioned').mockResolvedValue({
      plugin_id: 'demo.alpha', revision: 1, patchRevision: 9, config: baseAssembly.settings_sections[0].value,
    });
    const updateSpy = vi.spyOn(hostApiClient, 'updatePluginConfig').mockResolvedValue({
      plugin_id: 'demo.alpha',
      config: { endpoint: 'https://updated.example', api_token: '[REDACTED]' },
      revision: 2,
    });
    const refreshSpy = vi.fn().mockResolvedValue(undefined);
    const notifySpy = vi.fn();

    render(
      <SlotRegistryProvider registry={new SlotRegistry()}>
        <UnifiedSettingsAssembler
          section={baseAssembly.settings_sections[0]} canManageConfig
          principal={samplePrincipal}
          onNavigateView={vi.fn()}
          onNotify={notifySpy}
          onRefreshAssembly={refreshSpy}
        />
      </SlotRegistryProvider>,
    );

    const endpointInput = await screen.findByDisplayValue('https://alpha.example');
    fireEvent.change(endpointInput, { target: { value: 'https://updated.example' } });
    fireEvent.click(screen.getByText('Save Settings'));

    await waitFor(() => {
      expect(updateSpy).toHaveBeenCalledWith(
        'demo.alpha',
        expect.objectContaining({
          config: expect.objectContaining({ endpoint: 'https://updated.example' }), expected_revision: 1, expected_patch_revision: 9,
        }),
      );
      expect(refreshSpy).toHaveBeenCalled();
    });
  });

  it('suppresses host workspace header when view declares chrome=fullscreen without hardcoded plugin IDs', async () => {
    disposers.push(
      clientPluginRegistry.registerView('demo.alpha:main', () => (
        <div data-testid="alpha-fullscreen-view">Fullscreen Studio</div>
      )),
    );
    const fullscreenAssembly: UiAssemblyDto = {
      ...baseAssembly,
      views: [
        {
          ...baseAssembly.views[0],
          view: {
            ...baseAssembly.views[0].view,
            chrome: 'fullscreen',
          },
        },
        ...baseAssembly.views.slice(1),
      ],
    };
    vi.spyOn(hostApiClient, 'getUiAssembly').mockResolvedValue(fullscreenAssembly);

    render(
      <SlotRegistryProvider registry={new SlotRegistry()}>
        <HostAppShell />
      </SlotRegistryProvider>,
    );

    await waitFor(() => {
      expect(screen.getByTestId('alpha-fullscreen-view')).toBeInTheDocument();
    });
    expect(screen.queryByTestId('host-workspace-header')).not.toBeInTheDocument();

    fireEvent.click(screen.getByTestId('nav-view-demo.declarative:analyzer'));
    await waitFor(() => {
      expect(screen.getByTestId('host-workspace-header')).toBeInTheDocument();
    });
  });

  it('gates Host SSE subscription on principal permissions so Cloud viewer never opens /api/v1/events/stream', async () => {
    const openedUrls: string[] = [];
    class SpyEventSource {
      onopen: (() => void) | null = null;
      onmessage: ((ev: { data: string }) => void) | null = null;
      onerror: (() => void) | null = null;
      constructor(url: string) {
        openedUrls.push(url);
      }
      close(): void {}
    }
    const origEs = globalThis.EventSource;
    (globalThis as unknown as { EventSource: unknown }).EventSource = SpyEventSource;

    try {
      const viewerPrincipal: PrincipalDto = {
        user_id: 'usr-viewer',
        email: 'viewer@cloud.test',
        tenant_id: 'acme',
        role: 'viewer',
        permissions: ['agistack.agent-runtime:read'],
        auth_method: 'jwt',
      };
      vi.spyOn(hostApiClient, 'getPrincipal').mockResolvedValue(viewerPrincipal);

      const { unmount } = render(
        <SlotRegistryProvider registry={new SlotRegistry()}>
          <HostAppShell />
        </SlotRegistryProvider>,
      );

      await waitFor(() => {
        expect(screen.getByTestId('nav-view-demo.alpha:main')).toBeInTheDocument();
      });
      expect(openedUrls).toHaveLength(1);
      expect(openedUrls.shift()).toContain('/api/v1/ui/stream?topics=host.ui.changed');
      unmount();

      // Member with host:events:inspect DOES open the multiplexed SSE stream.
      const memberPrincipal: PrincipalDto = {
        ...viewerPrincipal,
        role: 'member',
        permissions: ['host:events:inspect'],
      };
      vi.spyOn(hostApiClient, 'getPrincipal').mockResolvedValue(memberPrincipal);

      render(
        <SlotRegistryProvider registry={new SlotRegistry()}>
          <HostAppShell />
        </SlotRegistryProvider>,
      );

      await waitFor(() => {
        expect(openedUrls).toHaveLength(1);
      });
      expect(openedUrls[0]).toContain('/api/v1/events/stream?topics=');
      expect(openedUrls[0]).toContain('host.ui.changed');
    } finally {
      (globalThis as unknown as { EventSource: unknown }).EventSource = origEs;
    }
  });

  it('caches per-plugin PluginUiSdk stably across shell updates and isolates crashing ClientPluginProviders', async () => {
    const seenSdks: PluginUiSdk[] = [];
    const seenHosts: HostViewContext[] = [];
    let providerUnmounted = false;
    let triggerProviderLocalTick: (() => void) | null = null;

    disposers.push(
      clientPluginRegistry.registerProvider({
        pluginId: 'demo.alpha',
        order: 1,
        provider: ({ children }) => {
          const [tick, setTick] = React.useState(0);
          triggerProviderLocalTick = () => setTick((t) => t + 1);
          React.useEffect(() => {
            return () => {
              providerUnmounted = true;
            };
          }, []);
          return <div data-provider-tick={tick}>{children}</div>;
        },
      }),
    );

    disposers.push(
      clientPluginRegistry.registerProvider({
        pluginId: 'demo.declarative',
        order: 2,
        provider: () => {
          throw new Error('boom provider crash');
        },
      }),
    );

    disposers.push(
      clientPluginRegistry.registerView('demo.alpha:main', ({ sdk, host }) => {
        seenSdks.push(sdk);
        seenHosts.push(host);
        return (
          <div data-testid="alpha-stable-view">
            <button
              type="button"
              data-testid="emit-notice"
              onClick={() => host.onNotify('hello notice')}
            >
              Notify
            </button>
          </div>
        );
      }),
    );

    const errSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    try {
      const { unmount } = render(
        <SlotRegistryProvider registry={new SlotRegistry()}>
          <HostAppShell />
        </SlotRegistryProvider>,
      );

      // Even though demo.declarative's provider threw, HostAppShell still renders demo.alpha:main!
      await waitFor(() => {
        expect(screen.getByTestId('alpha-stable-view')).toBeInTheDocument();
      });

      const settledSdk = seenSdks[seenSdks.length - 1];
      const settledHost = seenHosts[seenHosts.length - 1];
      const renderCountBeforeTick = seenHosts.length;
      expect(settledSdk.auth.getPrincipal()?.user_id).toBe('usr-admin');

      // Local state tick inside ClientPluginProvider does NOT invalidate HostViewContext or PluginUiSdk
      act(() => {
        triggerProviderLocalTick?.();
      });
      expect(seenHosts.length).toBe(renderCountBeforeTick);
      expect(seenSdks[seenSdks.length - 1]).toBe(settledSdk);
      expect(seenHosts[seenHosts.length - 1]).toBe(settledHost);

      // An undeclared plugin cannot display a shell notification.
      fireEvent.click(screen.getByTestId('emit-notice'));
      expect(screen.queryByText('hello notice')).toBeNull();
      fireEvent.click(screen.getByRole('button', {name:/Notifications/}));
      expect(screen.queryByText('hello notice')).toBeNull();
      expect(seenSdks[seenSdks.length - 1]).toBe(settledSdk);
      expect(seenHosts[seenHosts.length - 1]).toBe(settledHost);

      unmount();
      expect(providerUnmounted).toBe(true);
    } finally {
      errSpy.mockRestore();
    }
  });

  it('mounts React.lazy plugin views inside Suspense and isolates rejected lazy chunks via SlotEntryBoundary', async () => {
    let resolveLazy!: (mod: { default: React.ComponentType }) => void;
    const LazyGood = React.lazy(
      () =>
        new Promise<{ default: React.ComponentType }>((resolve) => {
          resolveLazy = resolve;
        }),
    );
    const LazyBad = React.lazy(() => Promise.reject(new Error('chunk load failed')));

    disposers.push(
      clientPluginRegistry.registerView('demo.alpha:main', () => <LazyGood />),
    );
    disposers.push(
      clientPluginRegistry.registerView('demo.declarative:analyzer', () => <LazyBad />),
    );
    vi.spyOn(hostApiClient, 'getUiAssembly').mockResolvedValue({
      ...baseAssembly,
      views: [
        baseAssembly.views[0],
        {
          ...baseAssembly.views[1],
          view: { ...baseAssembly.views[1].view, renderer: 'client_module' },
        },
      ],
    });

    const errSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    try {
      render(
        <SlotRegistryProvider registry={new SlotRegistry()}>
          <HostAppShell />
        </SlotRegistryProvider>,
      );

      // Loading fallback appears while lazy chunk is pending
      await waitFor(() => {
        expect(screen.getByText('Loading...')).toBeInTheDocument();
      });

      // Resolving chunk mounts the lazy plugin view
      act(() => {
        resolveLazy({
          default: () => <div data-testid="lazy-resolved-view">Loaded Lazy View</div>,
        });
      });
      await waitFor(() => {
        expect(screen.getByTestId('lazy-resolved-view')).toBeInTheDocument();
      });

      // Navigating to a rejecting lazy view triggers outer SlotEntryBoundary fallback
      fireEvent.click(screen.getByTestId('nav-view-demo.declarative:analyzer'));
      await waitFor(() => {
        expect(screen.getByTestId('plugin-view-crashed')).toBeInTheDocument();
      });
    } finally {
      errSpy.mockRestore();
    }
  });

  it('transitions cleanly across 1280px docked -> 768px docked -> 767px overlay drawer -> backdrop close -> reopen -> 1280px docked', async () => {
    const origInnerWidth = window.innerWidth;
    const setViewport = (width: number) => {
      Object.defineProperty(window, 'innerWidth', { value: width, configurable: true });
      act(() => {
        window.dispatchEvent(new Event('resize'));
      });
    };

    try {
      Object.defineProperty(window, 'innerWidth', { value: 1280, configurable: true });
      render(
        <SlotRegistryProvider registry={new SlotRegistry()}>
          <HostAppShell />
        </SlotRegistryProvider>,
      );

      await waitFor(() => {
        expect(screen.getByTestId('host-sidebar')).toBeInTheDocument();
        expect(screen.getByTestId('nav-view-demo.alpha:main')).toBeInTheDocument();
      });

      const shell = screen.getByTestId('host-app-shell');

      // 1280px: docked desktop layout with resize separator and no backdrop
      expect(shell.className).not.toContain('left-overlay-mode');
      expect(screen.queryByTestId('sidebar-drawer-backdrop')).not.toBeInTheDocument();
      expect(screen.getByRole('separator', { name: 'Resize left sidebar' })).toBeInTheDocument();

      // 768px: exact boundary still docked with resize separator and no backdrop
      setViewport(768);
      expect(shell.className).not.toContain('left-overlay-mode');
      expect(screen.queryByTestId('sidebar-drawer-backdrop')).not.toBeInTheDocument();
      expect(screen.getByTestId('host-sidebar')).toBeInTheDocument();
      expect(screen.getByRole('separator', { name: 'Resize left sidebar' })).toBeInTheDocument();

      // 767px: overlay drawer mode with backdrop, single-column grid, and no desktop drag separator
      setViewport(767);
      await waitFor(() => {
        expect(screen.getByTestId('sidebar-drawer-backdrop')).toBeInTheDocument();
      });
      expect(shell.className).toContain('left-overlay-mode');
      expect(shell.style.gridTemplateColumns).toBe('minmax(0px, 1fr)');
      expect(screen.getByTestId('host-sidebar')).toBeInTheDocument();
      expect(
        screen.queryByRole('separator', { name: 'Resize left sidebar' }),
      ).not.toBeInTheDocument();

      // Clicking backdrop closes the overlay drawer
      fireEvent.click(screen.getByTestId('sidebar-drawer-backdrop'));
      await waitFor(() => {
        expect(screen.queryByTestId('sidebar-drawer-backdrop')).not.toBeInTheDocument();
        expect(screen.queryByTestId('host-sidebar')).not.toBeInTheDocument();
      });

      // Clicking Open sidebar reopens the overlay drawer at 767px
      fireEvent.click(screen.getByRole('button', { name: 'Open sidebar' }));
      await waitFor(() => {
        expect(screen.getByTestId('sidebar-drawer-backdrop')).toBeInTheDocument();
        expect(screen.getByTestId('host-sidebar')).toBeInTheDocument();
      });
      expect(shell.className).toContain('left-overlay-mode');
      expect(
        screen.queryByRole('separator', { name: 'Resize left sidebar' }),
      ).not.toBeInTheDocument();

      // Resizing back to 1280px restores docked layout with drag separator and no backdrop
      setViewport(1280);
      await waitFor(() => {
        expect(screen.queryByTestId('sidebar-drawer-backdrop')).not.toBeInTheDocument();
      });
      expect(shell.className).not.toContain('left-overlay-mode');
      expect(screen.getByTestId('host-sidebar')).toBeInTheDocument();
      expect(screen.getByRole('separator', { name: 'Resize left sidebar' })).toBeInTheDocument();
    } finally {
      Object.defineProperty(window, 'innerWidth', { value: origInnerWidth, configurable: true });
    }
  });
});
