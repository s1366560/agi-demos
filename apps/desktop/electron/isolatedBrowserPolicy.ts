import { createHash } from 'node:crypto';

export const ISOLATED_BROWSER_PARTITION_PREFIX = 'ephemeral-browser-';
export const ISOLATED_BROWSER_CSP =
  "frame-src 'none'; worker-src 'none'; object-src 'none'; base-uri 'self'; form-action 'self'; connect-src 'self'";

export const ALLOWED_CDP_METHODS: ReadonlySet<string> = new Set([
  'Page.getFrameTree',
  'Page.createIsolatedWorld',
  'Runtime.callFunctionOn',
  'Page.captureScreenshot',
]);

export const ISOLATED_BROWSER_RPC_METHODS = Object.freeze([
  'browser.open',
  'browser.locate',
  'browser.preview',
  'browser.commit',
  'browser.close',
] as const);

const MAX_URL_LENGTH = 4096;
const MAX_LABEL_LENGTH = 96;

export type BrowserActionKind = 'click' | 'type' | 'select';

export interface DebuggerLike {
  isAttached(): boolean;
  attach(protocolVersion?: string): void;
  detach(): void;
  sendCommand(method: string, commandParams?: Record<string, unknown>): Promise<unknown>;
}

export interface IsolatedBrowserSessionLike {
  setPermissionCheckHandler(handler: (() => boolean) | null): void;
  setPermissionRequestHandler(
    handler:
      | ((wc: unknown, permission: string, callback: (granted: boolean) => void) => void)
      | null,
  ): void;
  setDevicePermissionHandler?(handler: (() => boolean) | null): void;
  setDisplayMediaRequestHandler?(
    handler:
      | ((req: unknown, callback: (streams: Record<string, unknown>) => void) => void)
      | null,
  ): void;
  on(event: 'will-download', listener: (event: { preventDefault(): void }) => void): void;
  webRequest: {
    onBeforeRequest(
      listener:
        | ((
            details: { url: string; resourceType: string },
            callback: (resp: { cancel?: boolean }) => void,
          ) => void)
        | null,
    ): void;
    onHeadersReceived(
      listener:
        | ((
            details: { resourceType: string; responseHeaders?: Record<string, string[]> },
            callback: (resp: { responseHeaders?: Record<string, string[]> }) => void,
          ) => void)
        | null,
    ): void;
  };
  closeAllConnections?(): Promise<void>;
  clearCache?(): Promise<void>;
  clearStorageData?(): Promise<void>;
  clearData?(): Promise<void>;
}

export interface IsolatedBrowserWebPreferences {
  readonly session: IsolatedBrowserSessionLike;
  readonly preload: undefined;
  readonly sandbox: true;
  readonly contextIsolation: true;
  readonly nodeIntegration: false;
  readonly nodeIntegrationInWorker: false;
  readonly nodeIntegrationInSubFrames: false;
  readonly webviewTag: false;
  readonly devTools: false;
  readonly navigateOnDragDrop: false;
  readonly disableDialogs: true;
  readonly spellcheck: false;
  readonly backgroundThrottling: false;
  readonly webSecurity: true;
  readonly allowRunningInsecureContent: false;
}

export interface IsolatedBrowserWindowSpec {
  readonly title: string;
  readonly width: number;
  readonly height: number;
  readonly show: false;
  readonly autoHideMenuBar: true;
  readonly fullscreenable: false;
  readonly webPreferences: IsolatedBrowserWebPreferences;
}

export interface IsolatedBrowserWebContentsLike {
  readonly debugger: DebuggerLike;
  getURL(): string;
  isDestroyed(): boolean;
  isLoadingMainFrame(): boolean;
  setWindowOpenHandler(handler: (details: { url: string }) => { action: 'deny' }): void;
  setWebRTCIPHandlingPolicy(policy: 'disable_non_proxied_udp'): void;
  on(event: string, listener: (...args: unknown[]) => void): void;
  removeListener?(event: string, listener: (...args: unknown[]) => void): void;
}

export interface IsolatedBrowserWindowLike {
  readonly webContents: IsolatedBrowserWebContentsLike;
  removeMenu?(): void;
  loadURL(url: string): Promise<void>;
  show(): void;
  isVisible(): boolean;
  isMinimized(): boolean;
  isDestroyed(): boolean;
  destroy(): void;
  on(event: string, listener: (...args: unknown[]) => void): void;
  once(event: string, listener: (...args: unknown[]) => void): void;
}

