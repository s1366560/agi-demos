export const en = {
  'orchestration.tab.schedules': 'Schedules',
  'orchestration.tab.jobs': 'Background Jobs',
  'orchestration.tab.goals': 'Session Goal',
  'orchestration.newSchedule': 'New Civil-Time Schedule',
  'orchestration.summary': '{total} registered · {active} active',
  'orchestration.titlePlaceholder': 'Schedule title (e.g. Nightly Cargo Benchmark)',
  'orchestration.timezonePlaceholder': 'Time zone (e.g. UTC)',
  'orchestration.create': 'Create',
  'orchestration.cancel': 'Cancel',
  'orchestration.active': 'active',
  'orchestration.paused': 'paused',
  'orchestration.kindLabel': 'kind',
  'orchestration.nextFireLabel': 'next fire',
  'orchestration.emptySchedules': 'No active schedules registered.',
  'orchestration.kind.after': 'After (delay seconds)',
  'orchestration.kind.at': 'At (ISO timestamp)',
  'orchestration.kind.every': 'Every (seconds)',
  'orchestration.kind.daily': 'Daily (HH:MM)',
  'orchestration.kind.weekly': 'Weekly (days@HH:MM)',
  'orchestration.kind.cron': 'Cron (5-field)',
  'orchestration.kind.rrule': 'RRule (FREQ@HH:MM)',
  'orchestration.jobsTitle': 'Background Jobs',
  'orchestration.jobsEmpty': 'No background jobs recorded for this session.',
  'orchestration.jobsRefresh': 'Refresh jobs',
  'orchestration.goalsTitle': 'Active Session Goal',
  'orchestration.goalsEmpty': 'No goal has been set for the active session.',
  'orchestration.goalsNoSession': 'Select a session to inspect its goal and jobs.',
  'orchestration.goalsRefresh': 'Refresh goal',
  'orchestration.loading': 'Loading...',
} as const;

export type OrchestrationI18nKey = keyof typeof en;

export const zhCN: Record<OrchestrationI18nKey, string> = {
  'orchestration.tab.schedules': '定时计划',
  'orchestration.tab.jobs': '后台任务',
  'orchestration.tab.goals': '会话目标',
  'orchestration.newSchedule': '新建本地时区定时计划',
  'orchestration.summary': '已注册 {total} 项 · 运行中 {active} 项',
  'orchestration.titlePlaceholder': '计划标题（如：每日回归测试）',
  'orchestration.timezonePlaceholder': '时区（如：UTC）',
  'orchestration.create': '创建',
  'orchestration.cancel': '取消',
  'orchestration.active': '运行中',
  'orchestration.paused': '已暂停',
  'orchestration.kindLabel': '类型',
  'orchestration.nextFireLabel': '下次触发',
  'orchestration.emptySchedules': '暂无已注册的定时计划。',
  'orchestration.kind.after': '延时触发（秒）',
  'orchestration.kind.at': '指定时刻（ISO 时间）',
  'orchestration.kind.every': '固定间隔（秒）',
  'orchestration.kind.daily': '每日（HH:MM）',
  'orchestration.kind.weekly': '每周（周几@HH:MM）',
  'orchestration.kind.cron': 'Cron 表达式（5 段）',
  'orchestration.kind.rrule': 'RRule 重复规则（频率@HH:MM）',
  'orchestration.jobsTitle': '后台任务',
  'orchestration.jobsEmpty': '当前会话暂无后台任务记录。',
  'orchestration.jobsRefresh': '刷新任务',
  'orchestration.goalsTitle': '当前会话目标',
  'orchestration.goalsEmpty': '当前会话尚未设置目标。',
  'orchestration.goalsNoSession': '请先选择会话以查看目标与后台任务。',
  'orchestration.goalsRefresh': '刷新目标',
  'orchestration.loading': '加载中...',
};

const DICTIONARIES: Readonly<Record<string, Readonly<Record<OrchestrationI18nKey, string>>>> = {
  en,
  'zh-CN': zhCN,
};

export function translateOrchestration(
  key: OrchestrationI18nKey,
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
