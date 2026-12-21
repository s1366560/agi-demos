import { render, testSdk } from '@/integration/render';
import { act, fireEvent, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ModelSelector } from '@agistack/llm-router-ui/selector';
import { localeRuntime } from '../../i18n/localeRuntime';
import { useLlmStore } from '@agistack/llm-router-ui/testing';

import type { LlmRouterStatusDto } from '@agistack/llm-router-contracts/generated/LlmRouterStatusDto';

function jsonRes(body: unknown, status = 200): Response {
  return {
    ok: status >= 200 && status < 300,
    status,
    statusText: status === 200 ? 'OK' : 'Error',
    json: async () => body,
    text: async () => JSON.stringify(body),
  } as unknown as Response;
}

const activeDeepSeekStatus: LlmRouterStatusDto = {
  provider: 'deepseek',
  provider_name: 'DeepSeek',
  logo_url: 'https://models.dev/logos/deepseek.svg',
  model: 'deepseek-chat',
  model_name: 'DeepSeek Chat',
  base_url: 'https://api.deepseek.com',
  llm_intelligence: true,
  context_limit: 128000,
  output_limit: 8192,
  supports_vision: false,
  supports_tools: true,
  supports_reasoning: false,
  configured_providers: ['deepseek'],
  catalog_source: 'builtin',
  catalog_synced_at_ms: null,
};

const localEchoStatus: LlmRouterStatusDto = {
  provider: 'local',
  provider_name: 'local',
  logo_url: null,
  model: 'echo',
  model_name: 'echo',
  base_url: '',
  llm_intelligence: false,
  context_limit: 0,
  output_limit: 0,
  supports_vision: false,
  supports_tools: false,
  supports_reasoning: false,
  configured_providers: [],
  catalog_source: 'builtin',
  catalog_synced_at_ms: null,
};

describe('ModelSelector', () => {
  const origFetch = globalThis.fetch;

  beforeEach(() => {
    localeRuntime.setLocale('en');
    act(() => {
      useLlmStore.getState().reset();
    });
  });

  afterEach(() => {
    globalThis.fetch = origFetch;
    vi.restoreAllMocks();
    act(() => {
      useLlmStore.getState().reset();
    });
  });

  it.each([activeDeepSeekStatus, localEchoStatus])('reads status for $provider, opens inline popover, and links to model settings', async status => {
    const open = vi.fn();
    const fetch = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith('/catalog')) return jsonRes({ providers: [] });
      return jsonRes(status);
    });
    globalThis.fetch = fetch;
    render(<ModelSelector llmSdk={testSdk('llm-router')} onOpenModelsSettings={open} />);
    const trigger = screen.getByRole('button', { name: /Global model/ });
    await waitFor(() => expect(trigger).not.toHaveTextContent('Unconfirmed'));
    expect(trigger).toHaveAttribute('title', expect.stringContaining(status.model));
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(fetch).toHaveBeenCalledWith('/api/v1/p/agistack.llm-router/status', expect.anything());
    fireEvent.click(trigger);
    expect(screen.getByTestId('composer-model-popover')).toBeInTheDocument();
    expect(open).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId('composer-model-manage-btn'));
    expect(open).toHaveBeenCalledOnce();
    act(() => useLlmStore.setState({status: {...status, provider: 'auto'}}));
    expect(trigger).toHaveTextContent('AutoBroker');
  });

  it('keeps the settings link available inside popover on a failed status read', async () => {
    globalThis.fetch = vi.fn(async () => jsonRes({}, 503));
    const open = vi.fn();
    render(<ModelSelector llmSdk={testSdk('llm-router')} onOpenModelsSettings={open} />);
    await waitFor(() => expect(useLlmStore.getState().unavailable).toBe(true));
    fireEvent.click(screen.getByRole('button', { name: /Global model.*Unconfirmed/ }));
    expect(screen.getByTestId('composer-model-popover')).toBeInTheDocument();
    fireEvent.click(screen.getByTestId('composer-model-manage-btn'));
    expect(open).toHaveBeenCalledOnce();
  });
});