export interface IsolatedBrowserControllerDeps {
  readonly createSession: (
    partition: string,
    options: { cache: false },
  ) => IsolatedBrowserSessionLike;
  readonly createWindow: (spec: IsolatedBrowserWindowSpec) => IsolatedBrowserWindowLike;
  readonly getBlockedPorts?: () => ReadonlySet<number>;
  readonly randomUUID?: () => string;
}

export interface ControlBox {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
  readonly viewportWidth: number;
  readonly viewportHeight: number;
}

export function sha256Prefixed(data: Buffer | string): string {
  return `sha256:${createHash('sha256').update(data).digest('hex')}`;
}

function parseCanonicalDecimalIpv4(host: string): [number, number, number, number] | null {
  if (!/^(?:0|[1-9]\d{0,2})(?:\.(?:0|[1-9]\d{0,2})){3}$/.test(host)) {
    return null;
  }
  const parts = host.split('.');
  const nums = parts.map((p) => Number(p));
  if (nums.some((n) => !Number.isInteger(n) || n < 0 || n > 255)) {
    return null;
  }
  return [nums[0], nums[1], nums[2], nums[3]];
}

function isNonCanonicalNumericHostname(host: string): boolean {
  const labels = host.split('.');
  if (labels.length === 0) return true;
  return labels.every(
    (seg) =>
      seg.length > 0 &&
      (/^\d+$/.test(seg) || /^0x[0-9a-f]+$/i.test(seg)),
  );
}

function isPrivateOrLoopbackIpv4(octets: [number, number, number, number]): boolean {
  const [a, b] = octets;
  if (a === 0 || a === 10 || a === 127) return true;
  if (a === 169 && b === 254) return true;
  if (a === 172 && b >= 16 && b <= 31) return true;
  if (a === 192 && b === 168) return true;
  if (a === 100 && b >= 64 && b <= 127) return true;
  if (a >= 224) return true;
  return false;
}

export function parseIpv6Segments(rawIpv6: string): number[] | null {
  const lower = rawIpv6.toLowerCase();
  if (!lower || lower.length > 45 || lower.includes('%')) {
    return null;
  }
  const doubleColonParts = lower.split('::');
  if (doubleColonParts.length > 2) {
    return null;
  }

  const parseHalf = (half: string, allowIpv4Tail: boolean): number[] | null => {
    if (half === '') return [];
    const tokens = half.split(':');
    const out: number[] = [];
    for (let i = 0; i < tokens.length; i += 1) {
      const tok = tokens[i];
      if (allowIpv4Tail && i === tokens.length - 1 && tok.includes('.')) {
        const v4 = parseCanonicalDecimalIpv4(tok);
        if (!v4) return null;
        out.push((v4[0] << 8) | v4[1], (v4[2] << 8) | v4[3]);
      } else {
        if (!/^[0-9a-f]{1,4}$/.test(tok)) return null;
        out.push(parseInt(tok, 16));
      }
    }
    return out;
  };

  if (doubleColonParts.length === 1) {
    const segs = parseHalf(doubleColonParts[0], true);
    return segs && segs.length === 8 ? segs : null;
  }

  const left = parseHalf(doubleColonParts[0], false);
  const right = parseHalf(doubleColonParts[1], true);
  if (!left || !right) return null;
  const missing = 8 - (left.length + right.length);
  if (missing < 1) return null;
  return [...left, ...new Array<number>(missing).fill(0), ...right];
}

