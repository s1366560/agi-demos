import { expect, it } from 'vitest';
import { lastContinuous } from './useAgentDelivery';

it('reconnects from the last contiguous event despite overlapping pages and out-of-order duplicates', () => {
  expect(lastContinuous([])).toBeUndefined();
  expect(lastContinuous([30,31,30,32,35].map(seq => ({seq})))).toBe(32);
  expect(lastContinuous([30,31,35,36].map(seq => ({seq})))).toBe(31);
});
