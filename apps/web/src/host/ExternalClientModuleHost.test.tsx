import { cleanup, render, screen, waitFor } from '@testing-library/react';
import type { ReactNode } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import {
  ExternalClientModuleHost,
  isAllowedPluginModuleUrl,
} from '@/host/ExternalClientModuleHost';
import { createPluginUiSdk, type HostViewContext } from '@/host/PluginUiSdk';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import { setHostAuthToken } from '@/services/httpBase';
import { SlotHost, SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';

const noopAsync = async (): Promise<void> => {};

const dummyHost: HostViewContext = {
  principal: null,
  sidebarOpen: true,
  rightbarOpen: false,
  onToggleSidebar: vi.fn(),
  onToggleRightbar: vi.fn(),
  onOpenFile: vi.fn(),
  onOpenChanges: vi.fn(),
  onOpenSettings: vi.fn(),
  onOpenCommandPalette: vi.fn(),
  onNavigateView: vi.fn(),
  onNotify: vi.fn(),
  onAssemblyChanged: noopAsync,
};

const VALID_REV = 'a'.repeat(64);
function graph(id: string) {
  return Response.json({plugins: [{
    plugin_id: id, rev: VALID_REV, config: {}, external_imports: [],
    entries: [`/api/v1/plugins/${id}/modules/${VALID_REV}/ui/panel.mjs`],
  }]});
}

describe('ExternalClientModuleHost', () => {
  const origFetch = globalThis.fetch;

  afterEach(() => {
    cleanup();
    setHostAuthToken(null);
    globalThis.fetch = origFetch;
    vi.restoreAllMocks();
  });

  it.each([
    [undefined, false], ['0.2.0', false], ['0.3.5-local.12', false],
    ['0.3.6', true], ['0.3.10', true],
  ] as const)('mounts one workflow outlet for the authorized schedules version %s', async (version, ownsSlot) => {
    const id = 'agistack.orchestration';
    const sdk = createPluginUiSdk(id, { getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn() });
    const registry = new SlotRegistry();
    const slot = 'orchestration.workflows';
    registry.defineSlot(slot, 'list');
    registry.register(slot, { id: 'workflows', render: () => <span>workflow panel</span> });
    const leaseId = 'bdadd3ae-d665-4211-b84f-70f1da7fee68';
    const entry = `/api/v1/plugins/${id}/leases/${leaseId}/modules/${VALID_REV}/ui/panel.mjs`;
    const lease = {
      plugin_id: id, lease_id: leaseId, generation: 'pinned', entry,
      graph: { plugins: [{ plugin_id: id, version, rev: VALID_REV, entries: [entry], external_imports: [] }] },
    } as unknown as UiLeaseDto;
    function Schedules({ children }: { children?: ReactNode }) {
      return <section>Schedules{ownsSlot && <SlotHost name={slot} props={{}} />}{children}</section>;
    }
    const loader = vi.fn().mockResolvedValue({ agistackUi: { sdkVersion: 1, views: { schedules: Schedules } } });
    globalThis.fetch = vi.fn();
    render(<SlotRegistryProvider registry={registry}>
      <ExternalClientModuleHost fullViewId={id + ':schedules'} title="Schedules" moduleUrl={entry}
        sdk={sdk} host={dummyHost} moduleLoader={loader} lease={lease} />
    </SlotRegistryProvider>);
    await screen.findByText('Schedules');
    expect(screen.getAllByText('workflow panel')).toHaveLength(1);
    expect(globalThis.fetch).not.toHaveBeenCalled();
    expect(loader).toHaveBeenCalledExactlyOnceWith(entry);
  });

  it('rejects all adversarial module URL bypass vectors and accepts strictly scoped plugin JS assets', () => {
    const adversarialUrls = [
      'https://evil.example/api/v1/plugins/ext.demo/assets/ui/panel.mjs',
      '//evil.example/api/v1/plugins/ext.demo/assets/ui/panel.mjs',
      '/api/v1/plugins/ext.demo/assets/%2e%2e/%2e%2e/etc/passwd',
      '/api/v1/plugins/ext.demo/assets/.%2e/.%2e/secret.mjs',
      '/api/v1/plugins/ext.demo/assets/ui%2f..%2fpanel.mjs',
      '/api/v1/plugins/ext.demo/assets/ui\\panel.mjs',
      '/api/v1/plugins/ext.demo/assets/../secrets.mjs',
      '/api/v1/plugins/ext.demo/config',
      '/api/v1/plugins/ext.demo/toggle',
      '/api/v1/plugins/ext.demo/assets/ui/index.html',
      `/api/v1/plugins/ext.demo/assets/ui/panel.mjs?rev=${VALID_REV}&evil=1`,
      `/api/v1/plugins/ext.demo/assets/ui/panel.mjs?rev=${VALID_REV}#frag`,
      '/api/v1/plugins/ext.demo/assets/ui/panel.mjs?rev=short-not-sha256',
      `/api/v1/plugins/other.plugin/assets/ui/panel.mjs?rev=${VALID_REV}`,
      `/api/v1/plugins/ext.demo/assets/ui/panel.mjs\r\nX-Injected: 1`,
      '/api/v1/plugins/ext.demo/assets/ui/panel.mjs?evil=1#frag',
      '/api/v1/plugins/ext.demo/assets/%252e%252e/x.js',
      '/api/v1/plugins/ext.demo/assets/%252e%252e/%252e%252e/x.js',
      '/api/v1/plugins/ext.demo/assets/a%252fb.js',
      '/api/v1/plugins/ext.demo/assets/a%255cb.js',
      '/api/v1/plugins/ext.demo/assets/x%00.js',
      '/api/v1/plugins/ext.demo/assets/x%0d%0a.js',
      '/api/v1/plugins/ext.demo/assets/sub/.js',
      '/api/v1/plugins/ext.demo/assets/.js',
      '/api/v1/plugins/ext.demo/assets/sub/./panel.js',
      '/api/v1/plugins/ext.demo/assets/sub//panel.js',
    ];

    for (const url of adversarialUrls) {
      expect(isAllowedPluginModuleUrl(url, 'ext.demo'), `should reject ${url}`).toBe(false);
    }

    expect(
      isAllowedPluginModuleUrl(`/api/v1/plugins/ext.demo/assets/ui/panel.mjs?rev=${VALID_REV}`, 'ext.demo'),
    ).toBe(true);
    expect(isAllowedPluginModuleUrl('/api/v1/plugins/ext.demo/assets/ui/panel.js', 'ext.demo')).toBe(
      true,
    );
  });

  it('fails closed on untrusted module URLs and exposes strictly React (never createPluginUiSdk) on window.__AGISTACK_HOST__', async () => {
    const sdk = createPluginUiSdk('ext.demo', {
      getPrincipal: () => null,
      navigate: vi.fn(),
      notify: vi.fn(),
    });

    globalThis.fetch = vi.fn().mockResolvedValue(graph('ext.demo'));
    const { rerender } = render(
      <ExternalClientModuleHost
        fullViewId="ext.demo:panel"
        title="External Panel"
        moduleUrl="/api/v1/plugins/ext.demo/assets/%2e%2e/escape.mjs"
        sdk={sdk}
        host={dummyHost}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId('external-module-error-ext.demo:panel')).toHaveTextContent(
        'Blocked untrusted plugin module URL',
      );
    });

    const loader = vi.fn().mockResolvedValue({
      default: ({ sdk: injectedSdk }: { sdk: { pluginId: string } }) => (
        <div data-testid="loaded-ext-view">Loaded {injectedSdk.pluginId}</div>
      ),
    });

    rerender(
      <ExternalClientModuleHost
        fullViewId="ext.demo:panel"
        title="External Panel"
        moduleUrl={`/api/v1/plugins/ext.demo/assets/ui/panel.mjs?rev=${VALID_REV}`}
        sdk={sdk}
        host={dummyHost}
        moduleLoader={loader}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId('loaded-ext-view')).toHaveTextContent('Loaded ext.demo');
    });

    expect(window.__AGISTACK_HOST__).toBeDefined();
    expect(Object.isFrozen(window.__AGISTACK_HOST__)).toBe(true);
    expect(Object.keys(window.__AGISTACK_HOST__ as unknown as Record<string, unknown>)).toEqual([
      'React',
    ]);
    expect(
      'createPluginUiSdk' in (window.__AGISTACK_HOST__ as unknown as Record<string, unknown>),
    ).toBe(false);
  });

  it('exchanges JWT for a graph ticket and imports the authorized ESM URL with a relative chunk base', async () => {
    setHostAuthToken('test-identity');
    const fetchMock = vi.fn().mockResolvedValue(graph('ext.cloud'));
    globalThis.fetch = fetchMock;
    const loader = vi.fn().mockResolvedValue({
      default: () => <div>Cloud module</div>,
    });
    const sdk = createPluginUiSdk('ext.cloud', {
      getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn(),
    });
    render(<ExternalClientModuleHost fullViewId="ext.cloud:panel" title="Panel"
      moduleUrl={`/api/v1/plugins/ext.cloud/assets/ui/panel.mjs?rev=${VALID_REV}`}
      sdk={sdk} host={dummyHost} moduleLoader={loader} />);
    expect(await screen.findByText('Cloud module')).toBeVisible();
    expect(fetchMock).toHaveBeenCalledOnce();
    expect(fetchMock).toHaveBeenCalledWith('/api/v1/ui/boot-graph', expect.objectContaining({
      credentials:'same-origin', redirect:'error', cache:'no-store',
      headers:expect.objectContaining({ Authorization:'Bearer test-identity' }),
    }));
    expect(loader).toHaveBeenCalledWith(`/api/v1/plugins/ext.cloud/modules/${VALID_REV}/ui/panel.mjs`);
  });

  it('rejects unauthorized graph entries before evaluation and isolates browser MIME failures', async () => {
    const sdk = createPluginUiSdk('ext.cloud', {getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn()});
    const loader = vi.fn().mockRejectedValue(new TypeError('Expected a JavaScript module'));
    globalThis.fetch = vi.fn().mockResolvedValueOnce(graph('ext.other')).mockResolvedValueOnce(graph('ext.cloud'));
    const element = (key: number) => <ExternalClientModuleHost key={key} fullViewId="ext.cloud:panel" title="Panel"
      moduleUrl={`/api/v1/plugins/ext.cloud/assets/ui/panel.mjs?rev=${VALID_REV}`}
      sdk={sdk} host={dummyHost} moduleLoader={loader} />;
    const {rerender} = render(element(1));
    expect(await screen.findByTestId('external-module-error-ext.cloud:panel')).toHaveTextContent('unauthorized');
    expect(loader).not.toHaveBeenCalled();
    rerender(element(2));
    expect(await screen.findByTestId('external-module-error-ext.cloud:panel')).toHaveTextContent('Expected a JavaScript module');
  });

  it('rejects all Gate 3 relative, same-origin, credentialed, malformed-query, and uppercase-prefix bypass vectors while keeping valid assets working', () => {
    const gate3BypassVectors = [
      './api/v1/plugins/foo/assets/x.js',
      'api/v1/plugins/foo/assets/x.js',
      'http://localhost/api/v1/plugins/foo/assets/x.js',
      'http://localhost:80/api/v1/plugins/foo/assets/x.js',
      '//localhost/api/v1/plugins/foo/assets/x.js',
      'http://user:pass@localhost/api/v1/plugins/foo/assets/x.js',
      '/api/v1/plugins/foo/assets/ui/panel.mjs?',
      '/api/v1/plugins/foo/assets/ui/panel.mjs?&&&',
      `/api/v1/plugins/foo/assets/ui/panel.mjs?rev=${VALID_REV}&`,
      '/API/V1/PLUGINS/foo/ASSETS/ui/panel.js',
      '/api/v1/plugins/foo/ASSETS/ui/panel.js',
      `/api/v1/plugins/foo/assets/ui/panel.mjs?rev=${'A'.repeat(64)}`,
      `/api/v1/plugins/foo/assets/ui/panel.mjs?rev=${VALID_REV}&rev=${VALID_REV}`,
    ];

    for (const url of gate3BypassVectors) {
      expect(isAllowedPluginModuleUrl(url, 'foo'), `should reject ${url}`).toBe(false);
    }

    const validUrls = [
      '/api/v1/plugins/foo/assets/ui/panel.js',
      '/api/v1/plugins/foo/assets/ui/panel.mjs',
      '/api/v1/plugins/foo/assets/ui/panel.JS',
      '/api/v1/plugins/foo/assets/ui/panel.MJS',
      `/api/v1/plugins/foo/assets/ui/panel.Mjs?rev=${VALID_REV}`,
      `/api/v1/plugins/foo/assets/ui/panel.mjs?rev=${VALID_REV}`,
    ];

    for (const url of validUrls) {
      expect(isAllowedPluginModuleUrl(url, 'foo'), `should accept ${url}`).toBe(true);
    }
  });

  it('blocks relative ./api/v1/... and credentialed URLs before invoking fetch or moduleLoader in Cloud JWT mode', async () => {
    setHostAuthToken('cloud-jwt-top-secret');
    const fetchMock = vi.fn();
    globalThis.fetch = fetchMock as unknown as typeof fetch;
    const loader = vi.fn();

    const sdk = createPluginUiSdk('foo', {
      getPrincipal: () => null,
      navigate: vi.fn(),
      notify: vi.fn(),
    });

    const { rerender } = render(
      <ExternalClientModuleHost
        fullViewId="foo:rel-bypass"
        title="Relative Bypass"
        moduleUrl="./api/v1/plugins/foo/assets/ui/panel.mjs"
        sdk={sdk}
        host={dummyHost}
        moduleLoader={loader}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId('external-module-error-foo:rel-bypass')).toHaveTextContent(
        'Blocked untrusted plugin module URL',
      );
    });
    expect(fetchMock).not.toHaveBeenCalled();
    expect(loader).not.toHaveBeenCalled();

    rerender(
      <ExternalClientModuleHost
        fullViewId="foo:rel-bypass"
        title="Credentialed Bypass"
        moduleUrl="http://user:pass@localhost/api/v1/plugins/foo/assets/ui/panel.mjs"
        sdk={sdk}
        host={dummyHost}
        moduleLoader={loader}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId('external-module-error-foo:rel-bypass')).toHaveTextContent(
        'Blocked untrusted plugin module URL',
      );
    });
    expect(fetchMock).not.toHaveBeenCalled();
    expect(loader).not.toHaveBeenCalled();
  });
});
