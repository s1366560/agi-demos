import { accessSync, constants, statSync } from 'node:fs';
import { join } from 'node:path';
import type { Browser, BrowserContext, CDPSession, Page } from 'playwright-core';

type Params = Record<string, unknown>;
type Notify = (method: string, params: unknown) => void;
type Tab = { id: number; page: Page; session?: CDPSession; groupId?: number };

// This transport owns one fresh headless browser per authenticated connection.
// All CDP commands go to an individual page in its private browser context.
const PAGE_COMMANDS = [
  'Page.enable', 'Page.navigate', 'Page.reload', 'Page.getFrameTree', 'Page.createIsolatedWorld',
  'Page.getLayoutMetrics', 'Page.captureScreenshot', 'Page.getNavigationHistory', 'Page.navigateToHistoryEntry',
  'Page.setLifecycleEventsEnabled', 'Page.handleJavaScriptDialog',
  'Runtime.enable', 'Runtime.evaluate', 'Runtime.callFunctionOn', 'Runtime.releaseObject',
  'Input.dispatchMouseEvent', 'Input.dispatchKeyEvent', 'Input.insertText',
  'Emulation.setFocusEmulationEnabled', 'Log.enable', 'DOM.describeNode',
] as const;

const PAGE_EVENTS = new Set([
  'Page.loadEventFired', 'Page.frameNavigated', 'Page.lifecycleEvent', 'Page.javascriptDialogOpening',
  'Page.javascriptDialogClosed', 'Runtime.executionContextsCleared', 'Runtime.executionContextDestroyed',
  'Runtime.consoleAPICalled', 'Log.entryAdded',
]);

export function browserExecutable(): string | undefined {
  const paths = process.platform === 'darwin'
    ? ['/Applications/Google Chrome.app/Contents/MacOS/Google Chrome']
    : process.platform === 'win32'
      ? [process.env.ProgramFiles, process.env['ProgramFiles(x86)'], process.env.LOCALAPPDATA]
        .flatMap(root => root ? [join(root, 'Google', 'Chrome', 'Application', 'chrome.exe')] : [])
      : ['/opt/google/chrome/chrome', '/usr/bin/google-chrome', '/usr/bin/google-chrome-stable'];
  return paths.find(path => {
    try {
      accessSync(path, constants.X_OK);
      return statSync(path).isFile();
    } catch {
      return false;
    }
  });
}

