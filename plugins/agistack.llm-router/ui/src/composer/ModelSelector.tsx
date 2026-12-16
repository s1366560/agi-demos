import { useEffect } from 'react';
import { Cpu, Sparkles } from 'lucide-react';
import { useI18n, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useLlmStore } from '../llmStore';

export interface ModelSelectorProps {
  llmSdk: PluginUiSdk;
  onOpenModelsSettings?: () => void;
}

/** The binding affects the entire runtime. Editing belongs to Models settings. */
export function ModelSelector({ llmSdk, onOpenModelsSettings }: ModelSelectorProps) {
  const { t, locale } = useI18n();
  const status = useLlmStore(s => s.status);
  const fetchStatus = useLlmStore(s => s.fetchStatus);
  const routes = llmSdk.routes;
  useEffect(() => {
    void fetchStatus(routes);
  }, [fetchStatus, routes]);

  const scope = locale === 'zh-CN' ? '全局模型' : 'Global model';
  const label = !status ? (locale === 'zh-CN' ? '未确认' : 'Unconfirmed')
    : status.provider === 'auto' ? 'AutoBroker'
    : status.provider === 'local' ? t('models.selector.localEcho')
    : status.model_name || status.model;
  const Icon = status?.provider === 'auto' ? Sparkles : Cpu;

  return (
    <button
      type="button"
      className="model-selector-trigger"
      data-testid="composer-model-selector"
      aria-label={`${scope} · ${label} · ${t('models.selector.manageModels')}`}
      title={`${scope} · ${status ? status.provider_name + ' / ' + status.model : label}`}
      disabled={!onOpenModelsSettings}
      onClick={() => onOpenModelsSettings?.()}
    >
      <Icon size={13} className="model-selector-icon" />
      <span className="model-selector-label">{label}</span>
    </button>
  );
}
