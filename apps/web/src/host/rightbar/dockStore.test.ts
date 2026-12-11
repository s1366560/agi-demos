import { afterEach, describe, expect, it } from 'vitest';

import { useRightbarStore } from '@/host/rightbar/dockStore';

describe('dockStore referential stability', () => {
  afterEach(() => {
    useRightbarStore.getState().reset();
    localStorage.clear();
  });

  it('returns referentially stable persisted snapshots across repeated selector reads', () => {
    localStorage.setItem(
      'agistack.rightbar.v1.sess-reload',
      JSON.stringify({
        expanded: true,
        fullscreen: false,
        split: false,
        tabs: [
          { id: 'tab:files', kind: 'files', title: 'Files', closable: false, revision: 1 },
          { id: 'tab:changes', kind: 'changes', title: 'Changes', closable: true, revision: 0 },
        ],
        activeTabId: 'tab:changes',
        secondaryTabId: null,
      }),
    );

    const first = useRightbarStore.getState().getSessionDock('sess-reload');
    const second = useRightbarStore.getState().getSessionDock('sess-reload');
    expect(first).toBe(second);
    expect(first.expanded).toBe(true);
    expect(first.activeTabId).toBe('tab:changes');
  });
});