function permittedUrl(url: unknown): url is string {
  if (url === 'about:blank') return true;
  if (typeof url !== 'string' || !/^https?:\/\//i.test(url)) return false;
  try {
    const parsed = new URL(url);
    return !parsed.username && !parsed.password;
  } catch {
    return false;
  }
}

function object(value: unknown): value is Params {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

function pageCommand(request: Params) {
  const method = PAGE_COMMANDS.find(name => name === request.method);
  if (!method) throw new Error('CDP method not allowed');
  if (request.sessionId !== undefined) throw new Error('Child CDP sessions not allowed');
  const params = request.params === undefined ? {} : request.params;
  if (!object(params)) throw new Error('Invalid CDP parameters');
  if (method === 'Page.navigate' && !permittedUrl(params.url)) throw new Error('URL not allowed');
  // The legacy snapshot client requests universal cross-origin privileges.
  // Its script only needs an isolated execution context for the current page.
  if (method === 'Page.createIsolatedWorld') {
    return { method, params: { frameId: params.frameId, worldName: params.worldName } };
  }
  return { method, params };
}

export function createChromeBridge(notify: Notify) {
  const tabs = new Map<number, Tab>();
  const groups = new Map<string, number>();
  let activeId = 0;
  let nextId = 1;
  let browser: Browser | undefined;
  let starting: Promise<BrowserContext> | undefined;
  let closed = false;
  let closing: Promise<void> | undefined;
  let pending = Promise.resolve();

  function tabById(id: unknown) {
    const tab = typeof id === 'number' && tabs.get(id);
    if (!tab || tab.page.isClosed() || !permittedUrl(tab.page.url())) throw new Error('Unknown tab');
    return tab;
  }

  function track(page: Page): Tab {
    const tab: Tab = { id: nextId++, page };
    tabs.set(tab.id, tab);
    if (!activeId) activeId = tab.id;
    page.once('close', () => {
      tabs.delete(tab.id);
      if (activeId === tab.id) activeId = tabs.keys().next().value ?? 0;
    });
    page.on('popup', popup => {
      if (closed || !permittedUrl(popup.url())) void popup.close().catch(() => {});
      else track(popup);
    });
    page.on('framenavigated', frame => {
      if (frame === page.mainFrame() && !permittedUrl(frame.url())) {
        tabs.delete(tab.id);
        void page.close().catch(() => {});
      }
    });
    return tab;
  }

  async function start() {
    const { chromium } = await import('playwright-core');
    if (closed) throw new Error('Bridge closed');
    const executablePath = browserExecutable();
    if (!executablePath) throw new Error('Google Chrome is not installed');
    const launched = await chromium.launch({
      executablePath, headless: true, chromiumSandbox: true, env: {},
      timeout: 15_000, handleSIGINT: false, handleSIGTERM: false, handleSIGHUP: false,
    });
    browser = launched;
    launched.once('disconnected', () => {
      if (browser !== launched) return;
      browser = undefined;
      starting = undefined;
      tabs.clear();
      activeId = 0;
      groups.clear();
    });
    try {
      if (closed) throw new Error('Bridge closed');
      const context = await launched.newContext({ acceptDownloads: false, serviceWorkers: 'block' });
      context.setDefaultTimeout(10_000);
      await context.route('**/*', route => permittedUrl(route.request().url())
        ? route.continue() : route.abort('blockedbyclient'));
      track(await context.newPage());
      return context;
    } catch (error) {
      await launched.close();
      throw error;
    }
  }

  function contextForRequest() {
    return starting ??= start().catch(error => {
      starting = undefined;
      throw error;
    });
  }

  async function attach(tab: Tab) {
    if (tab.session) return tab.session;
    const session = await tab.page.context().newCDPSession(tab.page);
    tab.session = session;
    session.on('event', ({ method, params }) => {
      if (!closed && PAGE_EVENTS.has(method) && permittedUrl(tab.page.url())) {
        notify('onCDPEvent', { tabId: tab.id, method, params });
      }
    });
    session.once('close', () => {
      if (tab.session !== session) return;
      tab.session = undefined;
      if (!closed) notify('onCDPDetach', { tabId: tab.id, reason: 'detached' });
    });
    // A snapshot can be the first operation on a tab. Subsequent page-initiated
    // navigations must still invalidate the Rust sidecar's isolated-world cache.
    try {
      await session.send('Page.enable', {}, { timeout: 10_000 });
      return session;
    } catch (error) {
      await session.detach().catch(() => {});
      throw error;
    }
  }

  async function callCdp(request: Params) {
    const { method, params } = pageCommand(request);
    const tab = tabById(request.tabId);
    const session = await attach(tab);
    if (method === 'Page.navigateToHistoryEntry') {
      const { entries } = await session.send('Page.getNavigationHistory', {}, { timeout: 10_000 });
      const entry = entries.find(item => item.id === params.entryId);
      if (!entry || !permittedUrl(entry.url)) throw new Error('History entry not allowed');
      return { result: await session.send(method, { entryId: entry.id }, { timeout: 12_000 }) };
    }
    const result: unknown = await session.send(method, params, { timeout: 12_000 });
    if (method === 'Page.navigate' && object(result) && result.errorText) throw new Error('Navigation failed');
    return { result };
  }

  async function createTab({ url = 'about:blank', active = false }: Params) {
    if (!permittedUrl(url)) throw new Error('URL not allowed');
    const context = await contextForRequest();
    const { id, page } = track(await context.newPage());
    try {
      if (url !== 'about:blank') await page.goto(url);
      tabById(id);
      if (active === true) {
        await page.bringToFront();
        activeId = id;
      }
      return { tabId: id };
    } catch (error) {
      await page.close().catch(() => {});
      throw error;
    }
  }

  async function endTurn(leases: unknown) {
    if (!Array.isArray(leases)) throw new Error('Missing tab leases');
    let closedCount = 0;
    let ungrouped = 0;
    for (const lease of leases) {
      if (!object(lease) || lease.origin !== 'agent' || typeof lease.tabId !== 'number') continue;
      const tab = tabs.get(lease.tabId);
      if (!tab) continue;
      if (lease.mark === 'deliverable') {
        tab.groupId = undefined;
        ungrouped++;
      } else if (lease.mark === undefined) {
        await tab.page.close();
        closedCount++;
      }
    }
    return { closed: closedCount, ungrouped };
  }

  async function handle(method: string, params: Params) {
    if (closed) throw new Error('Bridge closed');
    if (!object(params)) throw new Error('Invalid parameters');
    switch (method) {
      case 'ping': return {};
      case 'hello': return {
        protocolVersion: 1, protocolMin: 1, protocolMax: 1, extensionId: 'agistack.isolated-chrome',
        capabilities: ['cdp', 'tabs', 'events'],
      };
      case 'facadeCapabilities': return { browser: [], tab: ['cdp'] };
      case 'getTabs': {
        await contextForRequest();
        const pages = [...tabs.values()].filter(tab => permittedUrl(tab.page.url()));
        return { tabs: await Promise.all(pages.map(async ({ id, page }) => ({
          tabId: id, windowId: 1, url: page.url(), title: await page.title(), active: id === activeId,
        }))) };
      }
      case 'createTab': return createTab(params);
      case 'executeCdp': return callCdp(params);
      case 'attach': await attach(tabById(params.tabId)); break;
      case 'detach': await tabById(params.tabId).session?.detach(); break;
      case 'closeTab': await tabById(params.tabId).page.close(); break;
      case 'focusTab': {
        const tab = tabById(params.tabId);
        await tab.page.bringToFront();
        activeId = tab.id;
        break;
      }
      case 'moveMouse': {
        if (typeof params.x !== 'number' || typeof params.y !== 'number') throw new Error('Invalid mouse position');
        await tabById(params.tabId).page.mouse.move(params.x, params.y);
        break;
      }
      // Headless Chrome has no tab strip. Preserve group identity and lifecycle per connection.
      case 'nameSession':
      case 'ensureTabGroup': {
        if (typeof params.key !== 'string' || !params.key) throw new Error('Missing group key');
        const groupId = groups.get(params.key) ?? nextId++;
        groups.set(params.key, groupId);
        return { groupId };
      }
      case 'assignTab':
        if (typeof params.groupId !== 'number' || ![...groups.values()].includes(params.groupId)) {
          throw new Error('Unknown tab group');
        }
        tabById(params.tabId).groupId = params.groupId;
        break;
      case 'ungroupTab': tabById(params.tabId).groupId = undefined; break;
      case 'turnEnded': return endTurn(params.leases);
      default: throw new Error('Unsupported browser bridge method');
    }
    return {};
  }

  async function shutdown() {
    closed = true;
    await starting?.catch(() => {});
    await browser?.close();
    tabs.clear();
    groups.clear();
  }

  return {
    request(method: string, params: Params): Promise<unknown> {
      const result = pending.then(() => handle(method, params));
      pending = result.then(() => {}, () => {});
      return result;
    },
    close(): Promise<void> {
      return closing ??= shutdown();
    },
  };
}
