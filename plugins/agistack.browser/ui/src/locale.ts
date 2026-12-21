export const en = {
  'browser.live.title': 'Browser Live',
  'browser.live.refresh': 'Refresh',
  'browser.live.connected': 'Connected',
  'browser.live.disconnected': 'Disconnected',
  'browser.live.takenOver': 'Human Takeover Active',
  'browser.live.stopTakeOver': 'Stop / Take Over',
  'browser.live.resumeAutomation': 'Resume Automation',
  'browser.live.takeoverNotice':
    'Automation paused. You now have manual control of the browser window.',
  'browser.live.resumedNotice': 'Browser bridge status refreshed.',
  'browser.live.bridgeUrl': 'Bridge URL',
  'browser.live.sidecarStatus': 'MCP Sidecar',
  'browser.live.sessionLabel': 'Session',
  'browser.live.noSession': 'No active session',
  'browser.live.previewAlt': 'Live browser viewport preview',
  'browser.live.noPreview':
    'Waiting for Browser Bridge frame. Connect Chrome via the Browser Bridge extension to inspect live navigation here.',
  'browser.live.statusUnavailable': 'Could not read browser bridge status.',
} as const;

export type BrowserI18nKey = keyof typeof en;

export const zhCN: Record<BrowserI18nKey, string> = {
  'browser.live.title': '浏览器实时画面',
  'browser.live.refresh': '刷新',
  'browser.live.connected': '已连接',
  'browser.live.disconnected': '未连接',
  'browser.live.takenOver': '人工接管中',
  'browser.live.stopTakeOver': '停止 / 立即接管',
  'browser.live.resumeAutomation': '恢复自动控制',
  'browser.live.takeoverNotice': '已暂停自动操作，您现在可以直接手动控制浏览器窗口。',
  'browser.live.resumedNotice': '已刷新浏览器桥接状态。',
  'browser.live.bridgeUrl': '桥接地址',
  'browser.live.sidecarStatus': 'MCP 侧车',
  'browser.live.sessionLabel': '当前会话',
  'browser.live.noSession': '无活跃会话',
  'browser.live.previewAlt': '浏览器实时画面预览',
  'browser.live.noPreview':
    '等待浏览器桥接画面。请通过 Browser Bridge 扩展连接 Chrome 以在此实时预览和接管。',
  'browser.live.statusUnavailable': '无法读取浏览器桥接状态。',
};

const DICTIONARIES: Readonly<Record<string, Readonly<Record<BrowserI18nKey, string>>>> = {
  en,
  'zh-CN': zhCN,
};

export function translateBrowser(
  key: BrowserI18nKey,
  locale: string,
  hostT?: (k: string, params?: Record<string, string | number>) => string,
  params?: Record<string, string | number>,
): string {
  const fromHost = hostT?.(key, params);
  if (fromHost && fromHost !== key) return fromHost;
  const dict = DICTIONARIES[locale] ?? en;
  let value = dict[key] ?? en[key] ?? key;
  if (params) {
    for (const [k, v] of Object.entries(params)) {
      value = value.replace(new RegExp(`\\{${k}\\}`, 'g'), String(v));
    }
  }
  return value;
}
