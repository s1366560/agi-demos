import { renderHook } from '@testing-library/react';
import { expect, it } from 'vitest';
import { usePluginSdk } from './context';

it('fails closed when a component has no injected SDK', () => {
  expect(() => renderHook(() => usePluginSdk())).toThrow('PluginSdkProvider is required');
});
