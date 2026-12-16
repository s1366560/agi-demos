import { createContext, useContext, useMemo } from 'react';

import { usePluginScope, type ClientPluginProviderProps, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { McpCapabilitiesDto } from '@agistack/mcp-contracts/generated/McpCapabilitiesDto';
import type { McpServerSummaryDto } from '@agistack/mcp-contracts/generated/McpServerSummaryDto';
import type { ConnectExecdRequest } from '@agistack/mcp-contracts/generated/ConnectExecdRequest';

export async function managementCapabilities(sdk: PluginUiSdk) {
  const data = await sdk.routes.fetch<McpCapabilitiesDto>('/capabilities');
  if (typeof data?.can_manage !== 'boolean' || !Array.isArray(data.transports)
      || !Array.isArray(data.execd_modes)) throw new Error('Invalid MCP capabilities');
  return data;
}

function createMcpCommands({ sdk }: Pick<ClientPluginProviderProps, 'sdk'>) {
  return {
    async execdModes() {
      const caps = await managementCapabilities(sdk);
      return caps.can_manage ? ['local', 'docker', 'ssh'].filter(mode => caps.execd_modes.includes(mode)) : [];
    },
    mountExecd: (request: ConnectExecdRequest) =>
      sdk.routes.fetch<Pick<McpServerSummaryDto, 'name' | 'tool_count'>>('/execd/mount', {
        method: 'POST', body: JSON.stringify(request),
      }),
  };
}
const Context = createContext<ReturnType<typeof createMcpCommands> | null>(null);
export const useMcpCommands = () => useContext(Context);

export function McpProvider({ sdk, children }: ClientPluginProviderProps) {
  const { capabilityGeneration } = usePluginScope(sdk);
  const commands = useMemo(() => createMcpCommands({ sdk }), [sdk, capabilityGeneration]);
  return <Context.Provider value={commands}>{children}</Context.Provider>;
}
