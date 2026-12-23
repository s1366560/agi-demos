import {
  createContext,
  useContext,
  useLayoutEffect,
  useMemo,
  useRef,
  useSyncExternalStore,
  type ReactNode,
} from 'react';
import { localeRuntime, useI18n, type I18nKey, type TranslationParams } from '@/i18n/localeRuntime';
import type { PluginNavigation } from '@/components/PluginsPanel';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import { canOpen, targetOf } from '../settings/catalog';
import { NotificationStore } from './store';
import { PluginTaskProvider } from './pluginTasks';

type Tab = PluginNavigation['tab'];
export type Destination =
  | 'setup'
  | `plugins:${Tab}`
  | 'settings:network'
  | 'settings:security'
  | 'settings:inspector'
  | `config:${string}`;
const names: Record<string, I18nKey> = {
  setup: 'plugin.hub.title',
  'settings:network': 'settings.cat.network',
  'settings:security': 'settings.cat.security',
  'settings:inspector': 'settings.cat.inspector',
  'plugins:installed': 'plugin.installed',
  'plugins:market': 'plugin.market',
  'plugins:diagnostics': 'plugin.hub.diagnostics',
  'plugins:custom': 'plugin.install',
  'plugins:tasks': 'notice.pluginTasks',
};
type Issue = { key: I18nKey; detail?: string };

/** Per-authority channel. Store localization keys and the return destination only.
 * No editor, credential, draft, request body or write callback survives navigation. */
class Panel {
  private publisher;
  private controller = new AbortController();
  private issues = new Map<string, Issue>();
  private visible = 0;
  private listeners = new Set<() => void>();
  constructor(
    private readonly store: NotificationStore,
    readonly target: Destination,
    private open: (target: Destination) => void,
    private pluginLabel?: () => string | undefined,
  ) {
    this.publisher = store.connect('', this.controller.signal);
  }

  private sync(id: string, issue: Issue) {
    const t = localeRuntime.translate.bind(localeRuntime);
    this.publisher.publishNotice({
      id,
      viewId: this.target === 'setup' || this.target.startsWith('plugins:') ? 'host:plugins' : undefined,
      title: t(issue.key),
      detail: issue.detail ?? this.pluginLabel?.(),
      inline: this.visible > 0,
      context: t(names[this.target] ?? 'settings.title'),
      action: {
        label: t(
          this.target === 'setup' || this.target.startsWith('plugins:')
            ? 'notice.openPanel'
            : 'notice.openSettings',
        ),
        run: () => this.open(this.target),
      },
    });
  }
  refresh = () => this.issues.forEach((v, k) => this.sync(k, v));
  enter = () => {
    this.visible++;
    this.refresh();
    return () => {
      this.visible--;
      this.refresh();
    };
  };
  subscribe = (fn: () => void) => {
    this.listeners.add(fn);
    return () => {
      this.listeners.delete(fn);
    };
  };
  read = () => this.issues;
  active = () => (this.controller.signal.aborted ? null : this);
  remember = (key: I18nKey, detail?: string, params?: TranslationParams) => {
    if (this.controller.signal.aborted) return;
    this.store.remember('', [localeRuntime.translate(key, params), detail].filter(Boolean).join(' · '));
  };
  report = (id: string, key: I18nKey, detail?: string) => {
    if (this.controller.signal.aborted) return;
    const old = this.issues.get(id);
    if (old && old.key === key && old.detail === detail) return;
    const issue = { key, detail };
    this.issues = new Map(this.issues).set(id, issue);
    this.sync(id, issue);
    this.listeners.forEach((fn) => fn());
  };
  resolve = (id: string, reason: 'resolved' | 'removed' = 'resolved') => {
    if (!this.issues.has(id)) return;
    this.issues = new Map(this.issues);
    this.issues.delete(id);
    this.publisher.withdrawNotice(id, reason);
    this.listeners.forEach((fn) => fn());
  };
  retire() {
    this.controller.abort();
    this.issues = new Map();
    this.listeners.forEach((fn) => fn());
  }
}

