import { useState } from 'react';
import { ChevronDown, ChevronRight } from 'lucide-react';

import { FileComparison } from './FileComparison';
import { useBotI18n, type BotMessageKey } from './i18n';

import type { BotFileChange } from '@agistack/bot-contracts/generated/BotFileChange';

const statusKeys: Record<string, BotMessageKey> = {
  pending: 'bot.files.status.pending',
  applied: 'bot.files.status.applied',
  conflict: 'bot.files.status.conflict',
  rejected: 'bot.files.status.rejected',
  not_applied: 'bot.files.status.not_applied',
  unknown: 'bot.files.status.unknown',
};

export default function ChangeList({ files }: { files: BotFileChange[] }) {
  const { bt } = useBotI18n();
  const [path, select] = useState<string>();
  const applied = files.filter(file => file.status === 'applied').length;
  return <section className="bot-changes">
    <strong>{bt('bot.files.title')} · {applied} / {files.length} {bt('bot.files.appliedSuffix')}</strong>
    {files.map(file => {
      const expanded = path === file.path;
      const Icon = expanded ? ChevronDown : ChevronRight;
      const labelKey = statusKeys[file.status] ?? statusKeys.unknown;
      return <div key={file.path}>
        <button aria-expanded={expanded} className="bot-row bot-entry" onClick={() => select(expanded ? undefined : file.path)}>
          <Icon size={14} /><code dir="ltr">{file.path}</code>
          <small data-status={file.status}>{bt(labelKey)}</small>
        </button>
        {expanded && <FileComparison file={file} />}
      </div>;
    })}
  </section>;
}
