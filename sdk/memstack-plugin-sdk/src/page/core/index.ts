/**
 * The only host surface a signed page may use.
 *
 * Pages talk to the workbench through the handshake on `window.memstack`.
 * They do not import host modules, and the host does not rewrite their imports.
 */

import { normalizePageError } from './pageError';

export { isPageHostError, normalizePageError, type PageHostError } from './pageError';
export { retryPageSubscription, subscribePageEvent, type PageNotification } from './events';
export type { TaskSseEvent, TaskStreamHandlers } from './taskStream';

export const PAGE_HANDSHAKE_PROTOCOL = 'memstack.page.handshake/1';
export const PAGE_HANDSHAKE_VERSION = 1;

export interface PageHandshake {
  readonly type: 'hello';
  readonly protocol: typeof PAGE_HANDSHAKE_PROTOCOL;
  readonly versions: readonly number[];
  readonly capabilities: readonly string[];
  readonly mountId: string;
  readonly generation: string;
}

export interface PageRuntime {
  readonly handshake: PageHandshake | null;
  hasCapability(name: string): boolean;
  invoke(
    name: string,
    payload?: Record<string, unknown>,
    options?: { signal?: AbortSignal; onEvent?: (value: unknown) => void },
  ): Promise<unknown>;
  getContext(): Promise<unknown>;
}

interface PageWindow {
  memstack?: PageRuntime;
}

function runtime(): PageRuntime {
  const page = (globalThis as PageWindow).memstack;
  if (!page) throw normalizePageError('page_runtime_unavailable');
  return page;
}

/** The handshake the host already sent, or null before it arrives. */
export function readHandshake(): PageHandshake | null {
  const hello = runtime().handshake;
  if (
    !hello ||
    hello.type !== 'hello' ||
    hello.protocol !== PAGE_HANDSHAKE_PROTOCOL ||
    !Array.isArray(hello.versions) ||
    !hello.versions.includes(PAGE_HANDSHAKE_VERSION) ||
    typeof hello.mountId !== 'string' ||
    !hello.mountId ||
    typeof hello.generation !== 'string' ||
    !hello.generation
  ) {
    return null;
  }
  return hello;
}

/** True when this host offered the capability for the negotiated protocol. */
export function hasCapability(name: string): boolean {
  const hello = readHandshake();
  return hello !== null && hello.capabilities.includes(name) && runtime().hasCapability(name);
}

/**
 * Call a host capability. A page degrades when the host did not offer it:
 * the call is not sent.
 */
export async function callCapability<T>(name: string, call: () => Promise<T>): Promise<T> {
  if (!hasCapability(name)) throw normalizePageError('page_capability_unavailable');
  try {
    return await call();
  } catch (error) {
    throw normalizePageError(error);
  }
}

export function invoke(
  name: string,
  payload?: Record<string, unknown>,
  options?: { signal?: AbortSignal; onEvent?: (value: unknown) => void },
): Promise<unknown> {
  return callCapability('invoke', () => runtime().invoke(name, payload, options));
}

export function getContext(): Promise<unknown> {
  return callCapability('scope', () => runtime().getContext());
}

export type {
  RichPageCallOptions,
  RichPageContext,
  RichPageFileContent,
  RichPageNavigateOptions,
  RichPageRuntime,
} from './pageRuntime';

export {
  formatDateOnly,
  formatDateTime,
  formatDateTimeFull,
  formatCallDuration,
  formatDistanceToNow,
  formatDistanceToNowCN,
  formatDuration,
  formatDurationVerbose,
  formatRelativeTime,
  formatTimeOnly,
} from './dates';
export { logger } from './logger';
export {
  getWebOperationAvailabilityV2,
  runWebOperationV2,
  subscribeWebOperationAvailabilityV2,
  WebOperationCleanupErrorV2,
} from './operation';
export type { PageOperationGeneration, WebOperationContextV2 } from './operation';
export { onTenantScopeRetired, retireTenantScope } from './scope';
export { colors, darkTheme, lightTheme } from './theme/antdTheme';
export type { ThemeConfig } from './theme/antdTheme';
