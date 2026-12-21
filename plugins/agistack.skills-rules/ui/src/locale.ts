export const en = {
  rulesTitle: 'Project Rules (AGENTS.md / .agistack/rules)',
  activeCount: '{count} active',
  rescanWorkspace: 'Rescan Workspace',
  scanning: 'Scanning...',
  rescanTooltip: 'Hot-reload SKILL.md, workflows, and AGENTS.md project rules without restart',
  rulesEmpty:
    'No workspace rule files detected. Add `AGENTS.md` or `.agistack/rules/*.md` for automatic KV-cached system guidance.',
  ruleSize: '{name} ({bytes} B)',
  skillsTitle: 'Progressive Skills (SKILL.md)',
  enabledSummary: '{enabled} enabled / {total}',
  skillsEmpty:
    'Place skill folders under `.agents/skills/<name>/SKILL.md` or `~/.agistack/skills/<name>/SKILL.md` to expose progressive on-demand instructions.',
  searchPlaceholder: 'Search skills by name or description...',
  filterAll: 'All',
  filterWorkspace: 'Workspace',
  filterUser: 'User',
  filterUserOnly: 'User only',
  newSkill: 'New skill',
  createSkillTitle: 'Create workspace skill',
  skillNamePlaceholder: 'kebab-case-name (e.g. rust-perf)',
  skillContentLabel: 'SKILL.md content',
  saveSkill: 'Save skill',
  saving: 'Saving...',
  cancel: 'Cancel',
  editSkill: 'Edit SKILL.md',
  inspectSkill: 'Inspect',
  closeDrawer: 'Close',
  enabled: 'Enabled',
  disabled: 'Disabled',
  enableSkillAria: 'Enable skill {name}',
  resourcesCount: '{count} resources',
  userOnlyBadge: 'User only',
  modelOnlyBadge: 'Model only',
  sourceLabel: 'Source',
  resourceBaseLabel: 'Resource base',
  allowedToolsLabel: 'Allowed tools',
  bundledResourcesLabel: 'Bundled resources',
  noResources: 'No bundled resource files.',
  loadingDetail: 'Loading skill details...',
  loadDetailFailed: 'Failed to load skill details: {err}',
  rescanDone: 'Workspace rescanned: {skills} skills, {workflows} workflows, {rules} project rules.',
  rescanFailed: 'Workspace rescan failed: {err}',
  toggleDone: 'Skill "{name}" {state}.',
  toggleFailed: 'Skill toggle failed: {err}',
  saveDone: 'Skill "{name}" saved.',
  saveFailed: 'Failed to save skill: {err}',
  noSearchMatches: 'No skills match the current filter.',
  'skills.rulesTitle': 'Project Rules (AGENTS.md / .agistack/rules)',
  'skills.rulesActiveCount': '{count} active',
  'skills.rescanTooltip':
    'Hot-reload SKILL.md, workflows, and AGENTS.md project rules without restart',
  'skills.scanning': 'Scanning...',
  'skills.rescanWorkspace': 'Rescan Workspace',
  'skills.rulesEmpty':
    'No workspace rule files detected. Add `AGENTS.md` or `.agistack/rules/*.md` for automatic KV-cached system guidance.',
  'skills.ruleSize': '{name} ({bytes} B)',
  'skills.sectionTitle': 'Progressive Skills (SKILL.md)',
  'skills.empty':
    'Place skill folders under `.agents/skills/<name>/SKILL.md` or `~/.agistack/skills/<name>/SKILL.md` to expose progressive on-demand instructions.',
  'skills.enableAria': 'Enable skill {name}',
  'skills.enabled': 'Enabled',
  'skills.disabled': 'Disabled',
  'skills.resourcesCount': '{count} resources',
  'skills.rescanSuccess':
    'Workspace rescanned: {skills} skills, {workflows} workflows, {rules} project rules.',
  'skills.rescanFailed': 'Workspace rescan failed: {error}',
  'skills.toggledEnabled': 'Skill "{name}" enabled.',
  'skills.toggledDisabled': 'Skill "{name}" disabled.',
  'skills.toggleFailed': 'Skill toggle failed: {error}',
  scanIssuesTitle: 'Skill scan diagnostics',
  scanOversized: '{count} oversized (>256 KiB)',
  scanInvalidFrontmatter: '{count} invalid frontmatter',
  scanReadErrors: '{count} unreadable files',
  scanTruncated: '{count} truncated',
  viewMarkdown: 'Preview',
  viewRaw: 'Raw',
} as const;

export type SkillsMessageKey = keyof typeof en;

