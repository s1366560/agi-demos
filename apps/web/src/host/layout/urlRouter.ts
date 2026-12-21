import { useEffect, useRef } from 'react';
import { NAV_GROUP_META, resolveNavGroup, type NavGroupId } from '@/host/layout/navGroups';
import type { PluginNavigation } from '@/components/PluginsPanel';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';

export type HostParsedRoute =
  | { kind: 'view'; group: NavGroupId; tab?: string; sessionId?: string }
  | { kind: 'plugins'; tab?: PluginNavigation['tab'] }
  | { kind: 'settings'; category: string };

const PLUGIN_TABS = new Set<string>(['market', 'installed', 'custom', 'tasks', 'diagnostics']);

function normalizeRouteInput(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return '';
  const withoutHash = trimmed.startsWith('#') ? trimmed.slice(1) : trimmed;
  if (!withoutHash || withoutHash === '/') return '';
  return withoutHash.startsWith('/') ? withoutHash : '/' + withoutHash;
}

export function parseHostRoute(raw: string): HostParsedRoute | null {
  const normalized = normalizeRouteInput(raw);
  if (!normalized) return null;
  const segments = normalized
    .split('/')
    .filter(Boolean)
    .map((part) => {
      try {
        return decodeURIComponent(part);
      } catch {
        return part;
      }
    });
  if (segments.length === 0) return null;
  const [head, second] = segments;
  if (head === 'chat') {
    return { kind: 'view', group: 'work', tab: 'chat', sessionId: second || undefined };
  }
  if (head === 'automations' || head === 'environment' || head === 'insights') {
    return { kind: 'view', group: head, tab: second || undefined };
  }
  if (head === 'plugins') {
    const tab = second && PLUGIN_TABS.has(second) ? (second as PluginNavigation['tab']) : undefined;
    return { kind: 'plugins', tab };
  }
  if (head === 'settings') {
    return { kind: 'settings', category: second || 'general' };
  }
  return null;
}

export function readCurrentLocationRoute(): HostParsedRoute | null {
  if (typeof window === 'undefined') return null;
  const fromHash = parseHostRoute(window.location.hash);
  if (fromHash) return fromHash;
  if (window.location.protocol !== 'file:') {
    return parseHostRoute(window.location.pathname);
  }
  return null;
}

export function resolveRouteToViewId(
  route: Extract<HostParsedRoute, { kind: 'view' }>,
  canvasViews: readonly UiAssemblyViewDto[],
): string | undefined {
  const groupViews = canvasViews.filter((view) => resolveNavGroup(view) === route.group);
  if (route.tab) {
    const exact = canvasViews.find(
      (view) =>
        view.full_view_id === route.tab ||
        view.view.id === route.tab ||
        view.plugin_id === route.tab,
    );
    if (exact) return exact.full_view_id;
  }
  return groupViews[0]?.full_view_id;
}

export interface HostRouteFormatInput {
  activeViewId: string;
  activePluginView?: UiAssemblyViewDto;
  activeSessionId?: string | null;
  pluginTab: PluginNavigation['tab'];
  settingsOpen: boolean;
  settingsCategory: string;
}

export function formatHostRoute({
  activeViewId,
  activePluginView,
  activeSessionId,
  pluginTab,
  settingsOpen,
  settingsCategory,
}: HostRouteFormatInput): string {
  if (settingsOpen) {
    return `/settings/${encodeURIComponent(settingsCategory || 'general')}`;
  }
  if (activeViewId === 'host:plugins') {
    return `/plugins/${encodeURIComponent(pluginTab)}`;
  }
  if (activePluginView) {
    const group = resolveNavGroup(activePluginView);
    const prefix = NAV_GROUP_META[group].routePrefix;
    if (group === 'work' && activePluginView.view.id === 'chat') {
      return activeSessionId ? `/chat/${encodeURIComponent(activeSessionId)}` : '/chat';
    }
    return `${prefix}/${encodeURIComponent(activePluginView.view.id)}`;
  }
  return '/chat';
}

export interface UseHostUrlRouterOptions {
  activeViewId: string;
  activePluginView?: UiAssemblyViewDto;
  activeSessionId?: string | null;
  canvasViews: readonly UiAssemblyViewDto[];
  pluginTab: PluginNavigation['tab'];
  settingsOpen: boolean;
  settingsCategory: string;
  onApplyRoute: (route: HostParsedRoute) => void;
}

/**
 * Bidirectional hash/history URL router compatible with both HTTP and Electron `file://`.
 * Uses `pushState` / `replaceState` and listens to `popstate` and `hashchange`.
 */
export function useHostUrlRouter(options: UseHostUrlRouterOptions): void {
  const {
    activeViewId,
    activePluginView,
    activeSessionId,
    pluginTab,
    settingsOpen,
    settingsCategory,
  } = options;
  const latest = useRef(options);
  latest.current = options;
  const initialHashRef = useRef<string | null>(null);
  const wroteHashRef = useRef(false);
  const hydratedRef = useRef(false);

  // Hydrate route once on mount and listen to browser Back/Forward (`popstate` / `hashchange`).
  useEffect(() => {
    if (typeof window === 'undefined') return;
    initialHashRef.current = window.location.hash;
    const initial = readCurrentLocationRoute();
    if (initial) {
      latest.current.onApplyRoute(initial);
    }
    hydratedRef.current = true;

    const handleNav = () => {
      const parsed = readCurrentLocationRoute();
      if (parsed) latest.current.onApplyRoute(parsed);
    };
    window.addEventListener('popstate', handleNav);
    window.addEventListener('hashchange', handleNav);
    return () => {
      window.removeEventListener('popstate', handleNav);
      window.removeEventListener('hashchange', handleNav);
      if (wroteHashRef.current && initialHashRef.current !== null) {
        try {
          const base = `${window.location.pathname}${window.location.search}${initialHashRef.current}`;
          window.history.replaceState(null, '', base);
        } catch {
          // Ignore restricted history API errors
        }
      }
    };
  }, []);

  // Push/replace hash route when active shell destination changes after mount.
  const prevRouteRef = useRef<string | null>(null);
  useEffect(() => {
    if (typeof window === 'undefined' || !hydratedRef.current) return;
    const nextRoute = formatHostRoute({
      activeViewId,
      activePluginView,
      activeSessionId,
      pluginTab,
      settingsOpen,
      settingsCategory,
    });
    if (prevRouteRef.current === null) {
      prevRouteRef.current = nextRoute;
      return;
    }
    if (prevRouteRef.current === nextRoute) return;
    prevRouteRef.current = nextRoute;
    const nextHash = `#${nextRoute}`;
    if (window.location.hash === nextHash) return;
    try {
      const targetUrl = `${window.location.pathname}${window.location.search}${nextHash}`;
      window.history.pushState({ agistackRoute: nextRoute }, '', targetUrl);
      wroteHashRef.current = true;
    } catch {
      try {
        window.history.replaceState(null, '', nextHash);
        wroteHashRef.current = true;
      } catch {
        // Ignore restricted history errors
      }
    }
  }, [activeViewId, activePluginView, activeSessionId, pluginTab, settingsOpen, settingsCategory]);
}
