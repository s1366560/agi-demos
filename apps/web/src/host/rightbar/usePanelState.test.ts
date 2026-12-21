import { cleanup, renderHook, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { usePanelState } from './usePanelState';

afterEach(cleanup);

it('separates desktop settings by owner and layout provider, and tabs by session', async () => {
  const data = new Map<string, string>();
  const state = vi.fn(async (key: string, value?: string) => {
    if (value !== undefined) data.set(key, value);
    return data.get(key) ?? null;
  });
  const { result, rerender } = renderHook(
    ([owner, layout, session]) => usePanelState(state, owner, layout, session),
    { initialProps: ['a', 'layout', 's1'] },
  );
  expect(result.current).toBeNull();
  await waitFor(() => expect(result.current?.layout).toBeNull());
  const previous = result.current!;
  previous.savePreferences('{"rows":3}');
  previous.saveLayout('{"tabs":[]}');
  // A newly installed provider can remount the layout in the same host.
  rerender(['a', 'layout', 's1']);
  expect(result.current?.preferences).toEqual('{"rows":3}');
  expect(result.current?.layout).toEqual('{"tabs":[]}');
  rerender(['a', 'layout', 's2']);
  expect(result.current).toBeNull();
  previous.savePreferences('{"rows":5}');
  await waitFor(() => expect(result.current?.preferences).toEqual('{"rows":3}'));
  expect(result.current?.layout).toBeNull();
  rerender(['b', 'layout', 's1']);
  await waitFor(() => expect(result.current?.preferences).toBeNull());
  rerender(['a', 'other', 's1']);
  await waitFor(() => expect(result.current?.preferences).toBeNull());
  rerender(['a', 'layout', 's1']);
  await waitFor(() => expect(result.current?.layout).toEqual('{"tabs":[]}'));
  expect(result.current?.preferences).toEqual('{"rows":3}');
});

it('retains a sessionless layout in memory without writing it over preferences', async () => {
  const bridge = vi.fn(async () => null);
  const { result } = renderHook(() => usePanelState(bridge, 'a', 'layout', null));
  await waitFor(() => expect(result.current?.layout).toBeNull());
  result.current!.saveLayout('{"open":true}');
  expect(result.current?.layout).toEqual('{"open":true}');
  expect(result.current?.preferences).toBeNull();
  expect(bridge).toHaveBeenCalledTimes(1);
});

it('keeps browser storage available without IPC, when anonymous or after a failed read', async () => {
  const read = vi.fn().mockRejectedValue(new Error('storage unavailable'));
  const { result, rerender } = renderHook((owner: string) => usePanelState(read, owner, 'layout', null),
    { initialProps: '' });
  expect(result.current).toBeUndefined();
  expect(read).not.toHaveBeenCalled();
  rerender('a');
  await waitFor(() => expect(result.current).toBeUndefined());
  expect(read).toHaveBeenCalledTimes(1);
});

it('reports a failed desktop write without reverting live layout or suppressing a later explicit retry', async () => {
  const bridge = vi.fn(async (_key:string, value?:string) => value ?? null);
  const { result } = renderHook(() => usePanelState(bridge, 'owner', 'layout', 's1'));
  await waitFor(() => expect(result.current?.layout).toBeNull());
  const snapshot = result.current!;
  bridge.mockRejectedValueOnce(Error('storage unavailable'));
  await expect(snapshot.saveLayout('{"width":430}')).resolves.toBe(false);
  expect(snapshot.layout).toEqual('{"width":430}');
  expect(bridge).toHaveBeenCalledTimes(3);
  await expect(snapshot.saveLayout('{"width":430}')).resolves.toBe(true);
  expect(bridge).toHaveBeenCalledTimes(4);
  await snapshot.saveLayout('{"width":430}');
  expect(bridge).toHaveBeenCalledTimes(4);
});
