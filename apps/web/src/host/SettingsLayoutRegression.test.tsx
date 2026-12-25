import fs from 'node:fs';
import path from 'node:path';
import type { ComponentType } from 'react';
import { act, cleanup, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { UiAssemblySettingsSectionDto } from '@/generated/UiAssemblySettingsSectionDto';
import { AgentProvider } from '@/plugins/packages/AgentProvider';
import { PackageBindings, type Bindings } from '@/plugins/packages/composition';
import { McpView } from '@/plugins/packages/McpView';
import { SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';
import { frameComponent } from './frame/ModuleFrame';
import { configureSettingsSurface, observePreferencesHeight } from './frame/guest';
import { GeneralSettingsContributions } from './settings/GeneralSettingsContributions';
import { UnifiedSettingsAssembler } from './UnifiedSettingsAssembler';
import * as graph from './clientBootGraph';

function mockSdk(pluginId: string): PluginUiSdk {
  return {
    pluginId,
    scope: {
      getSnapshot: () => ({
        locale: 'en',
        tenantId: 'default',
        projectId: 'default',
        sessionId: null,
        workspaceId: null,
        folderCount: 0,
        projections: {},
      }),
      subscribe: () => () => {},
    },
    ui: {
      Markdown: () => null,
      translate: (key: string) => key,
      navigate: vi.fn(),
      notify: vi.fn(),
      publishNotice: vi.fn(),
      withdrawNotice: vi.fn(),
    },
    auth: { getPrincipal: () => null },
    commands: { available: () => false, execute: vi.fn() },
    routes: {
      url: (p: string) => p,
      fetch: vi.fn(),
      stream: vi.fn(),
      openWebSocket: vi.fn(),
    },
    assets: { url: (p: string) => p },
    events: { publish: vi.fn(), subscribe: () => () => {} },
    settings: { get: vi.fn(), update: vi.fn() },
  } as unknown as PluginUiSdk;
}

function makeResources() {
  return { modules: {}, styles: [] };
}

async function connectTestFrame(iframe: HTMLIFrameElement): Promise<MessagePort> {
  const instance = new URL(iframe.src, 'http://localhost').hash.slice(1);
  const { port1, port2 } = new MessageChannel();
  act(() => {
    window.dispatchEvent(
      new MessageEvent('message', {
        origin: 'null',
        source: iframe.contentWindow,
        data: { type: 'agistack:frame-ready', instance },
        ports: [port2],
      }),
    );
  });
  return port1;
}

describe('Settings layout & iframe scroll regressions', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('applies .settings-assembler-host on UnifiedSettingsAssembler for embedded settings modules', async () => {
    const id = 'agistack.llm-router';
    const moduleUrl = `/api/v1/plugins/${id}/modules/${'a'.repeat(64)}/ui/client.mjs`;
    const section: UiAssemblySettingsSectionDto = {
      plugin_id: id,
      plugin_name: 'Models',
      description: '',
      scope: 'tenant',
      category: 'models',
      placement: 'settings',
      schema: null,
      ui_schema: {},
      secret_fields: [],
      value: {},
      settings_view: {
        id: 'models-config',
        title: 'Models',
        description: '',
        icon: '',
        nav_group: 'settings',
        order: 0,
        chrome: 'standard',
        renderer: 'client_module',
        entry: 'ui/client.mjs',
        declarative_spec: null,
      },
      settings_asset_url: null,
      settings_module_url: moduleUrl,
    };

    const Frame = frameComponent({
      entry: moduleUrl,
      resources: makeResources(),
      surface: 'settings',
      name: 'models-config',
      config: {},
    });
    vi.spyOn(graph, 'loadClientEntry').mockResolvedValue({
      moduleUrl,
      config: {},
      exports: {
        agistackUi: {
          sdkVersion: 1,
          settings: { 'models-config': Frame },
        },
      },
    });

    render(
      <UnifiedSettingsAssembler
        section={section}
        principal={null}
        onNavigateView={vi.fn()}
        onRefreshAssembly={vi.fn()}
        onNotify={vi.fn()}
      />,
    );

    const host = screen.getByTestId('unified-settings-assembler');
    expect(host).toHaveClass('settings-assembler-host');

    const iframe = await waitFor(() => {
      const node = host.querySelector<HTMLIFrameElement>('iframe[data-plugin-frame="agistack.llm-router"]');
      expect(node).not.toBeNull();
      return node!;
    });
    expect(iframe.style.flex).toBe('1 1 auto');
    expect(iframe.style.height).toBe('100%');
    expect(iframe.style.minHeight).toBe('min(240px, 100%)');
  });

  it('auto-fits agent-preferences iframe above 260px while preserving views, inline, and plan caps', async () => {
    const sdk = mockSdk('agistack.agent-runtime');
    const PrefsFrame = frameComponent({
      entry: '/agent.mjs',
      resources: makeResources(),
      surface: 'views',
      name: 'chat',
      config: {},
    }) as ComponentType<Record<string, unknown>>;

    const prefs = render(
      <PrefsFrame
        sdk={sdk}
        channel={{ kind: 'agent-preferences', state: {} }}
      />,
    );
    const prefIframe = prefs.container.querySelector<HTMLIFrameElement>('iframe[data-channel="agent-preferences"]')!;
    expect(prefIframe.style.flex).toBe('0 0 auto');
    expect(prefIframe.style.height).toBe('260px');

    const port = await connectTestFrame(prefIframe);
    act(() => {
      port.postMessage({ method: 'height', args: [384] });
    });
    await waitFor(() => expect(prefIframe.style.height).toBe('384px'));

    act(() => {
      port.postMessage({ method: 'height', args: [1800] });
    });
    await waitFor(() => expect(prefIframe.style.height).toBe('1200px'));
    port.close();
    prefs.unmount();

    const ViewFrame = frameComponent({
      entry: '/agent.mjs',
      resources: makeResources(),
      surface: 'views',
      name: 'chat',
      config: {},
    });
    const view = render(<ViewFrame sdk={sdk} />);
    const viewIframe = view.container.querySelector<HTMLIFrameElement>('iframe')!;
    expect(viewIframe.style.flex).toBe('1 1 auto');
    expect(viewIframe.style.height).toBe('100%');
    expect(viewIframe.style.minHeight).toBe('0');
    view.unmount();

    const PlanFrame = frameComponent({
      entry: '/plan.mjs',
      resources: makeResources(),
      surface: 'views',
      name: 'PlanSurface',
      providerPort: 'PlanSurface',
      config: {},
    }) as ComponentType<Record<string, unknown>>;
    const planSdk = mockSdk('agistack.plan-todo');
    const todos = render(<PlanFrame sdk={planSdk} planRole="todos" />);
    const todosIframe = todos.container.querySelector<HTMLIFrameElement>('iframe')!;
    const todosPort = await connectTestFrame(todosIframe);
    act(() => {
      todosPort.postMessage({ method: 'height', args: [400] });
    });
    await waitFor(() => expect(todosIframe.style.height).toBe('260px'));
    todosPort.close();
    todos.unmount();
  });

  it('scopes guest settings-surface class strictly to settings, scrollable resource slots, and flow plugin views', () => {
    const settingsRoot = document.createElement('div');
    configureSettingsSurface(settingsRoot, { surface: 'settings', inline: false });
    expect(settingsRoot.classList.contains('settings-surface')).toBe(true);
    expect(settingsRoot.classList.contains('inline')).toBe(false);

    for (const slot of ['workspace.resources', 'orchestration.workflows']) {
      const slotRoot = document.createElement('div');
      configureSettingsSurface(slotRoot, {
        surface: 'slot',
        slot,
        plugin: 'agistack.skills-rules',
        name: 'Panel',
        inline: false,
      });
      expect(slotRoot.classList.contains('settings-surface')).toBe(true);
    }

    const scrollableFlowViews: Array<[string, string]> = [
      ['agistack.mcp', 'mcp'],
      ['agistack.memory-graph', 'memory'],
      ['agistack.orchestration', 'schedules'],
      ['agistack.subagent-team', 'team'],
      ['agistack.cloud-edge', 'cloud-edge-devices'],
    ];
    for (const [plugin, name] of scrollableFlowViews) {
      const flowRoot = document.createElement('div');
      configureSettingsSurface(flowRoot, {
        surface: 'views',
        plugin,
        name,
        inline: false,
      });
      expect(flowRoot.classList.contains('settings-surface')).toBe(true);
    }

    const nonFlowViews: Array<[string, string]> = [
      ['agistack.agent-runtime', 'chat'],
      ['agistack.bot', 'workspace'],
      ['agistack.deliverables', 'changes'],
      ['agistack.dev-workspace', 'terminal'],
      ['agistack.observability', 'observability'],
      ['agistack.cua', 'computer-use'],
    ];
    for (const [plugin, name] of nonFlowViews) {
      const nonFlowRoot = document.createElement('div');
      configureSettingsSurface(nonFlowRoot, {
        surface: 'views',
        plugin,
        name,
        inline: false,
      });
      expect(nonFlowRoot.classList.contains('settings-surface')).toBe(false);
    }

    const rightbarSlotRoot = document.createElement('div');
    configureSettingsSurface(rightbarSlotRoot, {
      surface: 'slot',
      slot: 'rightbar.tab.body',
      plugin: 'agistack.dev-workspace',
      name: 'FilesTabSlot',
      inline: false,
    });
    expect(rightbarSlotRoot.classList.contains('settings-surface')).toBe(false);

    const inlineRoot = document.createElement('div');
    configureSettingsSurface(inlineRoot, { surface: 'slot', slot: 'workspace.resources', inline: true });
    expect(inlineRoot.classList.contains('settings-surface')).toBe(false);
    expect(inlineRoot.classList.contains('inline')).toBe(true);

    const sidebarRoot = document.createElement('div');
    configureSettingsSurface(sidebarRoot, { surface: 'views', inline: false, channel: 'agent-sidebar' });
    expect(sidebarRoot.classList.contains('settings-surface')).toBe(false);

    const prefsRoot = document.createElement('div');
    configureSettingsSurface(prefsRoot, { surface: 'views', inline: false, channel: 'agent-preferences' });
    expect(prefsRoot.classList.contains('settings-surface')).toBe(false);
  });

  it('sizes McpView workspace.resources container reactively and omits blank space when empty', () => {
    const registry = new SlotRegistry();
    const mcpSdk = mockSdk('agistack.mcp');
    const Panel = () => <div data-testid="mock-mcp-panel">MCP Panel</div>;

    const view = render(
      <SlotRegistryProvider registry={registry}>
        <McpView sdk={mcpSdk} Panel={Panel as unknown as typeof import('@agistack/mcp-ui').McpSettingsPanel} />
      </SlotRegistryProvider>,
    );

    expect(screen.queryByTestId('mcp-resources-slot')).toBeNull();
    const panelHost = screen.getByTestId('mcp-panel-host');
    expect(panelHost.style.flex).toBe('1 0 360px');
    expect(panelHost.style.minWidth).toBe('0');
    expect(screen.getByTestId('mock-mcp-panel')).toBeInTheDocument();

    let dispose: (() => void) | undefined;
    act(() => {
      dispose = registry.register('workspace.resources', {
        id: 'agistack.skills-rules:skills',
        pluginId: 'agistack.skills-rules',
        render: () => <div data-testid="mock-skills-slot">Skills Slot</div>,
      });
    });

    const resourcesSlot = screen.getByTestId('mcp-resources-slot');
    expect(resourcesSlot.style.display).toBe('flex');
    expect(resourcesSlot.style.flexDirection).toBe('column');
    expect(resourcesSlot.style.height).toBe('clamp(320px, 52vh, 540px)');
    expect(resourcesSlot.style.overflowY).toBe('auto');
    expect(screen.getByTestId('mock-skills-slot')).toBeInTheDocument();

    act(() => {
      dispose?.();
    });
    expect(screen.queryByTestId('mcp-resources-slot')).toBeNull();
    view.unmount();
  });

  it('measures agent-preferences intrinsic height via ResizeObserver and ignores pre-mount zero height', () => {
    let trigger: (() => void) | undefined;
    class FakeResizeObserver {
      constructor(cb: ResizeObserverCallback) {
        trigger = () => cb([], this as unknown as ResizeObserver);
      }
      observe() {}
      unobserve() {}
      disconnect() {}
    }
    vi.stubGlobal('ResizeObserver', FakeResizeObserver);

    const root = document.createElement('div');
    document.body.append(root);
    let height = 0;
    Object.defineProperty(root, 'offsetHeight', { get: () => Math.floor(height), configurable: true });
    Object.defineProperty(root, 'scrollHeight', { get: () => Math.floor(height), configurable: true });
    vi.spyOn(root, 'getBoundingClientRect').mockImplementation(
      () => ({ height } as DOMRect),
    );

    const send = vi.fn();
    observePreferencesHeight(root, send);
    expect(document.body.style.overflowY).toBe('auto');
    expect(root.style.height).toBe('max-content');

    trigger?.();
    expect(send).not.toHaveBeenCalled();

    height = 334.2;
    trigger?.();
    expect(send).toHaveBeenLastCalledWith('height', 335);

    height = 412.8;
    trigger?.();
    expect(send).toHaveBeenLastCalledWith('height', 413);
    root.remove();
  });

  it('mounts AgentProvider general settings contribution without hardcoded 260px height clipping', () => {
    const sdk = mockSdk('agistack.agent-runtime');
    const Frame = ({ channel }: { channel?: { kind: string } }) => (
      <div data-testid="mock-agent-frame" data-channel={channel?.kind} />
    );
    const bindings: Bindings = {
      chat: {
        Frame: Frame as unknown as NonNullable<Bindings['chat']>['Frame'],
        timeline: () => ({} as ReturnType<NonNullable<Bindings['chat']>['timeline']>),
        preferences: vi.fn(),
      } as unknown as NonNullable<Bindings['chat']>,
    };

    render(
      <PackageBindings value={bindings}>
        <AgentProvider sdk={sdk} hostRuntime={{} as never}>
          <GeneralSettingsContributions />
        </AgentProvider>
      </PackageBindings>,
    );

    const frame = screen.getByTestId('mock-agent-frame');
    expect(frame).toHaveAttribute('data-channel', 'agent-preferences');
    const wrapper = frame.parentElement as HTMLElement;
    expect(wrapper.style.height).toBe('');
    expect(wrapper.style.minWidth).toBe('0');
  });

  it('ensures settings.css loads after tokens.css and restores scrollability on #root.settings-surface', () => {
    const stylesDir = path.resolve(__dirname, '../styles');
    const indexCss = fs.readFileSync(path.join(stylesDir, 'index.css'), 'utf8');
    const settingsCss = fs.readFileSync(path.join(stylesDir, 'settings.css'), 'utf8');

    expect(indexCss.indexOf('./tokens.css')).toBeGreaterThanOrEqual(0);
    expect(indexCss.indexOf('./settings.css')).toBeGreaterThan(indexCss.indexOf('./tokens.css'));
    expect(settingsCss).toMatch(/\.settings-assembler-host\s*\{[^}]*display:\s*flex;[^}]*flex-direction:\s*column;[^}]*flex:\s*1\s+0\s+auto;/s);
    expect(settingsCss).toMatch(/#root\.settings-surface\s*\{[^}]*overflow:\s*auto;/s);
    expect(settingsCss).toMatch(/#root\.settings-surface\s*>\s*\*\s*\{[^}]*flex-shrink:\s*0;/s);
  });
});
