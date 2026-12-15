import { useCopy } from './shared';
import './FileComparison.css';

import type { BotFileChange } from '@agistack/bot-contracts/generated/BotFileChange';

export function FileComparison({ file }: { file: BotFileChange }) {
  const copy = useCopy();
  const empty = copy('空文件', 'Empty file');
  const before = copy('原始内容', 'Before');
  const after = copy('提议内容', 'Proposed content');
  return <div className="bot-compare">
    <section>
      <small>{before}</small>
      {file.before == null ? <p>{copy('新建文件', 'New file')}</p> : file.before === '' ? <p>{empty}</p> :
        <pre tabIndex={0} dir="ltr" aria-label={before}>{file.before}</pre>}
    </section>
    <section>
      <small>{after}</small>
      {file.content === '' ? <p>{empty}</p> : <pre tabIndex={0} dir="ltr" aria-label={after}>{file.content}</pre>}
    </section>
  </div>;
}
