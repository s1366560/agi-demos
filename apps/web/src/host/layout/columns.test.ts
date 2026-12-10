import { afterEach, describe, expect, it } from 'vitest';

import {
  CENTER_MIN,
  clampLeftWidth,
  clampRightWidth,
  computeLayoutColumns,
} from '@/host/layout/columns';
import { useRightbarStore } from '@/host/rightbar/dockStore';

describe('3-Column Layout Solver & Rightbar Dock Store', () => {
  afterEach(() => {
    useRightbarStore.getState().reset();
    localStorage.clear();
  });

  it('solves 3-column geometry across 1440px, 1024px, and 768px breakpoints while guaranteeing CENTER_MIN', () => {
    const wide = computeLayoutColumns({
      viewportWidth: 1440,
      leftOpen: true,
      leftPreferredWidth: 260,
      rightOpen: true,
      rightPreferredWidth: 480,
      rightFullscreen: false,
    });
    expect(wide.leftTrack).toBe(260);
    expect(wide.rightTrack).toBe(480);
    expect(wide.leftDrawer).toBe(false);
    expect(wide.centerMin).toBe(CENTER_MIN);

    // Medium laptop where left+right would crowd center below 400px clamps right track cleanly
    const medium = computeLayoutColumns({
      viewportWidth: 1024,
      leftOpen: true,
      leftPreferredWidth: 260,
      rightOpen: true,
      rightPreferredWidth: 500,
      rightFullscreen: false,
    });
    expect(medium.leftTrack).toBe(260);
    expect(medium.rightTrack).toBe(1024 - 260 - CENTER_MIN);

    // Narrow viewport switches left sidebar to overlay drawer and promotes rightbar to auto-fullscreen
    const narrow = computeLayoutColumns({
      viewportWidth: 720,
      leftOpen: true,
      leftPreferredWidth: 260,
      rightOpen: true,
      rightPreferredWidth: 400,
      rightFullscreen: false,
    });
    expect(narrow.leftDrawer).toBe(true);
    expect(narrow.leftTrack).toBe(0);
    expect(narrow.rightAutoFullscreen).toBe(true);
    expect(narrow.rightTrack).toBe(0);

    expect(clampLeftWidth(100)).toBe(220);
    expect(clampLeftWidth(999)).toBe(380);
    expect(clampRightWidth(100, 1440)).toBe(300);
  });

  it('isolates right sidebar tabs, split panes, and deep-link file previews per session', () => {
    const store = useRightbarStore.getState();

    store.openFilePreview('sess-a', 'crates/core/src/lib.rs', 42);
    const dockA = useRightbarStore.getState().getSessionDock('sess-a');
    expect(dockA.expanded).toBe(true);
    expect(dockA.activeTabId).toBe('tab:files');
    const filesTab = dockA.tabs.find((t) => t.id === 'tab:files');
    expect(filesTab?.params).toEqual({ path: 'crates/core/src/lib.rs', line: 42 });

    // Second session remains unaffected
    const dockB = useRightbarStore.getState().getSessionDock('sess-b');
    expect(dockB.expanded).toBe(false);

    // Split pane activates secondary tab
    store.toggleSplit('sess-a');
    const splitA = useRightbarStore.getState().getSessionDock('sess-a');
    expect(splitA.split).toBe(true);
    expect(splitA.secondaryTabId).toBe('tab:changes');

    // Non-closable 'files' tab cannot be closed
    store.closeTab('sess-a', 'tab:files');
    expect(
      useRightbarStore.getState().getSessionDock('sess-a').tabs.some((t) => t.id === 'tab:files'),
    ).toBe(true);
  });
});
