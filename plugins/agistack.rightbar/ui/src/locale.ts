export const en = {
  sidebar: 'Workspace tools', bottom: 'Bottom panel', start: 'Start', cardTitle: 'Open a tool',
  settings: 'Customize start page', rows: 'Rows', hide: 'Hide', show: 'Show', up: 'Move up',
  down: 'Move down', reset: 'Reset to defaults', done: 'Done', more: 'More', less: 'Less',
  empty: 'No tools are available for this panel.', hidden: 'All tools are hidden.',
  newTab: 'New tab', split: 'Split panel', unsplit: 'Merge panes', full: 'Full screen',
  restore: 'Restore', pin: 'Keep on top', unpin: 'Unpin', maximize: 'Maximize',
  collapse: 'Collapse panel', toggleBottom: 'Toggle bottom panel', close: 'Close tab',
  closeOthers: 'Close other tabs', recent: 'Recently closed', reopen: 'Reopen closed tab',
  side: 'Show in second pane', resize: 'Resize panel', ratio: 'Adjust split',
  float: 'Float in window', rightDock: 'Move to right sidebar', bottomDock: 'Move to bottom panel',
  unavailable: 'This tool is unavailable.', missing: 'Enable its plugin to resume this tab.',
  options: 'Tab actions', resizeWindow: 'Resize window', workspace: 'Workspace',
  bottomWorkspace: 'Bottom panel', moveLeft: 'Move left', moveRight: 'Move right',
  emptyHistory: 'No recently closed tabs', window: 'Floating window',
} as const;

export type Copy = Record<keyof typeof en, string>;
export const zhCN: Copy = {
  sidebar: '工作区工具', bottom: '底部面板', start: '开始', cardTitle: '打开工具',
  settings: '自定义开始页', rows: '显示行数', hide: '隐藏', show: '显示', up: '上移',
  down: '下移', reset: '恢复默认', done: '完成', more: '更多', less: '收起',
  empty: '此面板暂无可用工具。', hidden: '所有工具均已隐藏。',
  newTab: '新建标签页', split: '分栏显示', unsplit: '合并分栏', full: '全屏',
  restore: '还原', pin: '置顶', unpin: '取消置顶', maximize: '最大化',
  collapse: '收起面板', toggleBottom: '切换底部面板', close: '关闭标签页',
  closeOthers: '关闭其他标签页', recent: '最近关闭', reopen: '重新打开已关闭的标签页',
  side: '在第二栏显示', resize: '调整面板大小', ratio: '调整分栏比例',
  float: '移至浮窗', rightDock: '移至右侧栏', bottomDock: '移至底部面板',
  unavailable: '此工具暂不可用。', missing: '启用对应插件后可恢复此标签页。',
  options: '标签页操作', resizeWindow: '调整浮窗大小', workspace: '工作区',
  bottomWorkspace: '底部面板', moveLeft: '左移', moveRight: '右移',
  emptyHistory: '暂无最近关闭的标签页', window: '浮窗',
};
