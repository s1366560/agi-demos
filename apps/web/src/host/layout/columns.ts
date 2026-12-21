export const CENTER_MIN = 400;
export const SIDEBAR_MIN = 220;
export const SIDEBAR_MAX = 380;
export const SIDEBAR_DEFAULT = 260;
export const SIDEBAR_AUTO_COLLAPSE = 1024;
export const SIDEBAR_DRAWER_BREAKPOINT = 768;
export const RIGHTBAR_MIN = 300;
export const RIGHTBAR_DEFAULT_RATIO = 0.42;
export const RIGHTBAR_MAX_RATIO = 0.68;

export interface LayoutComputeInput {
  viewportWidth: number;
  leftOpen: boolean;
  leftPreferredWidth: number;
  rightOpen: boolean;
  rightPreferredWidth: number;
  rightFullscreen: boolean;
}

export interface ComputedLayoutColumns {
  leftTrack: number;
  leftDrawer: boolean;
  leftAutoCollapsed: boolean;
  rightTrack: number;
  rightAutoFullscreen: boolean;
  centerMin: number;
  gridTemplateColumns: string;
}

export function clampLeftWidth(width: number): number {
  return Math.round(Math.min(SIDEBAR_MAX, Math.max(SIDEBAR_MIN, width)));
}

export function clampRightWidth(width: number, viewportWidth: number): number {
  const maxAllowed = Math.max(RIGHTBAR_MIN, Math.floor(viewportWidth * RIGHTBAR_MAX_RATIO));
  return Math.round(Math.min(maxAllowed, Math.max(RIGHTBAR_MIN, width)));
}

// Overlay availability must be independent of which panel is currently shown.
export function needsPanelOverlay(width: number, leftOpen: boolean, leftWidth: number): boolean {
  return width < SIDEBAR_DRAWER_BREAKPOINT ||
    width - (leftOpen ? clampLeftWidth(leftWidth) : 0) < CENTER_MIN + RIGHTBAR_MIN;
}

/**
 * Pure 3-column layout solver inspired by `deepseek-harness/packages/client/ui-layout`.
 *
 * Guarantees `CENTER_MIN` (400px) whenever the right sidebar is docked side-by-side,
 * auto-collapses the left sidebar below `SIDEBAR_AUTO_COLLAPSE` (1024px) when the
 * right sidebar is expanded, switches left sidebar to overlay drawer below 768px,
 * and auto-promotes the right sidebar to fullscreen on narrow viewports.
 */
export function computeLayoutColumns(input: LayoutComputeInput): ComputedLayoutColumns {
  const vw = Math.max(320, input.viewportWidth);
  const leftDrawer = vw < SIDEBAR_DRAWER_BREAKPOINT;
  const leftAutoCollapsed = !leftDrawer && vw < SIDEBAR_AUTO_COLLAPSE && input.rightOpen;
  const effectiveLeftOpen = input.leftOpen && !leftAutoCollapsed;

  const leftTrack = !effectiveLeftOpen || leftDrawer ? 0 : clampLeftWidth(input.leftPreferredWidth);

  const availableForRight = vw - leftTrack - CENTER_MIN;
  const rightAutoFullscreen = needsPanelOverlay(vw, effectiveLeftOpen, input.leftPreferredWidth);

  let rightTrack = 0;
  if (input.rightOpen && !rightAutoFullscreen && !input.rightFullscreen) {
    const desired =
      input.rightPreferredWidth > 0
        ? input.rightPreferredWidth
        : Math.round(vw * RIGHTBAR_DEFAULT_RATIO);
    rightTrack = Math.min(availableForRight, clampRightWidth(desired, vw));
  }

  const centerMin = rightTrack > 0 ? CENTER_MIN : 0;
  const gridTemplateColumns = `${leftTrack}px minmax(${centerMin}px, 1fr) ${rightTrack}px`;

  return {
    leftTrack,
    leftDrawer,
    leftAutoCollapsed,
    rightTrack,
    rightAutoFullscreen,
    centerMin,
    gridTemplateColumns,
  };
}

export function readStoredNumber(key: string, fallback: number): number {
  try {
    if (typeof localStorage === 'undefined') return fallback;
    const raw = localStorage.getItem(key);
    const parsed = raw ? Number(raw) : Number.NaN;
    return Number.isFinite(parsed) ? parsed : fallback;
  } catch {
    return fallback;
  }
}
