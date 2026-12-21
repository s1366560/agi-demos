import type { ReactNode } from 'react';
import type { PluginUiTabSpec } from '@agistack/plugin-contracts/generated/PluginUiTabSpec';

export type RightbarLocation = PluginUiTabSpec['default_location'];

export interface RightbarEntry extends PluginUiTabSpec {
  /** Fully qualified plugin_id:local_id. */
  id: string;
  title: string;
  description: string;
  order: number;
  hasTitle: boolean;
  hasGuide: boolean;
}

export interface RightbarOpen {
  entryId: string;
  contentId?: string;
  title?: string;
  params?: Record<string, unknown>;
  location?: RightbarLocation;
}

export interface RightbarTabProps {
  /** Focus only the panel that owns these props. */
  focus?: () => void;
  id: string;
  params?: Record<string, unknown>;
  revision: number;
  visible: boolean;
  update: (patch: Pick<RightbarOpen, 'title' | 'params' | 'contentId'>) => void;
}

export interface RightbarNavigation {
  toggleRightbar(): void;
  toggleBottom(): void;
  openTab(spec: RightbarOpen): string | undefined;
  openResource(spec: RightbarOpen): string | undefined;
  closeTab(id: string): void;
  focusTab(id: string): void;
  moveTab(id: string, location: RightbarLocation): void;
}

export interface RightbarPresentation {
  expanded: boolean;
  fullscreen: boolean;
  width: number;
  bottomHeight: number;
}

/** Only the selected layout gets this port. Each child renders with its own SDK. */
export interface RightbarLayoutProps {
  sessionId: string | null;
  storageKey: string;
  /** Desktop storage follows the account across ephemeral loopback ports.
   * The selected layout serializes its own non-sensitive navigation state. */
  persisted?: {
    preferences: string | null;
    layout: string | null;
    savePreferences(json: string): void | Promise<boolean | void>;
    saveLayout(json: string): void | Promise<boolean | void>;
  };
  /** True when the shell cannot fit a panel beside the main view. */
  compact?: boolean;
  entries: readonly RightbarEntry[];
  right: HTMLElement | null;
  bottom: HTMLElement | null;
  overlay: HTMLElement | null;
  bind: (navigation: RightbarNavigation) => () => void;
  present: (state: RightbarPresentation) => void;
  /** Closing a task is distinct from detaching or hiding a React tree. */
  onTabClosed?: (entryId: string, tabId: string) => void;
  /** Explicitly reopen this window's layout after closing its active panels. */
  usePublishedLayout?: () => Promise<void>;
  renderTab: (entryId: string, props: RightbarTabProps, surface?: 'body' | 'title' | 'guide') => ReactNode;
}
