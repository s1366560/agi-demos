import { render } from '@/integration/render';
import { act, cleanup, fireEvent, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { LlmModelsSettingsPanel } from '@agistack/llm-router-ui';
import { createPluginUiSdk, type PluginSettingsViewProps } from '../../host/PluginUiSdk';
import { localeRuntime } from '../../i18n/localeRuntime';

import type { LlmNetworkEndpointDto } from '@agistack/llm-router-contracts/generated/LlmNetworkEndpointDto';
import type { LlmNetworkPolicyDto } from '@agistack/llm-router-contracts/generated/LlmNetworkPolicyDto';
import type { LlmNetworkResultDto } from '@agistack/llm-router-contracts/generated/LlmNetworkResultDto';
import type { LlmNetworkUpdate } from '@agistack/llm-router-contracts/generated/LlmNetworkUpdate';
import type { ModelsDevProviderSummaryDto } from '@agistack/llm-router-contracts/generated/ModelsDevProviderSummaryDto';

const target: LlmNetworkEndpointDto = {
  provider: 'deepseek',
  name: 'DeepSeek',
  host: 'api.deepseek.com',
  id: 'fp-1',
  port: 443,
  scheme: 'https',
  available: true,
  active: true,
  enabled: false,
  source: 'default',
};
const other: LlmNetworkEndpointDto = {
  ...target,
  provider: 'other',
  name: 'Other',
  host: 'gateway.example.com',
  active: false,
  id: 'fp-2',
};

function renderSettings(
  options: {
    policy?: Partial<LlmNetworkPolicyDto>;
    provider?: string;
    dns?: string;
    probe?: string;
    writeError?: number;
    checkError?: number;
    delayed?: Promise<LlmNetworkResultDto>;
    viaProvider?: boolean;
  } = {},
) {
  const sdk = createPluginUiSdk('agistack.llm-router', {
    getPrincipal: () => null,
    navigate: vi.fn(),
    notify: vi.fn(),
  });
  let policy: LlmNetworkPolicyDto = {
    revision: 12,
    profile: 'desktop',
    can_manage: true,
    managed: false,
    endpoints: [target, other],
    ...options.policy,
  };
  const provider: ModelsDevProviderSummaryDto = {
    id: target.provider,
    name: target.name,
    logo_url: '',
    doc: null,
    api: null,
    npm: null,
    env: [],
    protocol: 'openai_compatible',
    supported: true,
    needs_api_key: true,
    needs_base_url: false,
    model_count: 1,
    default_model_id: 'deepseek-flash',
    configured: true,
    key_source: 'vault',
    env_var_matched: null,
    active: true,
  };
  const requests: unknown[] = [];
  const writes: LlmNetworkUpdate[] = [];
  const fetch = vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
    if (path === '/status') return { can_configure:true };
    if (path === '/catalog') return { status: { source: 'builtin' }, llm_intelligence:true, providers: [provider] };
    if (path === '/catalog/providers/deepseek') return { provider, models: [] };
    if (path === '/network-policy/check') {
      const request = JSON.parse(String(init?.body));
      requests.push(request);
      if (options.checkError) throw { status: options.checkError };
      if (options.delayed && request.endpoint_id === target.id) return options.delayed;
      const endpoint = policy.endpoints.find((item) => item.id === request.endpoint_id)!;
      const status =
        request.kind === 'probe'
          ? (options.probe ?? 'connected')
          : (options.dns ?? (endpoint.enabled ? 'synthetic_allowed' : 'synthetic_blocked'));
      return {
        endpoint_id: endpoint.id,
        revision: policy.revision,
        diagnostic_id: 'NET-14',
        latency_ms: 25,
        addresses: ['198.18.0.97'],
        status,
      } satisfies LlmNetworkResultDto;
    }
    if (path === '/network-policy') {
      if (init?.method === 'PUT') {
        const write: LlmNetworkUpdate = JSON.parse(String(init.body));
        writes.push(write);
        if (options.writeError)
          throw Object.assign(new Error('stale private payload'), { status: options.writeError });
        policy = {
          ...policy,
          revision: policy.revision + 1,
          endpoints: policy.endpoints.map((e) =>
            e.id !== write.endpoint_id
              ? e
              : { ...e, enabled: write.enabled, source: write.enabled ? 'settings' : 'default' },
          ),
        };
      }
      return policy;
    }
    throw new Error('Unexpected request ' + path);
  });
  let closeGuard: (() => boolean) | undefined;
  const onClose = vi.fn();
  const props: PluginSettingsViewProps = {
    section: {
      plugin_id: sdk.pluginId,
      plugin_name: 'Models',
      description: '',
      scope: 'tenant',
      category: 'models',
      schema: null,
      ui_schema: {},
      secret_fields: [],
      value: {},
      settings_view: null,
      settings_asset_url: null,
    },
    initialTarget: options.viaProvider
      ? undefined
      : {
          viewId: sdk.pluginId + ':models-config',
          tab: 'network',
          params: { provider: options.provider ?? 'deepseek', diagnosticId: 'NET-42' },
        },
    onSave: vi.fn(),
    onRefreshAssembly: vi.fn(),
    sdk,
    onClose,
    registerCloseGuard: (guard) => {
      closeGuard = guard;
      return () => {
        closeGuard = undefined;
      };
    },
  };
  render(<LlmModelsSettingsPanel {...props} />);
  return { fetch, requests, writes, onClose, canClose: () => closeGuard?.() ?? true };
}

