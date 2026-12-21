export const en = {
  'skills.rulesTitle': 'Project Rules (AGENTS.md / .agistack/rules)',
  'skills.rulesActiveCount': '{count} active',
  'skills.rescanTooltip': 'Hot-reload SKILL.md, workflows, and AGENTS.md project rules without restart',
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
} as const;

export const zhCN: Record<keyof typeof en, string> = {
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
};

export type SkillsMessageKey = keyof typeof en;

const DICTIONARIES: Readonly<Record<string, Readonly<Record<string, string>>>> = {
  en,
  'zh-CN': zhCN,
};

export function lookupSkillsMessage(
  locale: string,
  key: SkillsMessageKey,
  params?: Record<string, string | number>,
): string {
  const template = DICTIONARIES[locale]?.[key] ?? en[key] ?? key;
  if (!params) return template;
  return template.replace(/\{(\w+)\}/g, (match, token) =>
    Object.hasOwn(params, token) ? String(params[token]) : match,
  );
}
