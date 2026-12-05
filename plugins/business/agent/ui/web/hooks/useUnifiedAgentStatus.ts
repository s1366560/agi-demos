/**
 * useUnifiedAgentStatus - Unified Agent Status Hook
 *
 * This hook consolidates agent state from multiple sources:
 * - Lifecycle state (from useAgentLifecycleState via WebSocket)
 * - Execution state (from agentV3 store)
 * - Plan mode state (deprecated)
 * - Streaming state (from streamingStore)
 * - Sandbox connection (from sandboxStore)
 *
 * Provides a single source of truth for agent status UI components.
 *
 * @module hooks/useUnifiedAgentStatus
 */

import { useMemo } from 'react';

import { useAgentState, useActiveToolCalls } from '../stores/agent/executionStore';
import { useIsStreaming } from '../stores/agent/streamingStore';
import { useTimelineCount } from '../stores/agent/timelineStore';
import { useSandboxStore } from '../../signed/vendor/plugins/business/environments/ui/web/stores/sandbox';

import { useAgentLifecycleState } from './useAgentLifecycleState';

import type { LifecycleStateData } from '@memstack/agent-page-adapter';

/**
 * Project Agent Lifecycle State (matches LifecycleState with 'uninitialized' added)
 */
export type ProjectAgentLifecycleState =
  | 'uninitialized'
  | 'initializing'
  | 'ready'
  | 'executing'
  | 'paused'
  | 'error'
  | 'shutting_down';

/**
 * Detailed tool statistics
 */
export interface ToolStats {
  /** Total tool count (builtin + mcp) */
  total: number;
  /** Number of built-in tools */
  builtin: number;
  /** Number of MCP tools */
  mcp: number;
}

/**
 * Detailed skill statistics
 */
export interface SkillStats {
  /** Total number of skills available in registry */
  total: number;
  /** Number of skills loaded into current context */
  loaded: number;
}

/**
 * Unified Agent Status Interface
 *
 * Combines all agent state sources into a single coherent interface.
 */
export interface UnifiedAgentStatus {
  /** Lifecycle state (from WebSocket via useAgentLifecycleState) */
  lifecycle: ProjectAgentLifecycleState;

  /** Execution state (from agentV3 store) */
  agentState:
    | 'idle'
    | 'thinking'
    | 'preparing'
    | 'acting'
    | 'observing'
    | 'awaiting_input'
    | 'retrying';

  /** Plan mode status (deprecated - always inactive) */
  planMode: {
    isActive: boolean;
    currentMode?: 'build' | 'plan' | 'explore' | undefined;
  };

  /** Resource counts (legacy, kept for backward compatibility) */
  resources: {
    tools: number;
    skills: number;
    activeCalls: number;
    messages: number;
  };

  /** Detailed tool statistics */
  toolStats: ToolStats;

  /** Detailed skill statistics */
  skillStats: SkillStats;

  /** Connection status */
  connection: {
    websocket: boolean;
    sandbox: boolean;
  };
}

/**
 * Hook options
 */
export interface UseUnifiedAgentStatusOptions {
  /** Project ID for lifecycle state subscription */
  projectId: string;
  /** Tenant ID for lifecycle state subscription */
  tenantId: string;
  /** Whether the hook is enabled */
  enabled?: boolean | undefined;
}

/**
 * Hook return value
 */
export interface UseUnifiedAgentStatusReturn {
  /** Unified status object */
  status: UnifiedAgentStatus;
  /** Whether currently connecting to lifecycle state */
  isLoading: boolean;
  /** Error message if any */
  error: string | null;
  /** Whether agent is currently streaming */
  isStreaming: boolean;
}

/**
 * Derive lifecycle state from WebSocket lifecycle state data
 *
 * Priority:
 * 1. Explicit lifecycleState from WebSocket
 * 2. Derived from isInitialized, isActive flags
 * 3. Default to 'uninitialized'
 */
function deriveLifecycleState(
  lifecycleData: LifecycleStateData | null
): ProjectAgentLifecycleState {
  if (!lifecycleData) {
    return 'uninitialized';
  }

  // Priority 1: Explicit lifecycle state from WebSocket
  if (lifecycleData.lifecycleState) {
    return lifecycleData.lifecycleState;
  }

  // Priority 2: Error state
  if (lifecycleData.errorMessage && !lifecycleData.isActive) {
    return 'error';
  }

  // Priority 3: Active and initialized = ready
  if (lifecycleData.isActive && lifecycleData.isInitialized) {
    return 'ready';
  }

  // Priority 4: Active but not initialized = initializing
  if (lifecycleData.isActive && !lifecycleData.isInitialized) {
    return 'initializing';
  }

  // Priority 5: Not active but was initialized = paused
  if (!lifecycleData.isActive && lifecycleData.isInitialized) {
    return 'paused';
  }

  // Default: uninitialized
  return 'uninitialized';
}