const id = (name: string) => screen.getByTestId('llm-network-' + name);
const click = (name: string) => fireEvent.click(id(name));
async function ready() {
  await screen.findByTestId('llm-network-result');
  await waitFor(() => expect(id('toggle')).toBeEnabled());
}

describe('Model network policy', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    localeRuntime.setLocale('en');
  });

  it('requires scope acknowledgement and applies to a saved endpoint only, preserving provider drafts', async () => {
    const { fetch, requests, writes } = renderSettings({ viaProvider: true });
    fireEvent.click(await screen.findByTestId('llm-provider-item-deepseek'));
    const key = await screen.findByTestId('llm-api-key-input');
    fireEvent.change(key, { target: { value: 'draft-only' } });
    click('open');
    await ready();
    expect(requests).toEqual([{ endpoint_id: target.id, kind: 'dns' }]);
    expect(screen.getByText(/198\.18\.0\.97/)).toBeInTheDocument();
    click('toggle');
    expect(id('save')).toBeDisabled();
    expect(id('provider')).toBeDisabled();
    expect(id('probe')).toBeDisabled();
    expect(writes).toEqual([]);
    click('ack');
    click('save');
    await waitFor(() => expect(id('toggle')).toBeChecked());
    await waitFor(() => expect(id('probe')).toBeEnabled());
    expect(writes).toEqual([{ endpoint_id: target.id, revision: 12, enabled: true, confirmed: true }]);
    expect(requests.some((request) => JSON.stringify(request).includes('probe'))).toBe(false);
    click('probe');
    await waitFor(() => expect(id('result')).toHaveTextContent(/reachable/i));
    expect(requests.at(-1)).toEqual({ endpoint_id: target.id, kind: 'probe' });
    click('toggle');
    click('save');
    await waitFor(() =>
      expect(writes[1]).toEqual({ endpoint_id: target.id, revision: 13, enabled: false, confirmed: false }),
    );
    await waitFor(() => expect(id('toggle')).toBeEnabled());
    expect(id('toggle')).not.toBeChecked();
    await act(async () => fireEvent.click(screen.getByTestId('llm-tab-providers')));
    expect(screen.getByTestId('llm-api-key-input')).toHaveValue('draft-only');
    expect(JSON.stringify(fetch.mock.calls)).not.toContain('draft-only');
    expect(fetch.mock.calls.some(([path]) => path === '/configure')).toBe(false);
  });

  it('deep-links to a concrete provider and confirms unsaved navigation', async () => {
    const confirm = vi.spyOn(window, 'confirm').mockReturnValue(false);
    const { canClose, requests } = renderSettings({ provider: 'other', policy: { profile: 'cloud' } });
    await ready();
    expect(requests).toEqual([{ endpoint_id: other.id, kind: 'dns' }]);
    expect(screen.getByText(/all tenants/i)).toBeInTheDocument();
    click('toggle');
    expect(canClose()).toBe(false);
    fireEvent.click(screen.getByTestId('llm-tab-models'));
    expect(confirm).toHaveBeenCalled();
    expect(id('ack')).toBeInTheDocument();
    click('cancel');
    expect(canClose()).toBe(true);
  });

  it('does not guess a target on an unassociated error', async () => {
    const { requests } = renderSettings({ provider: '' });
    expect(await screen.findByTestId('llm-network-provider')).toHaveValue('');
    expect(requests).toEqual([]);
    expect(screen.queryByRole('switch')).toBeNull();
  });

  it('shows a redacted diagnostic without DNS queries to Cloud members', async () => {
    const { requests, onClose } = renderSettings({ policy: { profile: 'cloud', can_manage: false } });
    expect(await screen.findByText('NET-42')).toBeVisible();
    expect(screen.queryByText(/api\.deepseek/)).toBeNull();
    expect(screen.queryByRole('switch')).toBeNull();
    expect(screen.queryByTestId('llm-network-probe')).toBeNull();
    expect(requests).toEqual([]);
    click('back');
    expect(onClose).toHaveBeenCalled();
  });

  it.each(['mixed', 'public', 'local', 'denied', 'dns_failed', 'unknown'])(
    'refuses new grants for %s',
    async (dns) => {
      renderSettings({ dns });
      await screen.findByTestId('llm-network-result');
      expect(id('toggle')).toBeDisabled();
    },
  );

  it('shows locked environment rules as read-only', async () => {
    renderSettings({
      policy: { managed: true, endpoints: [{ ...target, enabled: true, source: 'environment' }] },
    });
    await screen.findByTestId('llm-network-result');
    expect(id('toggle')).toBeChecked();
    expect(id('toggle')).toBeDisabled();
  });

  it('allows revoking a saved rule while a deployment policy takes precedence', async () => {
    const { writes } = renderSettings({
      policy: { managed: true, endpoints: [{ ...target, enabled: true, source: 'settings' }] },
    });
    await ready();
    expect(screen.getByText(/deployment policy takes precedence/i)).toBeVisible();
    click('toggle');
    expect(screen.getByText(/deployment policy remains/i)).toBeVisible();
    click('save');
    await waitFor(() => expect(writes[0]?.enabled).toBe(false));
    await waitFor(() => expect(id('probe')).toBeEnabled());
    expect(id('toggle')).toBeDisabled();
  });

  it('permits removing inactive grants without contacting the provider', async () => {
    const { requests, writes } = renderSettings({
      policy: { endpoints: [{ ...target, enabled: true, available: false, source: 'settings' }] },
    });
    const select = await screen.findByTestId('llm-network-provider');
    expect(select).toHaveValue('');
    fireEvent.change(select, { target: { value: target.id } });
    click('toggle');
    click('save');
    await waitFor(() => expect(writes[0]?.enabled).toBe(false));
    expect(requests).toEqual([]);
  });

  it.each([{ scheme: 'http' }, { port: 8443 }])(
    'does not offer exceptions for nonstandard endpoints %j',
    async (override) => {
      renderSettings({ policy: { endpoints: [{ ...target, ...override }] } });
      await screen.findByTestId('llm-network-result');
      expect(id('toggle')).toBeDisabled();
    },
  );

  it.each([
    [409, /settings changed/i],
    [403, /permission/i],
    [422, /no longer eligible/i],
    [500, /could not confirm/i],
  ])(
    'requires fresh inspection after a %d failure without showing a raw response body',
    async (writeError, message) => {
      renderSettings({ writeError });
      await ready();
      click('toggle');
      click('ack');
      click('save');
      expect(await screen.findByText(message)).toBeVisible();
      expect(screen.queryByText(/private payload/)).toBeNull();
      expect(screen.queryByRole('switch')).toBeNull();
      click('reload');
      await ready();
      expect(id('toggle')).not.toBeChecked();
    },
  );

  it.each([
    [429, /too many/i],
    [504, /timed out/i],
  ])('reports check error %d without enabling grants', async (checkError, message) => {
    renderSettings({ checkError });
    expect(await screen.findByRole('alert')).toHaveTextContent(message);
    expect(id('toggle')).toBeDisabled();
    expect(id('dns')).toBeEnabled();
  });

  it.each([
    ['credentials_rejected', /credentials/i],
    ['catalog_only', /unverified/i],
    ['tls_failed', /certificate/i],
  ])('distinguishes a %s probe from successful inference', async (probe, message) => {
    renderSettings({ probe, dns: 'public' });
    await screen.findByTestId('llm-network-result');
    click('probe');
    await waitFor(() => expect(id('result')).toHaveTextContent(message));
    expect(id('result')).not.toHaveTextContent(/reachable/i);
  });

  it('ignores stale checks from another endpoint and displays Chinese guidance', async () => {
    localeRuntime.setLocale('zh-CN');
    let resolve!: (result: LlmNetworkResultDto) => void;
    const delayed = new Promise<LlmNetworkResultDto>((r) => {
      resolve = r;
    });
    renderSettings({ delayed });
    const select = await screen.findByTestId('llm-network-provider');
    fireEvent.change(select, { target: { value: other.id } });
    await ready();
    await act(async () => {
      resolve({
        endpoint_id: target.id,
        revision: 12,
        status: 'public',
        addresses: [],
        diagnostic_id: 'old',
        latency_ms: 0,
      });
    });
    expect(id('result')).toHaveTextContent('模型请求被拦截');
    expect(id('toggle')).toBeEnabled();
    expect(screen.queryByText('old')).toBeNull();
  });
});
