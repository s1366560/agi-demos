export const en = {
  'rightbar.description.plan': 'Review the plan and track tasks',
  'rightbar.tab.plan': 'Plan',
  'rightbar.plan.sessionRequired': 'Open a chat to start planning.',
  'rightbar.plan.waiting': 'Plan mode is on. Describe your task in chat to get a plan for review.',
  'rightbar.plan.draft': 'Draft',
  'rightbar.plan.approved': 'Approved',
  'rightbar.plan.rejected': 'Revision requested',
  'rightbar.plan.revisionNote': 'Please refine this plan.',
} as const;

export const zhCN: Record<keyof typeof en, string> = {
  'rightbar.description.plan': '审批计划和跟踪待办',
  'rightbar.tab.plan': '计划',
  'rightbar.plan.sessionRequired': '打开会话后即可开始规划。',
  'rightbar.plan.waiting': '已启用规划模式。在对话中描述任务，生成的计划会显示在这里，供你审批。',
  'rightbar.plan.draft': '草稿',
  'rightbar.plan.approved': '已批准',
  'rightbar.plan.rejected': '已退回',
  'rightbar.plan.revisionNote': '请完善这份计划。',
};
