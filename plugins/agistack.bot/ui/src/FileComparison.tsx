import type { BotFileChange } from '@agistack/bot-contracts/generated/BotFileChange';
import { DeepViewDiff, type DiffViewMode } from './ui/DeepViewDiff';
import './FileComparison.css';

export function FileComparison({
  file,
  mode,
}: {
  file: BotFileChange;
  mode?: DiffViewMode;
}) {
  return <DeepViewDiff path={file.path} before={file.before} content={file.content} mode={mode} />;
}
