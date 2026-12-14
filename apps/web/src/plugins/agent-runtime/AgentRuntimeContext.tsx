import { useLayoutEffect } from 'react';
import { useSessionStore } from './sessionStore';
import React, { createContext, useContext } from 'react';

import {
  useAgentRuntimeController,
  type AgentRuntimeActions,
} from '@/plugins/agent-runtime/useAgentRuntimeController';

import type { ClientPluginProviderProps } from '@/host/PluginUiSdk';

export type { AgentRuntimeActions };

const noopAsync = async (): Promise<void> => {};

const NOOP_AGENT_RUNTIME_ACTIONS: AgentRuntimeActions = {
  handleNewSession: noopAsync,
  selectAndHydrate: noopAsync,
  handleRenameSession: noopAsync,
  handleUpdateSessionMeta: noopAsync,
  handleDeleteSession: noopAsync,
  handleSendMessage: noopAsync,
  handleSteer: noopAsync,
  handleCancel: noopAsync,
  handleFork: noopAsync,
  handleResolveApproval: noopAsync,
  handleChangePermissionPreset: noopAsync,
  handleChangeExecutionMode: noopAsync,
  handleApprovePlan: noopAsync,
};

const AgentRuntimeContext = createContext<AgentRuntimeActions>(NOOP_AGENT_RUNTIME_ACTIONS);

/**
 * Self-contained `ClientPluginProvider` registered by `agistack.agent-runtime`.
 * Mounted automatically by `HostAppShell` whenever `agistack.agent-runtime` is
 * present in `/api/v1/ui/assembly` `active_plugins`, and cleanly unmounted
 * (closing WS & SSE) whenever disabled.
 */
export function AgentRuntimeProvider({
  sdk,
  hostRuntime,
  children,
}: ClientPluginProviderProps): React.JSX.Element {
  useLayoutEffect(() => () => { useSessionStore.getState().reset(); }, []);
  const actions = useAgentRuntimeController(sdk, hostRuntime);
  return <AgentRuntimeContext.Provider value={actions}>{children}</AgentRuntimeContext.Provider>;
}

/**
 * Consumes `agistack.agent-runtime` actions from `AgentRuntimeProvider`.
 * Returns safe no-op async callbacks when rendered standalone outside the provider.
 */
export function useAgentRuntime(): AgentRuntimeActions {
  return useContext(AgentRuntimeContext);
}
