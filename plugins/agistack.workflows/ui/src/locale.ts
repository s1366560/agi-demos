export const en = {
  'workflows.title': 'Declarative Workflows (.agents/workflows/*.yaml)',
  'workflows.idLabel': 'Workflow id',
  'workflows.idPlaceholder': 'Workflow ID (e.g. code-review)',
  'workflows.nameLabel': 'Workflow name',
  'workflows.namePlaceholder': 'Display name',
  'workflows.promptLabel': 'Workflow prompt',
  'workflows.promptPlaceholder': 'Primary agent step prompt',
  'workflows.addGate': 'Add HITL Approval Gate',
  'workflows.register': 'Register Workflow',
  'workflows.runIdLabel': 'Workflow run ID',
  'workflows.runIdPlaceholder': 'Run ID',
  'workflows.loading': 'Loading...',
  'workflows.loadRun': 'Load run',
  'workflows.loadHistory': 'Load history',
  'workflows.inputLabel': 'Workflow input (JSON)',
  'workflows.inputPlaceholder': 'Optional, e.g. {"code":"A"}',
  'workflows.inputInvalid': 'Enter a JSON object for the workflow input.',
  'workflows.empty':
    'No declarative workflows registered yet. Add YAML definitions under `.agents/workflows/` or register one above.',
  'workflows.stepsCount': '{count} steps',
  'workflows.running': 'Running...',
  'workflows.run': 'Run',
  'workflows.lastRun': 'Last run: {runId} ({workflowId})',
  'workflows.resume': 'Resume',
  'workflows.cancelRun': 'Cancel run',
  'workflows.cancelling': 'Cancelling...',
  'workflows.interruptedHint':
    'The run stopped before the last step was confirmed. Check its effects before starting another run.',
  'workflows.approve': 'Approve',
  'workflows.reject': 'Reject',
  'workflows.invalidGate': 'Invalid gate',
  'workflows.recentRuns': 'Recent runs ({count})',
  'workflows.review': 'Review',
  'workflows.runUnavailable': 'Workflow run unavailable.',
  'workflows.loadRunFailed': 'Could not load this run in the selected session.',
  'workflows.resumeUnconfirmed': 'Resume was not confirmed. Load the run to check its status.',
  'workflows.decisionUnconfirmed': 'The decision was not confirmed. Load the run to check its status.',
  'workflows.cancelFailed': 'Could not cancel this workflow run.',
} as const;

export type WorkflowsI18nKey = keyof typeof en;

export const zhCN: Record<WorkflowsI18nKey, string> = {
  'workflows.title': '声明式工作流（.agents/workflows/*.yaml）',
  'workflows.idLabel': '工作流 ID',
  'workflows.idPlaceholder': '工作流 ID（如：code-review）',
  'workflows.nameLabel': '工作流名称',
  'workflows.namePlaceholder': '显示名称',
  'workflows.promptLabel': '工作流提示词',
  'workflows.promptPlaceholder': '主智能体步骤提示词',
  'workflows.addGate': '添加人工审批关口',
  'workflows.register': '注册工作流',
  'workflows.runIdLabel': '运行 ID',
  'workflows.runIdPlaceholder': '运行 ID',
  'workflows.loading': '加载中...',
  'workflows.loadRun': '加载运行',
  'workflows.loadHistory': '加载运行历史',
  'workflows.inputLabel': '工作流输入（JSON）',
  'workflows.inputPlaceholder': '可选，例如 {"code":"A"}',
  'workflows.inputInvalid': '请输入有效的 JSON 对象作为工作流输入。',
  'workflows.empty':
    '尚未注册声明式工作流。请在 `.agents/workflows/` 下添加 YAML 定义或在上方注册。',
  'workflows.stepsCount': '{count} 步',
  'workflows.running': '运行中...',
  'workflows.run': '运行',
  'workflows.lastRun': '最近运行：{runId}（{workflowId}）',
  'workflows.resume': '恢复执行',
  'workflows.cancelRun': '取消运行',
  'workflows.cancelling': '正在取消...',
  'workflows.interruptedHint':
    '运行在确认最后一步之前中断。请先核查其影响再启动新运行。',
  'workflows.approve': '批准',
  'workflows.reject': '拒绝',
  'workflows.invalidGate': '无效审批关口',
  'workflows.recentRuns': '近期运行（{count}）',
  'workflows.review': '查看',
  'workflows.runUnavailable': '工作流运行不可用。',
  'workflows.loadRunFailed': '无法在当前会话加载该运行记录。',
  'workflows.resumeUnconfirmed': '未能确认恢复操作，请重新加载该运行查看状态。',
  'workflows.decisionUnconfirmed': '未能确认审批决定，请重新加载该运行查看状态。',
  'workflows.cancelFailed': '无法取消该工作流运行。',
};

const DICTIONARIES: Readonly<Record<string, Readonly<Record<WorkflowsI18nKey, string>>>> = {
  en,
  'zh-CN': zhCN,
};

export function translateWorkflows(
  key: WorkflowsI18nKey,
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
