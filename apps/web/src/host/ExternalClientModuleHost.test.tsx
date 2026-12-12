import { render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import {
  ExternalClientModuleHost,
  isAllowedPluginModuleUrl,
} from '@/host/ExternalClientModuleHost';
import { createPluginUiSdk, type HostViewContext } from '@/host/PluginUiSdk';
import { setHostAuthToken } from '@/services/httpBase';

const noopAsync = async (): Promise<void> => {};

const dummyHost: HostViewContext = {
  activeSessionId: null,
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
  onNewSession: noopAsync,
  onSelectSession: noopAsync,
  onRenameSession: noopAsync,
  onUpdateSessionMeta: noopAsync,
  onDeleteSession: noopAsync,
  onSendMessage: noopAsync,
  onSteer: noopAsync,
  onCancel: noopAsync,
  onFork: noopAsync,
  onResolveApproval: noopAsync,
  onChangePermissionPreset: noopAsync,
  onChangeExecutionMode: noopAsync,
  onApprovePlan: noopAsync,
  onReloadWorkspace: noopAsync,
  onAssemblyChanged: noopAsync,
};

const VALID_REV = 'a'.repeat(64);

describe('ExternalClientModuleHost', () => {
  const origFetch = globalThis.fetch;

  afterEach(() => {
    setHostAuthToken(null);
    globalThis.fetch = origFetch;
    vi.restoreAllMocks();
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

  it('in Cloud JWT mode fetches with Authorization Bearer, imports via Blob URL, and revokes the Blob URL', async () => {
    setHostAuthToken('cloud-jwt-secret');
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      headers: new Headers({ 'content-type': 'application/javascript; charset=utf-8' }),
      text: async () => 'export default () => null;',
    });
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    const origCreateObjectUrl = URL.createObjectURL;
    const origRevokeObjectUrl = URL.revokeObjectURL;
    const createObjectUrlSpy = vi.fn().mockReturnValue('blob:http://localhost/ext-panel-1');
    const revokeObjectUrlSpy = vi.fn();
    Object.defineProperty(URL, 'createObjectURL', {
      value: createObjectUrlSpy,
      writable: true,
      configurable: true,
    });
    Object.defineProperty(URL, 'revokeObjectURL', {
      value: revokeObjectUrlSpy,
      writable: true,
      configurable: true,
    });

    try {
      const loader = vi.fn().mockResolvedValue({
        default: () => <div data-testid="cloud-blob-view">Cloud Blob Loaded</div>,
      });

      const sdk = createPluginUiSdk('ext.cloud', {
        getPrincipal: () => null,
        navigate: vi.fn(),
        notify: vi.fn(),
      });
      const url = `/api/v1/plugins/ext.cloud/assets/ui/panel.mjs?rev=${VALID_REV}`;

      render(
        <ExternalClientModuleHost
          fullViewId="ext.cloud:panel"
          title="Cloud Panel"
          moduleUrl={url}
          sdk={sdk}
          host={dummyHost}
          moduleLoader={loader}
        />,
      );

      await waitFor(() => {
        expect(screen.getByTestId('cloud-blob-view')).toHaveTextContent('Cloud Blob Loaded');
      });

      expect(fetchMock).toHaveBeenCalledWith(
        url,
        expect.objectContaining({
          headers: { Authorization: 'Bearer cloud-jwt-secret' },
        }),
      );
      expect(createObjectUrlSpy).toHaveBeenCalledTimes(1);
      expect(loader).toHaveBeenCalledWith('blob:http://localhost/ext-panel-1');
      expect(revokeObjectUrlSpy).toHaveBeenCalledWith('blob:http://localhost/ext-panel-1');
    } finally {
      Object.defineProperty(URL, 'createObjectURL', {
        value: origCreateObjectUrl,
        writable: true,
        configurable: true,
      });
      Object.defineProperty(URL, 'revokeObjectURL', {
        value: origRevokeObjectUrl,
        writable: true,
        configurable: true,
      });
    }
  });

  it('rejects non-JavaScript Content-Type responses in Cloud JWT mode', async () => {
    setHostAuthToken('cloud-jwt-secret');
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      headers: new Headers({ 'content-type': 'text/html; charset=utf-8' }),
      text: async () => '<script>alert(1)</script>',
    });
    globalThis.fetch = fetchMock as unknown as typeof fetch;
    const loader = vi.fn();

    const sdk = createPluginUiSdk('ext.cloud', {
      getPrincipal: () => null,
      navigate: vi.fn(),
      notify: vi.fn(),
    });

    render(
      <ExternalClientModuleHost
        fullViewId="ext.cloud:bad-mime"
        title="Bad MIME"
        moduleUrl={`/api/v1/plugins/ext.cloud/assets/ui/panel.mjs?rev=${VALID_REV}`}
        sdk={sdk}
        host={dummyHost}
        moduleLoader={loader}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId('external-module-error-ext.cloud:bad-mime')).toHaveTextContent(
        'Blocked non-JavaScript content-type',
      );
    });
    expect(loader).not.toHaveBeenCalled();
  });

  it('rejects suffixed JavaScript MIME types such as application/javascript+evil in Cloud JWT mode', async () => {
    setHostAuthToken('cloud-jwt-secret');
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      headers: new Headers({ 'content-type': 'application/javascript+evil' }),
      text: async () => 'export default () => null;',
    });
    globalThis.fetch = fetchMock as unknown as typeof fetch;
    const loader = vi.fn();

    const sdk = createPluginUiSdk('ext.cloud', {
      getPrincipal: () => null,
      navigate: vi.fn(),
      notify: vi.fn(),
    });

    render(
      <ExternalClientModuleHost
        fullViewId="ext.cloud:evil-mime"
        title="Evil MIME"
        moduleUrl={`/api/v1/plugins/ext.cloud/assets/ui/panel.mjs?rev=${VALID_REV}`}
        sdk={sdk}
        host={dummyHost}
        moduleLoader={loader}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId('external-module-error-ext.cloud:evil-mime')).toHaveTextContent(
        'Blocked non-JavaScript content-type',
      );
    });
    expect(loader).not.toHaveBeenCalled();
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
