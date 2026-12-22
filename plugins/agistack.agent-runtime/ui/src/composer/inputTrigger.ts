export type TriggerMode = 'plus' | 'slash' | 'at' | null;

export interface TriggerItem {
  id: string;
  section: 'add' | 'commands' | 'skills' | 'files' | 'sessions';
  label: string;
  description?: string;
  shortcut?: string;
  icon: 'file' | 'plan' | 'execute' | 'at' | 'fork' | 'reload' | 'shield' | 'model' | 'export' | 'compact' | 'clear' | 'skill' | 'folder' | 'code';
  drillPath?: string;
  value: string;
}

export interface DetectedTrigger {
  mode: 'slash' | 'at';
  query: string;
  startIndex: number;
}

export function detectDraftTrigger(draft: string): DetectedTrigger | null {
  const trimmedStart = draft.trimStart();
  if (trimmedStart.startsWith('/') && !/\s/.test(trimmedStart)) {
    return {
      mode: 'slash',
      query: trimmedStart.slice(1).toLowerCase(),
      startIndex: draft.indexOf('/'),
    };
  }
  const atMatch = draft.match(/(?:^|\s)@([^\s@]*)$/);
  if (atMatch) {
    const token = atMatch[1] ?? '';
    const startIndex = draft.lastIndexOf('@');
    return {
      mode: 'at',
      query: token,
      startIndex,
    };
  }
  return null;
}

export function buildCommandItems(opts: {
  executionMode: string;
  t: (key: string) => string;
  extraCommands?: Array<{ id: string; title: string; description?: string }>;
}): TriggerItem[] {
  const { executionMode, t, extraCommands = [] } = opts;
  const items: TriggerItem[] = [
    // ADD section
    {
      id: 'cmd:attach',
      section: 'add',
      label: t('composer.cmd.attachFile'),
      description: t('composer.cmd.attachFileDesc'),
      icon: 'file',
      value: '__attach__',
    },
    executionMode === 'plan'
      ? {
          id: 'cmd:execute',
          section: 'commands',
          label: t('composer.cmd.execute'),
          description: t('composer.cmd.executeDesc'),
          shortcut: '/execute',
          icon: 'execute',
          value: '/execute',
        }
      : {
          id: 'cmd:plan',
          section: 'commands',
          label: t('composer.cmd.plan'),
          description: t('composer.cmd.planDesc'),
          shortcut: '/plan',
          icon: 'plan',
          value: '/plan',
        },
    {
      id: 'cmd:mention',
      section: 'add',
      label: t('composer.cmd.mention'),
      description: t('composer.cmd.mentionDesc'),
      shortcut: '@',
      icon: 'at',
      value: '__mention__',
    },
    // COMMANDS section
    {
      id: 'cmd:compact',
      section: 'commands',
      label: t('composer.cmd.compact'),
      description: t('composer.cmd.compactDesc'),
      shortcut: '/compact',
      icon: 'compact',
      value: '/compact',
    },
    {
      id: 'cmd:fork',
      section: 'commands',
      label: t('composer.cmd.fork'),
      description: t('composer.cmd.forkDesc'),
      shortcut: '/fork',
      icon: 'fork',
      value: '/fork',
    },
    {
      id: 'cmd:reload',
      section: 'commands',
      label: t('composer.cmd.reload'),
      description: t('composer.cmd.reloadDesc'),
      shortcut: '/reload',
      icon: 'reload',
      value: '/reload',
    },
    {
      id: 'cmd:export-md',
      section: 'commands',
      label: t('composer.cmd.exportMd'),
      description: t('composer.cmd.exportMdDesc'),
      shortcut: '/export-md',
      icon: 'export',
      value: '/export-md',
    },
    {
      id: 'cmd:export-jsonl',
      section: 'commands',
      label: t('composer.cmd.exportJsonl'),
      description: t('composer.cmd.exportJsonlDesc'),
      shortcut: '/export-jsonl',
      icon: 'export',
      value: '/export-jsonl',
    },
    {
      id: 'cmd:clear',
      section: 'commands',
      label: t('composer.cmd.clear'),
      description: t('composer.cmd.clearDesc'),
      shortcut: '/clear',
      icon: 'clear',
      value: '/clear',
    },
  ];

  for (const extra of extraCommands) {
    items.push({
      id: `plugin-cmd:${extra.id}`,
      section: 'commands',
      label: extra.title,
      description: extra.description,
      icon: 'skill',
      value: `/${extra.id}`,
    });
  }
  return items;
}

export function filterTriggerItems(items: readonly TriggerItem[], query: string): TriggerItem[] {
  const q = query.trim().toLowerCase();
  if (!q) return [...items];
  return items.filter((item) => {
    if (item.section === 'skills') {
      return item.label.toLowerCase().includes(q) || item.value.toLowerCase().includes(q);
    }
    return (
      item.label.toLowerCase().includes(q) ||
      item.value.toLowerCase().includes(q) ||
      (item.shortcut?.toLowerCase().includes(q) ?? false)
    );
  });
}
