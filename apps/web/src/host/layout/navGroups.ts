import type { I18nKey } from '@/i18n/localeRuntime';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';

export const NAV_GROUPS = ['work', 'automations', 'environment', 'insights'] as const;
export type NavGroupId = (typeof NAV_GROUPS)[number];

export interface NavGroupMeta {
  readonly id: NavGroupId;
  readonly labelKey: I18nKey;
  readonly routePrefix: string;
}

export const NAV_GROUP_META: Readonly<Record<NavGroupId, NavGroupMeta>> = {
  work: { id: 'work', labelKey: 'nav.group.work', routePrefix: '/chat' },
  automations: { id: 'automations', labelKey: 'nav.group.automations', routePrefix: '/automations' },
  environment: { id: 'environment', labelKey: 'nav.group.environment', routePrefix: '/environment' },
  insights: { id: 'insights', labelKey: 'nav.group.insights', routePrefix: '/insights' },
};

const PLUGIN_DEFAULT_GROUP: Readonly<Record<string, NavGroupId>> = {
  'agistack.agent-runtime': 'work',
  'agistack.subagent-team': 'work',
  'agistack.bot': 'work',
  'agistack.orchestration': 'automations',
  'agistack.workflows': 'automations',
  'agistack.dev-workspace': 'environment',
  'agistack.mcp': 'environment',
  'agistack.skills-rules': 'environment',
  'agistack.cua': 'environment',
  'agistack.browser': 'environment',
  'agistack.cloud-edge': 'environment',
  'agistack.cloud-sandbox': 'environment',
  'agistack.tools-workspace': 'environment',
  'agistack.lsp': 'environment',
  'agistack.memory-graph': 'insights',
  'agistack.observability': 'insights',
  'agistack.deliverables': 'insights',
};

function normalizeNavGroup(raw: unknown): NavGroupId | null {
  if (typeof raw !== 'string') return null;
  const lowered = raw.trim().toLowerCase();
  if ((NAV_GROUPS as readonly string[]).includes(lowered)) {
    return lowered as NavGroupId;
  }
  return null;
}

export function resolveNavGroup(view: UiAssemblyViewDto): NavGroupId {
  const declared = normalizeNavGroup((view.view as { nav_group?: unknown }).nav_group);
  if (declared) return declared;
  return PLUGIN_DEFAULT_GROUP[view.plugin_id] ?? 'environment';
}

export interface GroupedNavSection {
  readonly id: NavGroupId;
  readonly labelKey: I18nKey;
  readonly views: readonly UiAssemblyViewDto[];
}

export function groupCanvasViews(views: readonly UiAssemblyViewDto[]): GroupedNavSection[] {
  const buckets: Record<NavGroupId, UiAssemblyViewDto[]> = {
    work: [],
    automations: [],
    environment: [],
    insights: [],
  };
  for (const view of views) {
    buckets[resolveNavGroup(view)].push(view);
  }
  return NAV_GROUPS.filter((id) => buckets[id].length > 0).map((id) => ({
    id,
    labelKey: NAV_GROUP_META[id].labelKey,
    views: buckets[id],
  }));
}
