import { useState } from 'react';

import { useBotI18n } from './i18n';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotModelOption } from '@agistack/bot-contracts/generated/BotModelOption';

interface Props {
  value: BotDefinition;
  patch: (change: Partial<BotDefinition>) => void;
  models?: BotModelOption[];
}

function label(option: BotModelOption) {
  const id = option.provider + '/' + option.model;
  return option.name && option.name !== option.model ? option.name + ' · ' + id : id;
}

function matches(value: BotDefinition, option: BotModelOption) {
  return option.provider === value.provider.trim() && option.model === value.model.trim();
}

function useDefaultName(models: BotModelOption[]) {
  const { bt } = useBotI18n();
  const current = models.find(m => m.active);
  return [bt('bot.model.systemDefault'), current?.name || current?.model].filter(Boolean).join(' · ');
}

export function useModelSummary(value: BotDefinition, models: BotModelOption[] = []) {
  const follow = useDefaultName(models);
  if (!value.provider.trim() && !value.model.trim()) return follow;
  const selected = models.find(m => matches(value, m));
  return selected ? label(selected) : [value.provider.trim(), value.model.trim()].filter(Boolean).join('/');
}

export function ModelSettings({ value, patch, models = [] }: Props) {
  const { bt } = useBotI18n();
  const [manual, setManual] = useState(false);
  const follow = useDefaultName(models);
  const index = models.findIndex(m => matches(value, m));
  // Preserve a saved override when the provider is offline or the catalog changed.
  const custom = manual || (index === -1 && !!(value.provider || value.model));
  const selected = custom ? 'manual' : index === -1 ? '' : String(index);
  const defaultText = bt('bot.model.useDefault');
  function select(id: string) {
    setManual(id === 'manual');
    if (id === 'manual') return;
    const pair = id ? models[Number(id)] : undefined;
    patch({ provider: pair?.provider ?? '', model: pair?.model ?? '' });
  }
  function edit(field: 'provider' | 'model', text: string) {
    // Don't collapse a custom field as soon as the typed prefix matches a model.
    setManual(true);
    patch({ [field]: text });
  }
  return <>
    <div className="bot-fields bot-model-fields">
      <label>{bt('bot.model.botModel')}
        <select className="select-input" value={selected} onChange={e => select(e.target.value)}>
          <option value="">{follow}</option>
          {models.length > 0 && <optgroup label={bt('bot.model.configuredModels')}>
            {models.map((option, i) =>
              <option key={i} value={i}>{label(option)}</option>)}
          </optgroup>}
          <option value="manual">{bt('bot.model.manualIds')}</option>
        </select>
      </label>
      <label>{bt('bot.model.reasoningEffort')}
        <select className="select-input" value={value.reasoning} onChange={e => patch({ reasoning: e.target.value })}>
          <option value="">{defaultText}</option><option value="low">{bt('bot.model.low')}</option>
          <option value="medium">{bt('bot.model.medium')}</option><option value="high">{bt('bot.model.high')}</option>
        </select>
      </label>
    </div>
    {custom && <div className="bot-fields">
      <label>{bt('bot.model.provider')}<input className="text-input" value={value.provider} placeholder={defaultText}
        autoComplete="off" spellCheck={false} onChange={e => edit('provider', e.target.value)} /></label>
      <label>{bt('bot.model.modelId')}<input className="text-input" value={value.model} placeholder={defaultText}
        autoComplete="off" spellCheck={false} onChange={e => edit('model', e.target.value)} /></label>
    </div>}
  </>;
}
