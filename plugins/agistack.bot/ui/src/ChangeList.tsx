import { useState } from 'react';
import { ChevronDown, ChevronRight } from 'lucide-react';

import { FileComparison } from './FileComparison';
import { useCopy } from './shared';

import type { BotFileChange } from '@agistack/bot-contracts/generated/BotFileChange';

const labels: Record<string, readonly [string, string]> = {
  pending: ['待处理','Pending'], applied: ['已应用','Applied'], conflict: ['冲突','Conflict'],
  rejected: ['已拒绝','Rejected'], not_applied: ['未应用','Not applied'], unknown: ['待核实','Verify outcome'],
};

export default function ChangeList({ files }: { files: BotFileChange[] }) {
  const copy = useCopy();
  const [path, select] = useState<string>();
  const applied = files.filter(file => file.status === 'applied').length;
  return <section className="bot-changes">
    <strong>{copy('文件变更', 'File changes')} · {applied} / {files.length} {copy('已应用', 'applied')}</strong>
    {files.map(file => {
      const expanded = path === file.path;
      const Icon = expanded ? ChevronDown : ChevronRight;
      const label = labels[file.status] ?? labels.unknown;
      return <div key={file.path}>
        <button aria-expanded={expanded} className="bot-row bot-entry" onClick={() => select(expanded ? undefined : file.path)}>
          <Icon size={14} /><code dir="ltr">{file.path}</code>
          <small data-status={file.status}>{copy(...label)}</small>
        </button>
        {expanded && <FileComparison file={file} />}
      </div>;
    })}
  </section>;
}
