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
};