function isBlockedIpv6(rawIpv6: string): boolean {
  const segs = parseIpv6Segments(rawIpv6);
  // Fail closed on any malformed IPv6 literal.
  if (!segs) return true;
  const [s0, s1, s2] = segs;
  // Block everything outside global unicast 2000::/3 (covers ::, ::1, ::127.0.0.1,
  // ::ffff:0:0/96, 64:ff9b::/96, fc00::/7, fe80::/10, fec0::/10, ff00::/8, etc.).
  if ((s0 & 0xe000) !== 0x2000) {
    return true;
  }
  // Block Teredo (2001::/32), documentation (2001:db8::/32), benchmarking (2001:2::/48),
  // ORCHID/IETF protocol (2001:10::/28, 2001:20::/28), 6to4 (2002::/16), and 3fff::/20.
  if (s0 === 0x2001) {
    if (
      s1 === 0x0000 ||
      s1 === 0x0db8 ||
      (s1 === 0x0002 && s2 === 0x0000) ||
      (s1 & 0xfff0) === 0x0010 ||
      (s1 & 0xfff0) === 0x0020
    ) {
      return true;
    }
  }
  if (s0 === 0x2002) {
    return true;
  }
  if (s0 === 0x3fff && (s1 & 0xf000) === 0x0000) {
    return true;
  }
  return false;
}

export function isBlockedBrowserHostname(hostname: string): boolean {
  const unbracketed =
    hostname.startsWith('[') && hostname.endsWith(']') ? hostname.slice(1, -1) : hostname;
  const normalized = unbracketed.replace(/\.+$/, '').toLowerCase();
  if (!normalized) return true;
  if (
    normalized === 'localhost' ||
    normalized.endsWith('.localhost') ||
    normalized.endsWith('.local') ||
    normalized.endsWith('.internal')
  ) {
    return true;
  }
  if (normalized.includes(':')) {
    return isBlockedIpv6(normalized);
  }
  const canonicalV4 = parseCanonicalDecimalIpv4(normalized);
  if (canonicalV4) {
    return isPrivateOrLoopbackIpv4(canonicalV4);
  }
  // Block octal (0177.0.0.1), hex (0x7f000001), integer (2130706433), and shortened (127.1) IPs.
  if (isNonCanonicalNumericHostname(normalized)) {
    return true;
  }
  return false;
}

export function collectBlockedBrowserPorts(
  baseUrl?: string | null,
  trustedOrigins?: ReadonlySet<string> | null,
  bridgePort?: number | null,
): Set<number> {
  const ports = new Set<number>();
  const addUrlPort = (raw: string | null | undefined): void => {
    if (!raw) return;
    try {
      const parsed = new URL(raw);
      if (parsed.port) {
        const n = Number(parsed.port);
        if (Number.isInteger(n) && n > 0 && n <= 65535) {
          ports.add(n);
        }
      }
    } catch {
      // Ignore malformed origin entries
    }
  };
  addUrlPort(baseUrl);
  if (trustedOrigins) {
    for (const origin of trustedOrigins) {
      addUrlPort(origin);
    }
  }
  if (typeof bridgePort === 'number' && Number.isInteger(bridgePort) && bridgePort > 0) {
    ports.add(bridgePort);
  }
  return ports;
}

