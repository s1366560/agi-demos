import { afterEach, expect, it } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { useLlmStore } from './llmStore';

afterEach(() => useLlmStore.getState().reset());

it('does not keep displaying the previous binding when status access is revoked', async () => {
  const {sdk} = createTestUiSdk('agistack.llm-router', {
    fetch: async () => ({provider:'previous'}),
  });
  const revoked = createTestUiSdk('agistack.llm-router', {
    fetch: async () => { throw {status:403}; },
  });
  const store = useLlmStore.getState();
  await store.fetchStatus(sdk.routes);
  await store.notifyChanged(revoked.sdk.routes);
  expect(useLlmStore.getState().status).toBeNull();
  expect(useLlmStore.getState().unavailable).toBe(true);
});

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

it('refreshes the binding after configuration even with a previous read in flight', async () => {
  let resolve!: (value:unknown) => void;
  let attempts = 0;
  const {sdk} = createTestUiSdk('agistack.llm-router', {
    fetch: async () => {
      if (++attempts === 1) return new Promise(done => {resolve = done;});
      return {provider:'selected'};
    },
  });
  const store = useLlmStore.getState();
  const before = store.fetchStatus(sdk.routes);
  await store.notifyChanged(sdk.routes);
  resolve({provider:'stale'});
  await before;
  expect(useLlmStore.getState().status?.provider).toBe('selected');
});