export class PanelIssues {
  private panels = new Map<Destination, Panel>();
  constructor(
    private store: NotificationStore,
    private open: (target: Destination) => void,
    private pluginLabel?: (id: string) => string | undefined,
  ) {}
  for(target: Destination) {
    let panel = this.panels.get(target);
    if (!panel) {
      panel = new Panel(
        this.store,
        target,
        this.open,
        target.startsWith('config:') ? () => this.pluginLabel?.(target.slice(7)) : undefined,
      );
      this.panels.set(target, panel);
    }
    return panel;
  }
  restrict(keep: (target: Destination) => boolean) {
    for (const [key, panel] of this.panels) {
      if (keep(key)) continue;
      this.panels.delete(key);
      panel.retire();
    }
  }
  refresh() {
    this.panels.forEach((p) => p.refresh());
  }
}

const Panels = createContext<PanelIssues | null>(null);
export function usePanels() {
  return useContext(Panels);
}
export function usePanel(target: Destination, visible = true) {
  const host = usePanels();
  const panels = useMemo(() => host ?? new PanelIssues(new NotificationStore(), () => {}), [host]);
  const panel = panels.for(target);
  // A replacement can keep its editor mounted. Rebind it after retirement,
  // while late callbacks still carry the old, aborted channel.
  useSyncExternalStore(panel.subscribe, panel.active);
  useLayoutEffect(() => (visible ? panel.enter() : undefined), [panel, visible]);
  return panel;
}
const empty = new Map<string, Issue>();
const noRecords = () => empty;
const noStore = () => () => {};
export function usePanelRecords(panel?: Panel) {
  return useSyncExternalStore(panel?.subscribe ?? noStore, panel?.read ?? noRecords);
}

export function PanelFeedback({
  store,
  assembly,
  openSettings,
  select,
  children,
}: {
  store: NotificationStore;
  assembly: UiAssemblyDto;
  select: (tab: Tab) => void;
  openSettings: (cat: string, target?: { viewId: string; tab: string }) => void;
  children: ReactNode;
}) {
  const { locale } = useI18n();
  const latest = useRef({ assembly, openSettings, select });
  latest.current = { assembly, openSettings, select };
  const panels = useMemo(
    () =>
      new PanelIssues(
        store,
        (target) => {
          const { assembly, openSettings, select } = latest.current;
          if (target === 'setup') return select(assembly.host_access?.can_manage_plugins ? 'tasks' : 'installed');
          if (target.startsWith('plugins:')) {
            if (assembly.host_access?.can_inspect_plugins) select(target.slice(8) as Tab);
          } else if (target.startsWith('config:')) {
            const section = assembly.settings_sections.find((s) => s.plugin_id === target.slice(7));
            if (section) openSettings('plugin', { viewId: targetOf(section), tab: '' });
          } else {
            const cat = target.slice(9);
            if (canOpen('host:' + cat, assembly.host_access)) openSettings(cat);
          }
        },
        (id) => latest.current.assembly.settings_sections.find((s) => s.plugin_id === id)?.plugin_name,
      ),
    [store],
  );
  // Retire old authority channels, but survive StrictMode's immediate reattachment.
  const attached = useRef<PanelIssues | null>(null);
  useLayoutEffect(() => {
    attached.current = panels;
    return () => {
      attached.current = null;
      queueMicrotask(() => {
        if (attached.current !== panels) panels.restrict(() => false);
      });
    };
  }, [panels]);
  const previous = useRef(assembly);
  useLayoutEffect(() => {
    const prev = previous.current;
    previous.current = assembly;
    const access = assembly.host_access;
    panels.restrict((target) => {
      if (target === 'setup') return !!access?.can_inspect_plugins;
      if (target.startsWith('plugins:'))
        return !!access?.can_inspect_plugins && (target === 'plugins:installed' || !!access.can_manage_plugins);
      if (target.startsWith('config:')) {
        const id = target.slice(7);
        return (
          assembly.settings_sections.some((s) => s.plugin_id === id) &&
          prev.plugin_generations?.[id] === assembly.plugin_generations?.[id]
        );
      }
      return canOpen('host:' + target.slice(9), access);
    });
  }, [panels, assembly]);
  useLayoutEffect(() => panels.refresh(), [panels, locale]);
  const tasks =
    assembly.host_access?.can_inspect_plugins && assembly.host_access.can_manage_plugins
      ? panels.for('plugins:tasks')
      : undefined;
  return (
    <Panels.Provider value={panels}>
      <PluginTaskProvider panel={tasks}>{children}</PluginTaskProvider>
    </Panels.Provider>
  );
}