export function validateIsolatedBrowserUrl(
  rawUrl: unknown,
  blockedPorts?: ReadonlySet<number>,
): string | null {
  if (
    typeof rawUrl !== 'string' ||
    rawUrl.length === 0 ||
    rawUrl.length > MAX_URL_LENGTH ||
    /[\s\\\p{Cc}\p{Cf}]/u.test(rawUrl) ||
    !/^https:\/\/[^/?#]+/i.test(rawUrl) ||
    /^https:\/\/[^/?#]*@/i.test(rawUrl)
  ) {
    return null;
  }
  try {
    const parsed = new URL(rawUrl);
    if (
      parsed.protocol !== 'https:' ||
      !parsed.hostname ||
      parsed.username !== '' ||
      parsed.password !== ''
    ) {
      return null;
    }
    if (isBlockedBrowserHostname(parsed.hostname)) {
      return null;
    }
    const effectivePort = parsed.port ? Number(parsed.port) : 443;
    if (!Number.isInteger(effectivePort) || effectivePort < 1 || effectivePort > 65535) {
      return null;
    }
    if (blockedPorts && blockedPorts.has(effectivePort)) {
      return null;
    }
    return parsed.href;
  } catch {
    return null;
  }
}

export function isSameIsolatedOrigin(
  rawUrl: unknown,
  expectedOrigin: string,
  blockedPorts?: ReadonlySet<number>,
): boolean {
  const valid = validateIsolatedBrowserUrl(rawUrl, blockedPorts);
  if (!valid) return false;
  try {
    return new URL(valid).origin === expectedOrigin;
  } catch {
    return false;
  }
}

export async function sendAllowlistedCdpCommand<T = Record<string, unknown>>(
  debuggerClient: DebuggerLike,
  method: string,
  params: Record<string, unknown> = {},
): Promise<T> {
  if (!ALLOWED_CDP_METHODS.has(method)) {
    throw new Error(`CDP method '${method}' is not allowlisted for isolated browser`);
  }
  let safeParams = params;
  if (method === 'Page.createIsolatedWorld') {
    if (params.grantUniveralAccess === true || params.grantUniversalAccess === true) {
      throw new Error('Page.createIsolatedWorld must set grantUniveralAccess: false');
    }
    const copy: Record<string, unknown> = { ...params, grantUniveralAccess: false };
    delete copy.grantUniversalAccess;
    safeParams = copy;
  }
  return (await debuggerClient.sendCommand(method, safeParams)) as T;
}

export function cleanControlLabel(raw: unknown): string | null {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim().replace(/\s+/g, ' ');
  if (
    trimmed.length === 0 ||
    trimmed.length > MAX_LABEL_LENGTH ||
    /[\p{Cc}\p{Cf}]/u.test(trimmed)
  ) {
    return null;
  }
  return trimmed;
}

export function parseLocatorSpec(rawSelector: unknown): {
  action: BrowserActionKind;
  scope: string | null;
  option: string | null;
} {
  if (typeof rawSelector !== 'string' || rawSelector.trim().length === 0) {
    return { action: 'click', scope: null, option: null };
  }
  const trimmed = rawSelector.trim();
  if (trimmed.startsWith('{')) {
    try {
      const parsed = JSON.parse(trimmed) as {
        action?: unknown;
        scope?: unknown;
        option?: unknown;
      };
      const action: BrowserActionKind =
        parsed.action === 'type' || parsed.action === 'select' || parsed.action === 'click'
          ? parsed.action
          : 'click';
      const scope = parsed.scope != null ? cleanControlLabel(parsed.scope) : null;
      const option = parsed.option != null ? cleanControlLabel(parsed.option) : null;
      return { action, scope, option };
    } catch {
      return { action: 'click', scope: null, option: null };
    }
  }
  return { action: 'click', scope: cleanControlLabel(trimmed), option: null };
}

export function computePreviewClip(box: ControlBox): {
  x: number;
  y: number;
  width: number;
  height: number;
} {
  const vw = Math.max(1, Math.round(box.viewportWidth || 1280));
  const vh = Math.max(1, Math.round(box.viewportHeight || 720));
  const cx = box.x + box.width / 2;
  const cy = box.y + box.height / 2;
  const width = Math.min(vw, Math.max(240, Math.round(box.width + 48)));
  const height = Math.min(vh, Math.max(108, Math.round(box.height + 48)));
  const x = Math.min(Math.max(0, vw - width), Math.max(0, Math.round(cx - width / 2)));
  const y = Math.min(Math.max(0, vh - height), Math.max(0, Math.round(cy - height / 2)));
  return { x, y, width, height };
}

// Runs exclusively inside a Page.createIsolatedWorld(grantUniveralAccess: false) execution context.
export const ISOLATED_CONTROL_LOCATOR_FN = `function locate(action, name, origin, scope, choice) {
  const norm = (s) => String(s || '').trim().replace(/\\s+/gu, ' ').normalize().toLowerCase();
  const wanted = norm(name);
  const inside = scope ? norm(scope) : null;
  const optionName = choice ? norm(choice) : null;
  const buttons = '[type=button],[type=submit],[type=reset],[type=checkbox],[type=radio]';
  const selector = {
    type: 'input:not(' + buttons + '), textarea',
    select: 'select',
    click: 'button, a[href], input:is(' + buttons + '), [role=button], [role=link], [role=menuitem]',
  }[action];
  const unavailable = '[contenteditable],[inert],[aria-hidden=true i]';
  const sensitiveRe = /pass(word|code)?|pin\\b|card|\\bcc-|cvv|cvc|secret|token|one.time|\\botp\\b|verification/i;
  const visible = (el) => el instanceof HTMLElement && (!el.checkVisibility || el.checkVisibility({ opacityProperty: true, visibilityProperty: true }));
  const labelText = (el) => {
    if (!el) return '';
    const walk = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    const parts = [];
    for (let node = walk.nextNode(), n = 0; node && n < 256; node = walk.nextNode(), n += 1) {
      if (node.parentElement && node.parentElement.closest('textarea,input,select,[contenteditable],script,style,[hidden],[aria-hidden=true i]')) continue;
      parts.push(node.data);
    }
    return parts.join(' ');
  };
  const labelOf = (el, group) => {
    const ref = el.getAttribute && el.getAttribute('aria-labelledby');
    if (ref && ref.trim()) return ref.trim().split(/\\s+/).map((id) => labelText(document.getElementById(id))).join(' ');
    const aria = el.getAttribute && el.getAttribute('aria-label');
    if (aria) return aria;
    if (group) {
      const headers = el.querySelectorAll(':scope > :is(legend,h1,h2,h3,h4,h5,h6,[role=heading],th[scope=row],[role=rowheader])');
      return headers.length === 1 && visible(headers[0]) ? labelText(headers[0]) : '';
    }
    if (el.labels && el.labels.length) return Array.from(el.labels, labelText).join(' ');
    if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) return el.placeholder || '';
    return labelText(el);
  };
  const kindOf = (el) => {
    if (el.closest(unavailable)) return null;
    if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement || el instanceof HTMLSelectElement) {
      const t = el.type;
      if (action === 'click') return ['button', 'submit', 'reset'].includes(t) ? 'button' : (['checkbox', 'radio'].includes(t) ? t : null);
      if (!['', 'on', 'off'].includes(el.autocomplete || '') || sensitiveRe.test((el.name || '') + ' ' + (el.id || '') + ' ' + name)) return null;
      if (action === 'select') return t === 'select-one' && el.size <= 1 ? 'select' : null;
      if (!['text', 'search', 'textarea'].includes(t) || el.readOnly || getComputedStyle(el).webkitTextSecurity !== 'none') return null;
      return 'field';
    }
    if (el instanceof HTMLAnchorElement) {
      if (el.origin !== origin || el.hasAttribute('download') || (el.target && el.target !== '_self')) return null;
      return 'link';
    }
    if (el instanceof HTMLButtonElement || el.getAttribute('role') === 'button') return 'button';
    if (el.getAttribute('role') === 'link') return 'link';
    if (el.getAttribute('role') === 'menuitem') return 'menuitem';
    return null;
  };
  const fnv1a = (str) => {
    let h = 2166136261;
    for (let i = 0; i < str.length; i += 1) {
      h ^= str.charCodeAt(i);
      h = Math.imul(h, 16777619) >>> 0;
    }
    return h.toString(16);
  };
  const domSignature = (el, role) => JSON.stringify({
    url: location.href,
    title: document.title,
    role,
    checked: el && 'checked' in el ? Boolean(el.checked) : null,
    selectedIndex: el && 'selectedIndex' in el ? el.selectedIndex : null,
    expanded: el && el.getAttribute ? el.getAttribute('aria-expanded') : null,
    valueHash: el && typeof el.value === 'string' ? fnv1a(el.value) : null,
    disabled: Boolean(el && el.disabled),
    bodyChildren: document.body ? document.body.children.length : 0,
  });
  const activeRoot = () => {
    let r = document;
    for (const d of document.querySelectorAll('dialog:modal,[aria-modal=true i]:is(dialog,[role=dialog],[role=alertdialog])')) {
      if (!visible(d)) continue;
      if (!r.contains(d)) return null;
      r = d;
    }
    return r;
  };
  const root = activeRoot();
  if (!root) return null;
  const startHref = location.href;
  const startFocus = document.activeElement;
  let stale = false;
  let target = null;
  let cancelWait = null;
  const invalidate = () => { stale = true; };
  const evTypes = ['keydown', 'pointerdown', 'wheel', 'input', 'change', 'scroll', 'paste', 'drop', 'pagehide'];
  for (const t of evTypes) window.addEventListener(t, invalidate, true);
  const observer = new MutationObserver(invalidate);
  const timer = setTimeout(() => release(), 30000);
  function release() {
    clearTimeout(timer);
    stale = true;
    if (cancelWait) cancelWait();
    observer.disconnect();
    for (const t of evTypes) window.removeEventListener(t, invalidate, true);
  }
  function find() {
    if (stale || location.origin !== origin || location.href !== startHref || document.activeElement !== startFocus || window !== top || document.visibilityState !== 'visible' || activeRoot() !== root) return null;
    let group = root;
    if (inside) {
      const groups = root.querySelectorAll('section,article,form,fieldset,tr,dialog,[role=region],[role=group],[role=row],[role=dialog],[role=alertdialog]');
      let found = null;
      for (const g of root === document ? groups : [root, ...groups]) {
        if (!visible(g) || g.closest(unavailable)) continue;
        if (norm(labelOf(g, true)) !== inside) continue;
        if (found) return null;
        found = g;
      }
      if (!found) return undefined;
      group = found;
    }
    const nodes = group.querySelectorAll(selector);
    let match = undefined;
    for (const el of nodes) {
      if (!visible(el) || norm(labelOf(el, false)) !== wanted) continue;
      if (el.matches(':disabled') || el.closest('[aria-disabled=true i],[aria-busy=true i]')) return null;
      const r = el.getBoundingClientRect();
      if (r.width < 3 || r.height < 3 || r.x < 0 || r.y < 0 || r.x + r.width > innerWidth || r.y + r.height > innerHeight) continue;
      const role = kindOf(el);
      if (!role || match) return null;
      let option = null;
      if (action === 'select') {
        for (const opt of el.options) {
          if (norm(opt.label) !== optionName) continue;
          if (option || opt.matches(':disabled') || opt.closest('[hidden],[aria-disabled=true i],[aria-hidden=true i]')) return null;
          option = opt;
        }
        if (!option) return null;
      }
      const hit = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
      if (!hit || !el.contains(hit)) return null;
      match = { el, group, option, info: { role, x: r.x, y: r.y, width: r.width, height: r.height, viewportWidth: innerWidth, viewportHeight: innerHeight, domStateHash: domSignature(el, role) } };
    }
    return match;
  }
  const same = (a, b) => Boolean(a && b && a.el === b.el && a.group === b.group && a.option === b.option && a.info.x === b.info.x && a.info.y === b.info.y && a.info.width === b.info.width && a.info.height === b.info.height && a.info.domStateHash === b.info.domStateHash);
  function waitFrames(ms, probe) {
    return new Promise((resolve) => {
      let raf = 0;
      const to = setTimeout(() => done(null), ms);
      function done(v) { clearTimeout(to); cancelAnimationFrame(raf); cancelWait = null; resolve(v); }
      function tick() {
        let v;
        try { v = probe(); } catch { return done(null); }
        if (v !== undefined) return done(v);
        raf = requestAnimationFrame(tick);
      }
      cancelWait = () => done(null);
      raf = requestAnimationFrame(tick);
    });
  }
  function ready() {
    let last = undefined;
    return waitFrames(1500, () => {
      const now = find();
      if (now === null || (last && (!now || now.el !== last.el || now.group !== last.group))) return null;
      if (same(last, now)) {
        target = now;
        observer.observe(target.el, { attributes: true, childList: true, characterData: true, subtree: true });
        return target.info;
      }
      last = now;
    }).then((res) => {
      if (!res) release();
      return res;
    });
  }
  return {
    ready,
    release,
    current() { return Boolean(target && same(target, find())); },
    async commit(words, until) {
      if (!this.current() || Date.now() > until) return { committed: false, confirmed: false, domChanged: false, afterDomHash: null };
      const before = target.info.domStateHash;
      const { el, option, info } = target;
      release();
      if (action === 'click') {
        HTMLElement.prototype.click.call(el);
      } else if (action === 'select') {
        if (!option) return { committed: false, confirmed: false, domChanged: false, afterDomHash: before };
        el.selectedIndex = option.index;
        el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
        el.dispatchEvent(new Event('change', { bubbles: true }));
      } else {
        const text = String(words || '');
        if ((el.maxLength >= 0 && text.length > el.maxLength) || (el instanceof HTMLInputElement && /[\\r\\n]/.test(text))) {
          return { committed: false, confirmed: false, domChanged: false, afterDomHash: before };
        }
        const proto = el instanceof HTMLInputElement ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype;
        Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, text);
        el.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertReplacementText' }));
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const after = domSignature(el, info.role);
      const domChanged = after !== before || !el.isConnected;
      return { committed: true, confirmed: domChanged, domChanged, afterDomHash: after };
    },
  };
}`;
