export const en = {
  'team.empty':
    'No Team DAG tasks in this session yet. Spawn subagents or call team task tools to coordinate parallel work.',
  'team.tasksCount': '{count} tasks',
  'team.activeCount': '{count} active',
  'team.blockedCount': '{count} blocked',
  'team.completedCount': '{count} completed',
  'team.filterAria': 'Filter DAG tasks',
  'team.filter.all': 'All',
  'team.filter.scoped': 'Write Scopes',
  'team.filter.blocked': 'Blocked',
  'team.col.pending': 'Pending',
  'team.col.in_progress': 'In Progress',
  'team.col.blocked': 'Blocked',
  'team.col.completed': 'Completed',
  'team.none': 'None',
  'team.done': 'done',
  'team.blockedBy': 'blocked by: {deps}',
  'team.scopes': 'scopes: {scopes}',
  'team.inspect': 'Inspect details',
  'team.detailTitle': 'Subagent Task Detail',
  'team.closeDetail': 'Close',
  'team.lineage': 'Dependency Lineage',
  'team.upstream': 'Upstream blockers',
  'team.downstream': 'Downstream dependents',
  'team.noDependencies': 'None',
  'team.owner': 'Assigned subagent',
  'team.unassigned': 'Unassigned',
  'team.status': 'Status',
  'team.revision': 'Revision',
  'team.cancelTask': 'Cancel subagent',
  'team.retryTask': 'Retry task',
  'team.actionNotice': 'Action "{action}" requested for task #{id}.',
} as const;

export type TeamI18nKey = keyof typeof en;

export const zhCN: Record<TeamI18nKey, string> = {
  'team.empty':
    '当前会话暂无团队 DAG 任务。请派发子智能体或调用团队任务工具协同并行工作。',
  'team.tasksCount': '{count} 个任务',
  'team.activeCount': '{count} 进行中',
  'team.blockedCount': '{count} 已阻塞',
  'team.completedCount': '{count} 已完成',
  'team.filterAria': '筛选 DAG 任务',
  'team.filter.all': '全部',
  'team.filter.scoped': '写入范围',
  'team.filter.blocked': '已阻塞',
  'team.col.pending': '待处理',
  'team.col.in_progress': '进行中',
  'team.col.blocked': '已阻塞',
  'team.col.completed': '已完成',
  'team.none': '无',
  'team.done': '已完成',
  'team.blockedBy': '阻塞依赖：{deps}',
  'team.scopes': '写入范围：{scopes}',
  'team.inspect': '查看详情',
  'team.detailTitle': '子智能体任务详情',
  'team.closeDetail': '关闭',
  'team.lineage': '依赖谱系',
  'team.upstream': '上游阻塞项',
  'team.downstream': '下游依赖项',
  'team.noDependencies': '无',
  'team.owner': '所属子智能体',
  'team.unassigned': '未分配',
  'team.status': '状态',
  'team.revision': '修订版本',
  'team.cancelTask': '取消子智能体',
  'team.retryTask': '重试任务',
  'team.actionNotice': '已为任务 #{id} 提交「{action}」请求。',
};

const DICTIONARIES: Readonly<Record<string, Readonly<Record<TeamI18nKey, string>>>> = {
  en,
  'zh-CN': zhCN,
};

export function translateTeam(
  key: TeamI18nKey,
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
