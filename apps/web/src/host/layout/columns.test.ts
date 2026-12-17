import { describe, expect, it } from 'vitest';

import {
  CENTER_MIN,
  clampLeftWidth,
  clampRightWidth,
  computeLayoutColumns,
  needsPanelOverlay,
} from '@/host/layout/columns';

describe('3-column layout solver', () => {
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

  it('overlays the right column when the two sidebars would starve the center', () => {
    const geometry = computeLayoutColumns({ viewportWidth: 810, leftOpen: true, leftPreferredWidth: 260,
      rightOpen: true, rightPreferredWidth: 410, rightFullscreen: false });
    expect(geometry.rightAutoFullscreen).toBe(true);
    expect(geometry.rightTrack).toBe(0);
    expect(needsPanelOverlay(900, true, 260)).toBe(true);
    expect(needsPanelOverlay(900, false, 260)).toBe(false);
    expect(needsPanelOverlay(960, true, 260)).toBe(false);
  });
});
