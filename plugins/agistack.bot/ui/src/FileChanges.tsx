import { lazy, Suspense } from 'react';
import { useBotI18n } from './i18n';

import type { BotFileChange } from '@agistack/bot-contracts/generated/BotFileChange';

const ChangeList = lazy(() => import('./ChangeList'));

export function FileChanges({ files }: { files?: BotFileChange[] }) {
  const { bt } = useBotI18n();
  if (!files?.length) return null;
  return <Suspense fallback={<small>{bt('bot.files.loading')}</small>}>
    <ChangeList files={files} />
  </Suspense>;
}
