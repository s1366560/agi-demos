import { lazy, Suspense } from 'react';
import { useCopy } from './shared';

import type { BotFileChange } from '@agistack/bot-contracts/generated/BotFileChange';

const ChangeList = lazy(() => import('./ChangeList'));

export function FileChanges({ files }: { files?: BotFileChange[] }) {
  const copy = useCopy();
  if (!files?.length) return null;
  return <Suspense fallback={<small>{copy('正在加载文件变更…', 'Loading file changes…')}</small>}>
    <ChangeList files={files} />
  </Suspense>;
}
