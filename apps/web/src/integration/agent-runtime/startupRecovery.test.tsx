import { AgentBindings } from '@/plugins/packages/AgentProvider';
import { act, cleanup, renderHook, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { HostRuntimeBridgeApi, PluginUiSdk } from '../../host/PluginUiSdk';
import { useAgentRuntimeController } from '@agistack/agent-runtime-ui/testing';
import { useSessionStore } from '@agistack/agent-runtime-ui/testing';

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  useSessionStore.getState().reset();
});

it('never creates a phantom session after a failed listing, even when a prior create lost its response', async () => {
  vi.stubGlobal('WebSocket', class { close() {} });
  let lists = 0;
  let creates = 0;
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (path === '/sessions') {
      if (init?.method === 'POST') {
        creates++;
        throw new TypeError('receipt lost');
      }
      if (++lists === 1) throw new TypeError('offline');
      return [];
    }
    if (path === '/permissions') return {preset:'readonly'};
    return [];
  });
  const sdk = { routes: { fetch }, events: {subscribe: () => () => {}} } as unknown as PluginUiSdk;
  const host = { setActiveScopeKey:vi.fn(), setRuntimeError:vi.fn(), setConnectionStatus:vi.fn() } as unknown as HostRuntimeBridgeApi;
  const {result} = renderHook(() => useAgentRuntimeController(sdk, host), { wrapper: AgentBindings });
  await waitFor(() => expect(lists).toBe(1));
  expect(creates).toBe(0);
  await waitFor(() => expect(result.current.restoreIssue).toBe('catalog'));
  act(() => result.current.retryRestore?.());
  await waitFor(() => expect(result.current.restoreIssue).toBe('creation'));
  expect(creates).toBe(1);
  act(() => result.current.retryRestore?.());
  await waitFor(() => expect(lists).toBe(3));
  expect(creates).toBe(1);
});
