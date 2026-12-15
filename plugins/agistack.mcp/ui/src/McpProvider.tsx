import { createContext, useContext, useMemo } from 'react';

import type { ClientPluginProviderProps } from '@agistack/plugin-ui-sdk';
import type { McpServerSummaryDto } from '@agistack/mcp-contracts/generated/McpServerSummaryDto';
import type { ConnectExecdRequest } from '@agistack/mcp-contracts/generated/ConnectExecdRequest';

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
