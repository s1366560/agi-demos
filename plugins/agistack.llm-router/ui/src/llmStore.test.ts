import { afterEach, expect, it } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { useLlmStore } from './llmStore';

afterEach(() => useLlmStore.getState().reset());

it('does not restore the previous provider status when its request finishes after unmount', async () => {
  let resolve!: (value: unknown) => void;
  const stale = createTestUiSdk('agistack.llm-router', {
    fetch: () => new Promise(done => { resolve = done; }),
  });
  const active = createTestUiSdk('agistack.llm-router', {
    fetch: async () => ({ provider: 'current' }),
  });
  const request = useLlmStore.getState().fetchStatus(stale.sdk.routes);
  useLlmStore.getState().reset();
  await useLlmStore.getState().fetchStatus(active.sdk.routes);
  resolve({ provider: 'old' });
  await request;
  expect(useLlmStore.getState().status?.provider).toBe('current');
});
