export const en = {
  'plan.modeUnconfirmed': 'Mode change unconfirmed. Check the current mode before switching again.',
  'plan.checkMode': 'Check mode',
  'plan.openFileFailed': 'Could not open the file. Check that it is available in this workspace.',
  'plan.openFailed': 'Could not open the plan panel.',
  'plan.checklistProgress': 'Plan tasks completed',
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
  'plan.modeUnconfirmed': '模式切换结果尚未确认。请先核对当前模式，再进行切换。',
  'plan.checkMode': '核对模式',
  'plan.openFileFailed': '无法打开文件。请确认当前工作区中有该文件。',
  'plan.openFailed': '无法打开计划面板。',
  'plan.checklistProgress': '已完成的计划任务',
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
