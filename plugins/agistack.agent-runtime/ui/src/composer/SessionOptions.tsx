import { Gauge, SlidersHorizontal } from 'lucide-react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { ActionPopover } from '../ActionPopover';
import type { ComposerDockProps } from './ComposerDock';

type OptionsProps = Pick<ComposerDockProps,
  'presets' | 'selectedPresetId' | 'onSelectPreset' | 'unavailablePreset'>;

export function SessionOptions({ presets, selectedPresetId, onSelectPreset, unavailablePreset }: OptionsProps) {
  const { t } = useI18n();
  if (!presets.length && !selectedPresetId) return null;
  const selected = presets.find(p => p.id === selectedPresetId || p.name === selectedPresetId);
  const title = t('composer.options');
  const label = selected?.display_name ?? selectedPresetId;
  return <ActionPopover label={label ? `${title} · ${label}` : title} trigger={<>
    <SlidersHorizontal size={14} />
    {label && <span className="preset-name">{label}</span>}
  </>}>
    {close => <label className="session-preset-picker">
      {t('composer.preset')}
      <select className="select-input" aria-label={t('composer.preset')}
        value={selected?.id ?? selectedPresetId ?? ''}
        onChange={e => { onSelectPreset(e.target.value || null); close(); }}>
        <option value="">{t('composer.defaultPreset')}</option>
        {unavailablePreset && <option value={selectedPresetId ?? ''} disabled>{selectedPresetId}</option>}
        {presets.map(p => <option key={p.id} value={p.id}>
          {p.display_name}{p.model && p.model !== 'inherit' ? ` · ${p.model}` : ''}
        </option>)}
      </select>
    </label>}
  </ActionPopover>;
}

export function UsageSummary({ snapshot }: Pick<ComposerDockProps, 'snapshot'>) {
  const { t } = useI18n();
  if (!snapshot) return null;
  const usage = snapshot.total_usage;
  const total = usage.prompt_tokens + usage.completion_tokens;
  const count = total >= 1000 ? (total / 1000).toFixed(1) + 'k' : String(total);
  return <ActionPopover label={t('composer.usage')} trigger={<>
    <Gauge size={14} /><span className="usage-count">{count}</span>
  </>}>
    {() => <dl className="composer-usage" tabIndex={-1}>
      <dt>{t('timeline.turnNavLabel', { turn: snapshot.current_turn })}</dt>
      <dd>{total}</dd>
      <dt>{t('timeline.usagePrompt')}</dt><dd>{usage.prompt_tokens}</dd>
      <dt>{t('timeline.usageCompletion')}</dt><dd>{usage.completion_tokens}</dd>
      <dt>{t('timeline.usageCacheRead')}</dt><dd>{usage.cached_tokens}</dd>
      <dt>{t('timeline.usageCacheWrite')}</dt><dd>{usage.cache_write_tokens}</dd>
    </dl>}
  </ActionPopover>;
}