/**
 * Derive plan mode info (deprecated - always returns inactive)
 */
function derivePlanModeInfo(): {
  isActive: boolean;
  currentMode?: 'build' | 'plan' | 'explore' | undefined;
} {
  return { isActive: false };
}

/**
 * Derive resource counts from lifecycle state and agent store
 */
function deriveResources(
  lifecycleData: LifecycleStateData | null,
  activeToolCalls: Map<string, unknown>,
  messageCount: number
): {
  tools: number;
  skills: number;
  activeCalls: number;
  messages: number;
} {
  return {
    tools: lifecycleData?.toolCount ?? 0,
    skills: lifecycleData?.loadedSkillCount ?? lifecycleData?.skillCount ?? 0,
    activeCalls: activeToolCalls.size,
    messages: messageCount,
  };
}

/**
 * Derive detailed tool statistics
 */
function deriveToolStats(lifecycleData: LifecycleStateData | null): ToolStats {
  return {
    total: lifecycleData?.toolCount ?? 0,
    builtin: lifecycleData?.builtinToolCount ?? 0,
    mcp: lifecycleData?.mcpToolCount ?? 0,
  };
}

/**
 * Derive detailed skill statistics
 */
function deriveSkillStats(lifecycleData: LifecycleStateData | null): SkillStats {
  return {
    total: lifecycleData?.totalSkillCount ?? 0,
    loaded: lifecycleData?.loadedSkillCount ?? lifecycleData?.skillCount ?? 0,
  };
}

/**
 * Derive connection status from WebSocket and sandbox states
 *
 * @param isWebSocketConnected - Actual WebSocket connection state from useAgentLifecycleState
 * @param activeSandboxId - Active sandbox ID from sandbox store
 */
function deriveConnectionStatus(
  isWebSocketConnected: boolean,
  activeSandboxId: string | null
): {
  websocket: boolean;
  sandbox: boolean;
} {
  return {
    websocket: isWebSocketConnected,
    sandbox: !!activeSandboxId,
  };
}

/**
 * Primary hook for unified agent status
 *
 * Uses WebSocket-based lifecycle state from useAgentLifecycleState
 * instead of HTTP polling.
 *
 * @example
 * ```tsx
 * function StatusBar() {
 *   const { status, isLoading } = useUnifiedAgentStatus({
 *     projectId: 'proj-123',
 *     tenantId: 'tenant-456',
 *     enabled: true,
 *   });
 *
 *   return (
 *     <div>
 *       <span>{status.lifecycle}</span>
 *       <span>{status.agentState}</span>
 *     </div>
 *   );
 * }
 * ```
 */
export function useUnifiedAgentStatus({
  projectId,
  tenantId,
  enabled = true,
}: UseUnifiedAgentStatusOptions): UseUnifiedAgentStatusReturn {
  // Store selectors
  const agentState = useAgentState();
  const isStreamingAgent = useIsStreaming();
  const activeToolCalls = useActiveToolCalls();
  // Subscribe to the primitive count, not the whole timeline array: the array
  // is replaced on every ~100ms stream flush and would re-render consumers
  // (e.g. the status bar) at flush frequency for a length read.
  const timelineCount = useTimelineCount();

  const activeSandboxId = useSandboxStore((s) => s.activeSandboxId);

  // WebSocket-based lifecycle state (replaces HTTP polling)
  const {
    lifecycleState,
    isConnected: isLifecycleConnected,
    error: lifecycleError,
  } = useAgentLifecycleState({
    projectId,
    tenantId,
    enabled,
  });

  // Compute unified status (using useMemo to avoid unnecessary recalculations)
  const status = useMemo<UnifiedAgentStatus>(
    () => ({
      lifecycle: deriveLifecycleState(lifecycleState),
      agentState,
      planMode: derivePlanModeInfo(),
      resources: deriveResources(lifecycleState, activeToolCalls, timelineCount),
      toolStats: deriveToolStats(lifecycleState),
      skillStats: deriveSkillStats(lifecycleState),
      connection: deriveConnectionStatus(isLifecycleConnected, activeSandboxId),
    }),
    [
      lifecycleState,
      agentState,
      activeToolCalls,
      timelineCount,
      isLifecycleConnected,
      activeSandboxId,
    ]
  );

  return {
    status,
    isLoading: !isLifecycleConnected,
    error: lifecycleError,
    isStreaming: isStreamingAgent,
  };
}

export default useUnifiedAgentStatus;
