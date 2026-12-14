import { createContext, useContext, useMemo } from 'react';

import type { ClientPluginProviderProps } from '@/host/PluginUiSdk';
import type { McpServerSummaryDto } from '@/generated/McpServerSummaryDto';
import type { ConnectExecdRequest } from '@/generated/ConnectExecdRequest';

function createMcpCommands({ sdk }: Pick<ClientPluginProviderProps, 'sdk'>) {
  return {
    mountExecd: (request: ConnectExecdRequest) =>
      sdk.routes.fetch<McpServerSummaryDto>('/execd/mount', {
        method: 'POST', body: JSON.stringify(request),
      }),
  };
}
const Context = createContext<ReturnType<typeof createMcpCommands> | null>(null);
export const useMcpCommands = () => useContext(Context);

export function McpProvider({ sdk, children }: ClientPluginProviderProps) {
  const commands = useMemo(() => createMcpCommands({ sdk }), [sdk]);
  return <Context.Provider value={commands}>{children}</Context.Provider>;
}
