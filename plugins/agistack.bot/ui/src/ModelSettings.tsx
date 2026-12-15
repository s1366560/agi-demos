import { useState } from 'react';

import { useCopy } from './shared';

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
  const copy = useCopy();
  const current = models.find(m => m.active);
  return [copy('系统默认', 'System default'), current?.name || current?.model].filter(Boolean).join(' · ');
}

export function useModelSummary(value: BotDefinition, models: BotModelOption[] = []) {
  const follow = useDefaultName(models);
  if (!value.provider.trim() && !value.model.trim()) return follow;
  const selected = models.find(m => matches(value, m));
  return selected ? label(selected) : [value.provider.trim(), value.model.trim()].filter(Boolean).join('/');
}

export function ModelSettings({ value, patch, models = [] }: Props) {
  const copy = useCopy();
  const [manual, setManual] = useState(false);
  const follow = useDefaultName(models);
  const index = models.findIndex(m => matches(value, m));
  // Preserve a saved override when the provider is offline or the catalog changed.
  const custom = manual || (index === -1 && !!(value.provider || value.model));
  const selected = custom ? 'manual' : index === -1 ? '' : String(index);
  const defaultText = copy('使用系统默认值', 'Use default');
  function select(id: string) {
    setManual(id === 'manual');
    if (id === 'manual') return;
    const pair = id ? models[Number(id)] : undefined;
    patch({provider: pair?.provider ?? '', model: pair?.model ?? ''});
  }
  function edit(field: 'provider' | 'model', text: string) {
    // Don't collapse a custom field as soon as the typed prefix matches a model.
    setManual(true);
    patch({ [field]: text });
  }
  return <>
    <div className="bot-fields bot-model-fields">
      <label>{copy('Bot 模型', 'Bot model')}
        <select className="select-input" value={selected} onChange={e => select(e.target.value)}>
          <option value="">{follow}</option>
          {models.length > 0 && <optgroup label={copy('已配置的模型', 'Configured models')}>
            {models.map((option, i) =>
              <option key={i} value={i}>{label(option)}</option>)}
          </optgroup>}
          <option value="manual">{copy('手动输入', 'Enter IDs manually')}</option>
        </select>
      </label>
      <label>{copy('推理强度', 'Reasoning effort')}
        <select className="select-input" value={value.reasoning} onChange={e => patch({reasoning:e.target.value})}>
          <option value="">{defaultText}</option><option value="low">{copy('低', 'Low')}</option>
          <option value="medium">{copy('中', 'Medium')}</option><option value="high">{copy('高', 'High')}</option>
        </select>
      </label>
    </div>
    {custom && <div className="bot-fields">
      <label>{copy('模型提供商', 'Provider')}<input className="text-input" value={value.provider} placeholder={defaultText}
        autoComplete="off" spellCheck={false} onChange={e => edit('provider', e.target.value)} /></label>
      <label>{copy('模型 ID', 'Model ID')}<input className="text-input" value={value.model} placeholder={defaultText}
        autoComplete="off" spellCheck={false} onChange={e => edit('model', e.target.value)} /></label>
    </div>}
  </>;
}
