export const en = {
  'plan.decisionUnconfirmed': 'Could not confirm the decision. Check the current plan before retrying.',
  'plan.pending': 'Waiting to send to the agent',
  'plan.dispatched': 'Sent to the agent',
  'plan.unknown': 'Delivery is unconfirmed. Check the status before proceeding.',
  'plan.failed': 'Could not deliver to the agent',
  'plan.retry': 'Retry delivery',
  'plan.verify': 'Check status',
  'plan.checkFailed': 'Could not confirm the latest delivery status.',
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
  'plan.decisionUnconfirmed': '未能确认审批结果，请检查当前计划后重试。',
  'plan.pending': '等待派发给智能体',
  'plan.dispatched': '已派发给智能体',
  'plan.unknown': '派发结果未知，请先核对状态。',
  'plan.failed': '派发失败',
  'plan.retry': '重新派发',
  'plan.verify': '核对状态',
  'plan.checkFailed': '未能确认最新派发状态。',
  'rightbar.description.plan': '审批计划和跟踪待办',
  'rightbar.tab.plan': '计划',
  'rightbar.plan.sessionRequired': '打开会话后即可开始规划。',
  'rightbar.plan.waiting': '已启用规划模式。在对话中描述任务，生成的计划会显示在这里，供你审批。',
  'rightbar.plan.draft': '草稿',
  'rightbar.plan.approved': '已批准',
  'rightbar.plan.rejected': '已退回',
  'rightbar.plan.revisionNote': '请完善这份计划。',
};

export type PlanMessageKey = keyof typeof en;

const DICTIONARIES: Readonly<Record<string, Readonly<Record<string, string>>>> = {
  en,
  'zh-CN': zhCN,
};

export function lookupPlanMessage(locale: string, key: PlanMessageKey): string {
  return DICTIONARIES[locale]?.[key] ?? en[key] ?? key;
}
