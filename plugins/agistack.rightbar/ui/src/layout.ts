import type { RightbarLocation, RightbarOpen } from '@agistack/plugin-ui-sdk';

export type Region = 'right' | 'bottom';

export interface Bounds {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface Tab extends RightbarOpen {
  id: string;
  location: RightbarLocation;
  revision: number;
  bounds?: Bounds;
  pinned?: boolean;
  maximized?: boolean;
}

export interface Panel {
  open: boolean;
  active: string;
  side: string | null;
  ratio: number;
  axis: 'auto' | 'rows' | 'columns';
}

export interface Layout {
  right: Panel;
  bottom: Panel;
  recent: RightbarLocation;
  fullscreen: boolean;
  width: number;
  height: number;
  tabs: Tab[];
  closed: Tab[];
}

export const guideId = (region: Region) => 'guide:' + region;
export const clamp = (n: number, min: number, max: number) => Math.max(min, Math.min(n, max));

// Leave room for each tool's own controls, even at the extreme divider positions.
const minPaneHeight = 120;
export const minBottomHeight = (split: boolean) => split ? 2 * minPaneHeight + 46 : 156;

export function splitLimits(length: number, stacked: boolean) {
  const pane = stacked ? minPaneHeight : 256;
  const min = clamp(pane / Math.max(1, length - 1), 0.25, 0.5);
  return { min, max: 1 - min };
}

export function emptyPanel(region: Region): Panel {
  return { open: false, active: guideId(region), side: null, ratio: 0.5, axis: 'auto' };
}

/** Removing a tab must not orphan a selection or duplicate a pane. */
export function reconcile(panel: Panel, region: Region, tabs: Tab[]): Panel {
  const guide = guideId(region);
  const local = tabs.filter(tab => tab.location === region);
  const valid = (id: string | null) => id === guide || local.some(tab => tab.id === id);
  const side = valid(panel.side) ? panel.side : null;
  const active = valid(panel.active) ? panel.active : side ?? local.at(-1)?.id ?? guide;
  return { ...panel, active, side: side === active ? null : side };
}

export type Edge = 'left' | 'right' | 'top' | 'bottom' | 'center';

/** Fractions in the full drop surface. The nearest edge wins the corners. */
export function dropEdge(x: number, y: number, columns: boolean): Edge {
  if (columns && Math.min(x, 1 - x) < Math.min(0.3, y, 1 - y)) return x < 0.5 ? 'left' : 'right';
  return y < 0.3 ? 'top' : y > 0.7 ? 'bottom' : 'center';
}
