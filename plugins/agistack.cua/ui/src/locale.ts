export const en = {
  'cua.title': 'Computer Use',
  'cua.subtitle':
    'Observe and operate desktop applications via cua_run_code with per-app consent and least-disruptive background input by default.',
  'cua.refresh': 'Refresh',
  'cua.retry': 'Retry',
  'cua.status.granted': 'Allowed',
  'cua.status.denied': 'Denied',
  'cua.status.not_determined': 'Not determined',
  'cua.status.unknown': 'Unknown',
  'cua.systemInputBlocked': 'System mouse and keyboard input blocked',
  'cua.systemInputAllowed': 'System mouse and keyboard input requests allowed',
  'cua.systemPermissions': 'System permissions',
  'cua.unsupportedDesktopHint': 'Open Computer Use in the desktop application.',
  'cua.perm.accessibility': 'Accessibility',
  'cua.perm.screen_recording': 'Screen Recording',
  'cua.requestPermission': 'Request permission',
  'cua.openSettings': 'Open settings',
  'cua.windowsGuidance':
    'Windows uses UI Automation and window capture. Keep the desktop unlocked and run target applications at standard privilege.',
  'cua.windowsDesktopLocked': 'Desktop locked: ',
  'cua.windowsCaptureAvailable': 'Window capture available: ',
  'cua.windowsElevated': 'Elevated session: ',
  'cua.genericStatus': 'Active provider: {provider}, helper status: {helper}',
  'cua.providerNone': 'none',
  'cua.helperConnected': 'connected',
  'cua.helperUnavailable': 'unavailable',
  'cua.preferences': 'Preferences',
  'cua.allowSystemInputTitle': 'Allow requests to use the system mouse and keyboard',
  'cua.allowSystemInputDesc':
    'Off by default. This policy lets the model request system input.',
  'cua.helperUnsupportedInput':
    'This helper does not support system input. A saved policy cannot enable it.',
  'cua.savedApplications': 'Saved application permissions',
  'cua.persistenceDesktopOnly': 'Saved permissions are only available in the desktop app.',
  'cua.savedEmpty':
    'No saved Always-allow or Always-deny application decisions yet. Session-only grants are omitted.',
  'cua.alwaysAllow': 'Always allow',
  'cua.alwaysDeny': 'Always deny',
  'cua.askAgain': 'Ask again',
  'cua.decisionHint':
    'Copy the exact ID from cua.listApps(). Your decision applies to all sessions on this desktop until changed or removed. Allowing an app lets the model read and control it.',
  'cua.bundleIdLabel': 'Bundle ID',
  'cua.live.title': 'Computer Use Live',
  'cua.live.stopTakeOver': 'Stop / Take Over',
  'cua.live.stopping': 'Stopping...',
  'cua.live.connected': 'Connected',
  'cua.live.disconnected': 'Disconnected',
  'cua.live.resetDone': 'Desktop input released and retained session handles reset.',
  'cua.live.resetFailed': 'Could not reset desktop control state.',
  'cua.live.providerLabel': 'Provider',
  'cua.live.platformLabel': 'Platform',
  'cua.live.inputPolicyLabel': 'System Input',
  'cua.live.inputBlocked': 'Blocked',
  'cua.live.inputAllowed': 'Allowed',
  'cua.live.activeSessionsLabel': 'Active Sessions',
  'cua.live.noPreview':
    'Desktop preview appears here during Computer Use turns. Use Stop / Take Over at any time to release held mouse or keyboard inputs immediately.',
} as const;

export type CuaI18nKey = keyof typeof en;

export const zhCN: Record<CuaI18nKey, string> = {
  'cua.title': '电脑操作 (Computer Use)',
  'cua.subtitle':
    '使用面向对象的 cua_run_code 沙箱安全观察并操作桌面应用；默认仅允许后台低干扰交互。',
  'cua.refresh': '刷新',
  'cua.retry': '重试',
  'cua.status.granted': '已允许',
  'cua.status.denied': '已拒绝',
  'cua.status.not_determined': '未授权',
  'cua.status.unknown': '未知',
  'cua.systemInputBlocked': '已禁止使用系统键鼠输入',
  'cua.systemInputAllowed': '已允许请求使用系统键鼠输入',
  'cua.systemPermissions': '系统权限',
  'cua.unsupportedDesktopHint': '请在桌面应用中打开电脑操作。',
  'cua.perm.accessibility': '辅助功能 (Accessibility)',
  'cua.perm.screen_recording': '屏幕录制 (Screen Recording)',
  'cua.requestPermission': '请求权限',
  'cua.openSettings': '打开系统设置',
  'cua.windowsGuidance':
    'Windows 使用 UI Automation 与窗口捕获。请保持桌面处于解锁状态，并以标准用户权限运行目标应用。',
  'cua.windowsDesktopLocked': '桌面锁定：',
  'cua.windowsCaptureAvailable': '窗口捕获可用：',
  'cua.windowsElevated': '管理员权限提升：',
  'cua.genericStatus': '当前提供程序：{provider}，辅助进程状态：{helper}',
  'cua.providerNone': '未注册',
  'cua.helperConnected': '已连接',
  'cua.helperUnavailable': '未连接',
  'cua.preferences': '偏好设置',
  'cua.allowSystemInputTitle': '允许请求使用系统鼠标和键盘',
  'cua.allowSystemInputDesc': '默认关闭。开启后，模型可请求使用系统键鼠输入。',
  'cua.helperUnsupportedInput':
    '当前助手不支持系统键鼠输入。即使已保存允许策略，系统键鼠也不可用。',
  'cua.savedApplications': '已保存的应用权限',
  'cua.persistenceDesktopOnly': '只能在桌面应用中保存授权。',
  'cua.savedEmpty':
    '暂无已保存的「始终允许」或「始终拒绝」应用记录。仅限当前会话的授权不会显示在此处。',
  'cua.alwaysAllow': '始终允许',
  'cua.alwaysDeny': '始终拒绝',
  'cua.askAgain': '重新询问',
  'cua.decisionHint':
    '从 cua.listApps() 复制完整的应用 ID。此决定适用于本机所有会话，直到你将其移除或更改。允许后，模型可读取并操作该应用。',
  'cua.bundleIdLabel': '应用 ID',
  'cua.live.title': '桌面操控实时画面',
  'cua.live.stopTakeOver': '停止 / 立即接管',
  'cua.live.stopping': '正在释放...',
  'cua.live.connected': '已连接',
  'cua.live.disconnected': '未连接',
  'cua.live.resetDone': '已立即释放键鼠输入并重置桌面会话句柄。',
  'cua.live.resetFailed': '无法重置桌面控制状态。',
  'cua.live.providerLabel': '提供程序',
  'cua.live.platformLabel': '平台',
  'cua.live.inputPolicyLabel': '系统键鼠输入',
  'cua.live.inputBlocked': '已阻止',
  'cua.live.inputAllowed': '已允许',
  'cua.live.activeSessionsLabel': '活跃会话数',
  'cua.live.noPreview':
    '在电脑操作轮次执行期间，桌面实时预览将显示在此处。随时可点击「停止 / 立即接管」释放所有按键和鼠标占用。',
};

const DICTIONARIES: Readonly<Record<string, Readonly<Record<CuaI18nKey, string>>>> = {
  en,
  'zh-CN': zhCN,
};

export function translateCua(
  key: CuaI18nKey,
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
