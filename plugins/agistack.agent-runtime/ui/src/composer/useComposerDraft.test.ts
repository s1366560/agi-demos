import { act, cleanup, renderHook, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useSessionStore } from '../sessionStore';
import { useComposerDraft } from './useComposerDraft';

const saved = vi.hoisted(() => new Map<string, string>());
vi.mock('../recovery', () => ({
  useRecoveryStore: (key: string) => ({
    load: async () => ({ draft: saved.get(key) ?? '' }),
    saveDraft: async (draft: string) => { saved.set(key, draft); },
  }),
}));

const files = (...names: string[]) => names.map(name => new File(['hello'], name)) as unknown as FileList;
function setup() {
  const fetch = vi.fn(async (path: string, init: RequestInit) => {
    const { session_id, filename } = JSON.parse(String(init.body));
    expect(path).toBe('/sessions/' + session_id + '/attachments');
    return { session_id, filename, id: 'remote-' + filename };
  });
  const routes = { fetch } as unknown as PluginUiSdk['routes'];
  const view = renderHook(({ sid, key }: { sid: string | null; key?: string }) =>
    useComposerDraft(sid, routes, 'en', key), { initialProps: { sid: null as string | null, key: 'pending' } });
  return { ...view, fetch };
}

afterEach(() => {
  cleanup();
  saved.clear();
  useSessionStore.getState().reset();
  vi.restoreAllMocks();
});

describe('new conversation draft', () => {
  it('recovers text before creation and sends staged files only under the reserved session ID', async () => {
    saved.set('pending', 'draft text');
    const { result, fetch, rerender } = setup();
    await waitFor(() => expect(result.current.text).toBe('draft text'));
    await act(() => result.current.attachFiles(files('hello.txt')));
    expect(fetch).not.toHaveBeenCalled();
    const ids = result.current.staged.map(item => item.id);
    expect(ids[0]).toMatch(/^local-/);
    await expect(result.current.uploadStaged('other', ids)).rejects.toThrow();
    expect(fetch).not.toHaveBeenCalled();
    const accepted = vi.fn();
    await act(() => result.current.send(async () => {
      useSessionStore.getState().setActiveSession('pending');
      expect(await result.current.uploadStaged('pending', ids)).toEqual(['remote-hello.txt']);
      return true;
    }, accepted));
    rerender({ sid: 'pending', key: 'pending' });
    expect(result.current.staged).toEqual([]);
    expect(result.current.text).toBe('');
    expect(accepted).toHaveBeenCalledOnce();
    expect(useSessionStore.getState().attachmentsBySession.pending[0].filename).toBe('hello.txt');
  });

  it('keeps completed uploads, retries only the interrupted file and preserves a newer edit', async () => {
    const { result, fetch, rerender } = setup();
    await act(() => result.current.attachFiles(files('a', 'b')));
    act(() => result.current.setDraft('first'));
    fetch.mockResolvedValueOnce({ session_id: 'pending', id: 'remote-a', filename: 'a' })
      .mockRejectedValueOnce(new Error('offline'));
    const submit = async () => {
      await result.current.uploadStaged('pending', result.current.staged.map(file => file.id));
      return true;
    };
    await act(() => result.current.send(submit, vi.fn()));
    rerender({ sid: 'pending', key: 'pending' });
    expect(result.current.staged.map(a => a.id)).toEqual(['remote-a', expect.stringMatching(/^local-/)]);
    expect(result.current.text).toBe('first');
    expect(result.current.error).toMatch(/upload failed/i);
    await act(() => result.current.send(async () => {
      result.current.setDraft('second');
      return submit();
    }, vi.fn()));
    expect(fetch).toHaveBeenCalledTimes(3);
    expect(result.current.error).toBeNull();
    expect(result.current.staged).toEqual([]);
    expect(result.current.text).toBe('second');
  });

  it('isolates pending attachments across drafts and rejects removal before upload', async () => {
    const { result, fetch, rerender } = setup();
    await act(() => result.current.attachFiles(files('removed.txt')));
    const id = result.current.staged[0].id;
    rerender({ sid: null, key: 'another' });
    expect(result.current.staged).toEqual([]);
    rerender({ sid: null, key: 'pending' });
    act(() => result.current.removeAttachment(id));
    await expect(result.current.uploadStaged('pending', [id])).rejects.toThrow();
    expect(fetch).not.toHaveBeenCalled();
  });
});
