import { createContext, useContext, useLayoutEffect, useRef, useState } from 'react';
import type {
  ComponentPropsWithoutRef, MutableRefObject, PointerEvent, RefObject,
} from 'react';
import {
  Blocks, FileCode2, FileDiff, FileText, FolderTree, ListChecks, Terminal, type LucideIcon,
} from 'lucide-react';
import type { PluginUiSdk, RightbarEntry, RightbarLayoutProps } from '@agistack/plugin-ui-sdk';
import type { DockModel } from './model';
import type { Layout, Region, Tab } from './layout';
import type { Preferences } from './storage';
import type { Copy } from './locale';

export interface Popup {
  region: Region;
  id: string;
  x: number;
  y: number;
}

export interface Workspace {
  model: DockModel;
  issues: ReturnType<typeof import('./useLayoutIssues').useLayoutIssues>;
  layout: Layout;
  port: RightbarLayoutProps;
  sdk: PluginUiSdk;
  entries: ReadonlyMap<string, RightbarEntry>;
  nodes: Map<string, HTMLElement>;
  parking: RefObject<HTMLDivElement | null>;
  t: Copy;
  prefs: Preferences;
  setPrefs: (prefs: Preferences) => void;
  menu: (popup: Popup | null) => void;
  dragging: MutableRefObject<string | null>;
  mobile: boolean;
}

export const Context = createContext<Workspace | null>(null);
export const useWorkspace = () => useContext(Context)!;
const icons: Record<string, LucideIcon> = {
  files: FolderTree, folder: FolderTree, changes: FileDiff, diff: FileDiff,
  terminal: Terminal, plan: ListChecks, file: FileText, code: FileCode2,
};

export function EntryIcon({ entry, size = 15 }: { entry?: RightbarEntry; size?: number }) {
  const Icon = entry && Object.hasOwn(icons, entry.icon) ? icons[entry.icon] : Blocks;
  return <Icon size={size} strokeWidth={1.7} aria-hidden="true" />;
}

export function tabName(tab: Tab, entry?: RightbarEntry) {
  return tab.title || entry?.title || tab.entryId;
}

export function suffix(id: string) {
  return id.split(':').at(-1);
}

export function labelFor(region: Region, copy: Copy) {
  return region === 'right' ? copy.sidebar : copy.bottom;
}

export function Tool({ title, children, ...props }: ComponentPropsWithoutRef<'button'> & { title: string }) {
  return <button type="button" className="rb-tool" title={title} aria-label={title} {...props}>{children}</button>;
}

export function useSize(ref: RefObject<HTMLElement | null>) {
  const [size, setSize] = useState({ width: 0, height: 0 });
  useLayoutEffect(() => {
    const host = ref.current;
    if (!host) return;
    const measure = () => {
      const width = host.clientWidth;
      const height = host.clientHeight;
      setSize(prev => prev.width === width && prev.height === height ? prev : { width, height });
    };
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measure);
    observer.observe(host, { box: 'border-box' });
    return () => observer.disconnect();
  }, [ref]);
  return size;
}

/** Pointer capture keeps dragging local even across a provider's iframe. */
export function useDrag(start: () => (dx: number, dy: number) => void) {
  const drag = useRef<{ x: number; y: number; apply: ReturnType<typeof start> } | null>(null);
  const frame = useRef(0);
  const cancel = () => {
    if (frame.current) cancelAnimationFrame(frame.current);
    frame.current = 0;
    drag.current = null;
  };
  useLayoutEffect(() => cancel, []);
  return {
    onPointerDown(e: PointerEvent<HTMLElement>) {
      if (e.button !== 0 || !e.isPrimary || (e.target as HTMLElement).closest('button')) return;
      e.preventDefault();
      e.currentTarget.setPointerCapture(e.pointerId);
      drag.current = { x: e.clientX, y: e.clientY, apply: start() };
    },
    onPointerMove(e: PointerEvent<HTMLElement>) {
      const current = drag.current;
      if (!current || !e.currentTarget.hasPointerCapture(e.pointerId)) return;
      if (frame.current) cancelAnimationFrame(frame.current);
      frame.current = requestAnimationFrame(() => {
        frame.current = 0;
        current.apply(e.clientX - current.x, e.clientY - current.y);
      });
    },
    onPointerUp(e: PointerEvent<HTMLElement>) {
      if (!e.currentTarget.hasPointerCapture(e.pointerId)) return;
      const current = drag.current;
      cancel();
      if (current) current.apply(e.clientX - current.x, e.clientY - current.y);
    },
    onLostPointerCapture: cancel,
  };
}
