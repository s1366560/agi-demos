import type { JSX } from 'react';

import { useBotI18n } from './i18n';
import { BOT_INK_KEYS, type BotInkKey } from './ui/Avatar';
import { Dialog } from './ui/Controls';
import { isImeComposing } from './ui/motion';
import type { SidebarItem } from './sidebarModel';

import type { BotSection } from '@agistack/bot-contracts/generated/BotSection';

export type SidebarDialogState =
  | { kind: 'create_section'; name: string; color: BotInkKey }
  | { kind: 'rename_section'; section: BotSection; name: string }
  | { kind: 'recolor_section'; section: BotSection; color: BotInkKey }
  | { kind: 'rename_item'; item: SidebarItem; name: string };

export interface TeamSidebarDialogsProps {
  dialog: SidebarDialogState | null;
  onChange: (next: SidebarDialogState | null) => void;
  onSubmit: () => void;
}

export function TeamSidebarDialogs({
  dialog,
  onChange,
  onSubmit,
}: TeamSidebarDialogsProps): JSX.Element {
  const { bt } = useBotI18n();

  const title =
    dialog?.kind === 'create_section'
      ? bt('bot.sidebar.createSection')
      : dialog?.kind === 'rename_section'
        ? bt('bot.sidebar.renameSection')
        : dialog?.kind === 'recolor_section'
          ? bt('bot.sidebar.changeColor')
          : dialog?.kind === 'rename_item'
            ? bt('bot.sidebar.renameItem')
            : undefined;

  return (
    <Dialog
      open={Boolean(dialog)}
      onClose={() => onChange(null)}
      size="sm"
      title={title}
      footer={
        <>
          <button type="button" className="btn ghost sm" onClick={() => onChange(null)}>
            {bt('bot.common.cancel')}
          </button>
          <button
            type="button"
            className="btn primary sm"
            disabled={dialog?.kind !== 'recolor_section' && !dialog?.name.trim()}
            onClick={onSubmit}
          >
            {bt('bot.common.save')}
          </button>
        </>
      }
    >
      {dialog && (dialog.kind === 'create_section' || dialog.kind === 'rename_section' || dialog.kind === 'rename_item') ? (
        <div className="bot-stack">
          <label className="bt-sb-field">
            <span>{dialog.kind === 'rename_item' ? bt('bot.sidebar.nameLabel') : bt('bot.sidebar.sectionName')}</span>
            <input
              type="text"
              className="text-input"
              autoFocus
              maxLength={dialog.kind === 'rename_item' ? 60 : 48}
              placeholder={dialog.kind === 'rename_item' ? undefined : bt('bot.sidebar.sectionNamePlaceholder')}
              value={dialog.name}
              onChange={(e) => onChange({ ...dialog, name: e.target.value })}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !isImeComposing(e)) {
                  e.preventDefault();
                  onSubmit();
                }
              }}
            />
          </label>
          {dialog.kind === 'create_section' ? (
            <div className="bt-sb-ink-grid" role="radiogroup" aria-label={bt('bot.sidebar.changeColor')}>
              {BOT_INK_KEYS.map((ink) => (
                <button
                  key={ink} type="button" role="radio" aria-checked={dialog.color === ink}
                  aria-label={ink} className="bt-sb-ink-swatch" data-ink={ink}
                  onClick={() => onChange({ ...dialog, color: ink })}
                />
              ))}
            </div>
          ) : null}
        </div>
      ) : dialog?.kind === 'recolor_section' ? (
        <div className="bt-sb-ink-grid" role="radiogroup" aria-label={bt('bot.sidebar.changeColor')}>
          {BOT_INK_KEYS.map((ink) => (
            <button
              key={ink} type="button" role="radio" aria-checked={dialog.color === ink}
              aria-label={ink} className="bt-sb-ink-swatch" data-ink={ink}
              onClick={() => onChange({ ...dialog, color: ink })}
            />
          ))}
        </div>
      ) : null}
    </Dialog>
  );
}
