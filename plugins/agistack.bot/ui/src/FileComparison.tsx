import { useBotI18n } from './i18n';
import './FileComparison.css';

import type { BotFileChange } from '@agistack/bot-contracts/generated/BotFileChange';

export function FileComparison({ file }: { file: BotFileChange }) {
  const { bt } = useBotI18n();
  const empty = bt('bot.files.emptyFile');
  const before = bt('bot.files.before');
  const after = bt('bot.files.proposedContent');
  return <div className="bot-compare">
    <section>
      <small>{before}</small>
      {file.before == null ? <p>{bt('bot.files.newFile')}</p> : file.before === '' ? <p>{empty}</p> :
        <pre tabIndex={0} dir="ltr" aria-label={before}>{file.before}</pre>}
    </section>
    <section>
      <small>{after}</small>
      {file.content === '' ? <p>{empty}</p> : <pre tabIndex={0} dir="ltr" aria-label={after}>{file.content}</pre>}
    </section>
  </div>;
}