export const zhCN: Record<SkillsMessageKey, string> = {
  rulesTitle: '项目规则 (AGENTS.md / .agistack/rules)',
  activeCount: '{count} 项生效',
  rescanWorkspace: '重新扫描工作区',
  scanning: '扫描中...',
  rescanTooltip: '无需重启即可热重载 SKILL.md、工作流与 AGENTS.md 项目规则',
  rulesEmpty:
    '未检测到工作区规则文件。添加 AGENTS.md 或 .agistack/rules/*.md 以自动注入项目规范。',
  ruleSize: '{name} ({bytes} B)',
  skillsTitle: '渐进式技能 (SKILL.md)',
  enabledSummary: '已启用 {enabled} / 共 {total}',
  skillsEmpty:
    '在 .agents/skills/<name>/SKILL.md 或 ~/.agistack/skills/<name>/SKILL.md 中添加技能目录即可按需加载。',
  searchPlaceholder: '按名称或描述搜索技能...',
  filterAll: '全部',
  filterWorkspace: '工作区',
  filterUser: '用户目录',
  filterUserOnly: '仅手动触发',
  newSkill: '新建技能',
  createSkillTitle: '新建工作区技能',
  skillNamePlaceholder: 'kebab-case 名称（如 rust-perf）',
  skillContentLabel: 'SKILL.md 内容',
  saveSkill: '保存技能',
  saving: '保存中...',
  cancel: '取消',
  editSkill: '编辑 SKILL.md',
  inspectSkill: '详情',
  closeDrawer: '关闭',
  enabled: '已启用',
  disabled: '已禁用',
  enableSkillAria: '启用技能 {name}',
  resourcesCount: '{count} 个资源',
  userOnlyBadge: '仅手动触发',
  modelOnlyBadge: '仅模型触发',
  sourceLabel: '来源',
  resourceBaseLabel: '资源基址',
  allowedToolsLabel: '允许工具',
  bundledResourcesLabel: '附带资源文件',
  noResources: '无附带资源文件。',
  loadingDetail: '正在加载技能详情...',
  loadDetailFailed: '加载技能详情失败：{err}',
  rescanDone: '工作区重扫完成：{skills} 项技能、{workflows} 个工作流、{rules} 项规则。',
  rescanFailed: '重新扫描工作区失败：{err}',
  toggleDone: '技能「{name}」已{state}。',
  toggleFailed: '切换技能状态失败：{err}',
  saveDone: '已保存技能「{name}」。',
  saveFailed: '保存技能失败：{err}',
  noSearchMatches: '没有符合当前筛选条件的技能。',
  'skills.rulesTitle': '项目规则（AGENTS.md / .agistack/rules）',
  'skills.rulesActiveCount': '{count} 项生效',
  'skills.rescanTooltip': '无需重启，热重载 SKILL.md、工作流和 AGENTS.md 项目规则',
  'skills.scanning': '正在扫描...',
  'skills.rescanWorkspace': '重新扫描工作区',
  'skills.rulesEmpty':
    '未检测到工作区规则文件。添加 `AGENTS.md` 或 `.agistack/rules/*.md` 可自动提供 KV 缓存的系统指引。',
  'skills.ruleSize': '{name} ({bytes} B)',
  'skills.sectionTitle': '渐进式技能（SKILL.md）',
  'skills.empty':
    '将技能目录放入 `.agents/skills/<name>/SKILL.md` 或 `~/.agistack/skills/<name>/SKILL.md` 即可按需加载技能说明。',
  'skills.enableAria': '启用技能 {name}',
  'skills.enabled': '已启用',
  'skills.disabled': '已停用',
  'skills.resourcesCount': '{count} 个资源',
  'skills.rescanSuccess': '工作区已重新扫描：{skills} 个技能、{workflows} 个工作流、{rules} 条项目规则。',
  'skills.rescanFailed': '工作区重新扫描失败：{error}',
  'skills.toggledEnabled': '技能 “{name}” 已启用。',
  'skills.toggledDisabled': '技能 “{name}” 已停用。',
  'skills.toggleFailed': '切换技能状态失败：{error}',
  scanIssuesTitle: '技能扫描诊断告警',
  scanOversized: '{count} 个文件超过 256 KiB 上限',
  scanInvalidFrontmatter: '{count} 个无效 Frontmatter',
  scanReadErrors: '{count} 个读取失败',
  scanTruncated: '{count} 个内容已截断',
  viewMarkdown: 'Markdown 预览',
  viewRaw: '源码',
};

const DICTIONARIES: Readonly<Record<string, Readonly<Record<string, string>>>> = {
  en,
  'zh-CN': zhCN,
};

export function lookupSkillsMessage(
  locale: string,
  key: SkillsMessageKey,
  params?: Record<string, string | number>,
): string {
  const dict = locale.startsWith('zh') ? zhCN : (DICTIONARIES[locale] ?? en);
  const template = dict[key] ?? en[key] ?? key;
  if (!params) return template;
  return template.replace(/\{(\w+)\}/g, (match, token) =>
    Object.hasOwn(params, token) ? String(params[token]) : match,
  );
}

export function createSkillsT(locale: string) {
  const dict = locale.startsWith('zh') ? zhCN : en;
  return (key: SkillsMessageKey, params?: Record<string, string | number>): string => {
    let template: string = dict[key] ?? en[key];
    if (params) {
      for (const [k, v] of Object.entries(params)) {
        template = template.replaceAll(`{${k}}`, String(v));
      }
    }
    return template;
  };
}
