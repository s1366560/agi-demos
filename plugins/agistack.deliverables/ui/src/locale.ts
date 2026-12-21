export const en = {
  'rightbar.description.changes': 'Review changes and deliverables',
  'rightbar.tab.changes': 'Changes',
  'rightbar.changes.unified': 'Unified',
  'rightbar.changes.split': 'Split',
  'rightbar.changes.revert': 'Revert',
  'rightbar.changes.workspaceRequired': 'Enable a workspace plugin to review file changes.',
  'rightbar.changes.failed': 'Could not read changes. Check your workspace and Git repository.',
  'rightbar.changes.retry': 'Retry',
  'rightbar.changes.clean':
    'Working tree is clean. File edits from the agent will appear here for review.',
  'rightbar.changes.deliverables': 'Deliverables ({count})',
  'deliverables.title': 'Workspace Git Changes',
  'deliverables.filesCount': '{count} files',
  'deliverables.refresh': 'Refresh',
  'deliverables.loading': 'Loading...',
  'deliverables.cleanFull':
    'Working tree is clean. Edits made by the agent will appear here for line-by-line review or single-file revert.',
  'deliverables.modifiedFiles': 'Modified Files',
  'deliverables.revert': 'Revert',
  'deliverables.copyPath': 'Copy Path',
  'deliverables.noDiff': '(no textual diff)',
  'deliverables.sectionTitle': 'Session Deliverables',
  'deliverables.empty':
    'No deliverables published in this session yet. Agents publish reports, code artifacts, or file references via `present_deliverable`.',
  'deliverables.reverted': 'Reverted "{path}" to HEAD.',
  'deliverables.noRevertNeeded': 'No revert needed for "{path}".',
  'deliverables.revertFailed': 'Revert failed: {error}',
  'deliverables.copiedPath': 'Copied path "{path}".',
  'deliverables.diffViewMode': 'Diff view mode',
  'deliverables.confirmRevertTitle': 'Revert file changes?',
  'deliverables.confirmRevertDescription':
    'Discard uncommitted edits in "{path}" and restore the file to HEAD? This action cannot be undone.',
  'deliverables.confirmRevertAction': 'Revert File',
  'deliverables.cancel': 'Cancel',
} as const;

export const zhCN: Record<keyof typeof en, string> = {
  'rightbar.description.changes': '审阅代码变更与交付物',
  'rightbar.tab.changes': '变更',
  'rightbar.changes.unified': '合并视图',
  'rightbar.changes.split': '分栏对比',
  'rightbar.changes.revert': '还原',
  'rightbar.changes.workspaceRequired': '启用工作区插件后即可查看文件变更。',
  'rightbar.changes.failed': '无法读取文件变更，请检查工作区和 Git 仓库。',
  'rightbar.changes.retry': '重试',
  'rightbar.changes.clean': '工作区很干净，智能体产生的文件变更会在此处呈现以便逐行评审。',
  'rightbar.changes.deliverables': '交付物 ({count})',
  'deliverables.title': '工作区 Git 变更',
  'deliverables.filesCount': '{count} 个文件',
  'deliverables.refresh': '刷新',
  'deliverables.loading': '加载中...',
  'deliverables.cleanFull': '工作区很干净。智能体产生的文件修改会显示在这里，供逐行审阅或单文件还原。',
  'deliverables.modifiedFiles': '已修改文件',
  'deliverables.revert': '还原',
  'deliverables.copyPath': '复制路径',
  'deliverables.noDiff': '（无文本差异）',
  'deliverables.sectionTitle': '会话交付物',
  'deliverables.empty': '当前会话尚未发布交付物。智能体会通过 `present_deliverable` 发布报告、代码产物或文件引用。',
  'deliverables.reverted': '已将 “{path}” 还原到 HEAD。',
  'deliverables.noRevertNeeded': '“{path}” 无需还原。',
  'deliverables.revertFailed': '还原失败：{error}',
  'deliverables.copiedPath': '已复制路径 “{path}”。',
  'deliverables.diffViewMode': '差异视图模式',
  'deliverables.confirmRevertTitle': '确认还原文件变更？',
  'deliverables.confirmRevertDescription': '将丢弃 “{path}” 中未提交的修改并恢复到 HEAD，此操作无法撤销。',
  'deliverables.confirmRevertAction': '还原文件',
  'deliverables.cancel': '取消',
};

export type DeliverablesMessageKey = keyof typeof en;

const DICTIONARIES: Readonly<Record<string, Readonly<Record<string, string>>>> = {
  en,
  'zh-CN': zhCN,
};

export function lookupDeliverablesMessage(
  locale: string,
  key: DeliverablesMessageKey,
  params?: Record<string, string | number>,
): string {
  const template = DICTIONARIES[locale]?.[key] ?? en[key] ?? key;
  if (!params) return template;
  return template.replace(/\{(\w+)\}/g, (match, token) =>
    Object.hasOwn(params, token) ? String(params[token]) : match,
  );
}
