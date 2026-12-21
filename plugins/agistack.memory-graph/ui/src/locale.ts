export const en = {
  'memory.saveCardTitle': 'Save Memory (Hybrid Vector + FTS5)',
  'memory.distilling': 'Distilling...',
  'memory.distillActiveSession': 'Distill Active Session',
  'memory.titlePlaceholder': 'Title',
  'memory.contentPlaceholder': 'Memory content...',
  'memory.tagsPlaceholder': 'Tags (comma-separated)',
  'memory.save': 'Save',
  'memory.searchPlaceholder': 'Full-text search memories...',
  'memory.search': 'Search',
  'memory.memoriesTitle': 'Memories',
  'memory.noMemories': 'No memories recorded yet.',
  'memory.deleteAriaLabel': 'Delete memory {title}',
  'memory.graphTitle': 'Knowledge Graph',
  'memory.graphCounts': '{nodes} nodes · {edges} edges',
  'memory.noGraphEntities': 'No graph entities yet.',
  'memory.edgesLedgerTitle': 'Relation Edges Ledger',
  'memory.indexUpdateFailed': 'Memory saved. The vector index could not be updated.',
  'memory.indexSuperseded': 'A newer change superseded this index update.',
  'memory.distillIndexFailures': '{count} vector index updates failed.',
  'memory.distillSkipped': 'Distillation skipped: {rationale}',
  'memory.distillSuccess': 'Distilled {memories} memories & {edges} graph facts ({latency}ms).',
  'memory.distillAgentUnavailable':
    'Enable Agent Runtime to distill this session. Saved memories and graph data remain available.',
  'memory.distillFailed': 'Distillation failed: {error}',
  'memory.confirmDeleteTitle': 'Delete memory?',
  'memory.confirmDeleteDescription':
    'Permanently remove "{title}" from project memory? This action cannot be undone.',
  'memory.confirmDeleteAction': 'Delete Memory',
  'memory.cancel': 'Cancel',
} as const;

export const zhCN: Record<keyof typeof en, string> = {
  'memory.saveCardTitle': '保存记忆（混合向量 + FTS5）',
  'memory.distilling': '正在提炼...',
  'memory.distillActiveSession': '提炼当前会话',
  'memory.titlePlaceholder': '标题',
  'memory.contentPlaceholder': '记忆内容...',
  'memory.tagsPlaceholder': '标签（逗号分隔）',
  'memory.save': '保存',
  'memory.searchPlaceholder': '全文搜索记忆...',
  'memory.search': '搜索',
  'memory.memoriesTitle': '记忆列表',
  'memory.noMemories': '暂无已保存的记忆。',
  'memory.deleteAriaLabel': '删除记忆 {title}',
  'memory.graphTitle': '知识图谱',
  'memory.graphCounts': '{nodes} 个节点 · {edges} 条关系',
  'memory.noGraphEntities': '暂无图谱实体。',
  'memory.edgesLedgerTitle': '关系边台账',
  'memory.indexUpdateFailed': '记忆已保存，但向量索引未能更新。',
  'memory.indexSuperseded': '更新的变更已覆盖本次索引更新。',
  'memory.distillIndexFailures': '{count} 项向量索引更新失败。',
  'memory.distillSkipped': '已跳过提炼：{rationale}',
  'memory.distillSuccess': '已提炼 {memories} 条记忆和 {edges} 条图谱事实（{latency}ms）。',
  'memory.distillAgentUnavailable': '请先启用 Agent Runtime 以提炼当前会话。已保存的记忆和图谱数据仍可正常查看。',
  'memory.distillFailed': '提炼失败：{error}',
  'memory.confirmDeleteTitle': '确认删除记忆？',
  'memory.confirmDeleteDescription': '将从项目记忆中永久移除 “{title}”，此操作无法撤销。',
  'memory.confirmDeleteAction': '删除记忆',
  'memory.cancel': '取消',
};

export type MemoryGraphMessageKey = keyof typeof en;

const DICTIONARIES: Readonly<Record<string, Readonly<Record<string, string>>>> = {
  en,
  'zh-CN': zhCN,
};

export function lookupMemoryGraphMessage(
  locale: string,
  key: MemoryGraphMessageKey,
  params?: Record<string, string | number>,
): string {
  const template = DICTIONARIES[locale]?.[key] ?? en[key] ?? key;
  if (!params) return template;
  return template.replace(/\{(\w+)\}/g, (match, token) =>
    Object.hasOwn(params, token) ? String(params[token]) : match,
  );
}
