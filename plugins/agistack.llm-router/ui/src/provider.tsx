import { createContext, lazy, useContext, useEffect } from 'react';
import type { ClientPluginProviderProps, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useLlmStore } from './llmStore';

const Context = createContext<PluginUiSdk | null>(null);
export const useLlmSdk = () => useContext(Context);
const Selector = lazy(() => import('./composer/ModelSelector').then(m => ({ default: m.ModelSelector })));

export function LlmProvider({ children, sdk }: ClientPluginProviderProps) {
  useEffect(() => () => useLlmStore.getState().reset(), [sdk]);
  return <Context.Provider value={sdk}>{children}</Context.Provider>;
}

export function ActiveModelSelector({ onOpenModelsSettings }: { onOpenModelsSettings?: () => void }) {
  const sdk = useContext(Context);
  return sdk ? <div data-plugin={sdk.pluginId} style={{ display: 'contents' }}>
    <Selector llmSdk={sdk} onOpenModelsSettings={onOpenModelsSettings} />
  </div> : null;
}
