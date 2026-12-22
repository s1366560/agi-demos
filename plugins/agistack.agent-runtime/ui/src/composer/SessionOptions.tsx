import { ChevronDown, SlidersHorizontal } from 'lucide-react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import type { ComposerDockProps } from './ComposerDock';

type OptionsProps = Pick<ComposerDockProps,
  'presets' | 'selectedPresetId' | 'onSelectPreset'>;

export function SessionOptions({ presets, selectedPresetId, onSelectPreset }: OptionsProps) {
  const { t } = useI18n();
  if (!presets.length && !selectedPresetId) return null;
  const selected = presets.find(p => p.id === selectedPresetId || p.name === selectedPresetId);
  return (
    <label className="composer-menu-row">
      <SlidersHorizontal size={15} aria-hidden="true" />
      <span>{t('composer.presetLabel')}</span>
      <select
        className="composer-menu-select"
        aria-label={t('composer.preset')}
        value={selected?.id ?? selectedPresetId ?? ''}
        onChange={e => onSelectPreset(e.target.value || null)}
      >
        <option value="">{t('composer.defaultPreset')}</option>
        {selectedPresetId && !selected && <option value={selectedPresetId} disabled>{selectedPresetId}</option>}
        {presets.map(p => <option key={p.id} value={p.id}>
          {p.display_name}{p.model && p.model !== 'inherit' ? ` · ${p.model}` : ''}
        </option>)}
      </select>
      <ChevronDown size={13} aria-hidden="true" />
    </label>
  );
}
