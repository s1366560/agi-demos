import { createContext, useCallback, useContext } from 'react';
import type { ClientPluginProviderProps, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { WorkflowSummaryDto } from '@agistack/workflows-contracts/generated/WorkflowSummaryDto';

const Context = createContext<PluginUiSdk | null>(null);
export const useWorkflowSdk = () => useContext(Context);

export function useWorkflowCount() {
  const sdk = useWorkflowSdk();
  return useCallback(async () => {
    if (!sdk) return 0;
    const workflows = await sdk.routes.fetch<WorkflowSummaryDto[]>('/workflows');
    return workflows.length;
  }, [sdk]);
}

export function WorkflowProvider({ sdk, children }: ClientPluginProviderProps) {
  return <Context.Provider value={sdk}>{children}</Context.Provider>;
}
