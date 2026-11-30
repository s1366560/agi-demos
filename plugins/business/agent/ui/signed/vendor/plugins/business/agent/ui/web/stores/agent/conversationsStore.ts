import { getWebOperationAvailabilityV2 } from '../../../../../../../../../../../../../web/src/plugins/webOperationAdmissionV2';
/**
 * Conversations Store - Split from monolithic agent store.
 *
 * This store manages conversation state for the agent.
 * It handles the core conversation management functionality.
 *
 * State managed:
 * - conversations: List of conversations
 * - currentConversation: Active conversation
 * - conversationsLoading: Loading state
 * - conversationsError: Error state
 * - isNewConversationPending: Flag for new conversation pending state
 *
 * Note: The full setCurrentConversation with state saving/restoration
 * is complex and tightly coupled with timeline/execution state.
 * This store provides a simpler setCurrentConversation for basic switching.
 * The complex switching logic remains in the main agent store.
 *
 * This store was split from agent.ts to improve maintainability
 * and follow single-responsibility principle.
 *
 * Uses Zustand for state management, consistent with the main agent store.
 *
 * @module stores/agent/conversationsStore
 */

import { create } from 'zustand';
import { devtools } from 'zustand/middleware';

import { DEFAULT_GENERAL_AGENT_ID } from '../../../../../../../../../../../../../web/src/constants/agent';
import { agentService } from '../../../../../../../../chatContextAuthority';

import type {
  Conversation,
  ConversationStatus,
  CreateConversationRequest,
} from '../../../../../../../../../../../../../web/src/types/agent';

/**
 * Conversations Store State
 */
interface ConversationsState {
  // State
  conversations: Conversation[];
  currentConversation: Conversation | null;
  conversationsLoading: boolean;
  conversationsLoadingMore: boolean;
  conversationsError: string | null;
  isNewConversationPending: boolean;
  hasMoreConversations: boolean;
  projectConversationsHasMore: boolean;
  unboundConversationsHasMore: boolean;
  conversationsTotal: number;
  conversationsNextOffset: number;
  unboundConversationsNextOffset: number;
  conversationListProjectId: string | null;
  executionTargetFilter: 'all' | 'local' | 'cloud';

  // Actions
  listConversations: (
    projectId: string,
    status?: ConversationStatus,
    limit?: number,
    signalOrOptions?: AbortSignal | ListConversationsOptions
  ) => Promise<void>;
  loadMoreConversations: (projectId: string, status?: ConversationStatus) => Promise<void>;
  createConversation: (
    projectId: string,
    title?: string,
    selectedAgentId?: string,
    workspaceId?: string | null
  ) => Promise<Conversation>;
  getConversation: (conversationId: string, projectId: string) => Promise<Conversation | null>;
  deleteConversation: (conversationId: string, projectId: string) => Promise<void>;
  removeConversationLocal: (conversationId: string) => Conversation | null;
  restoreConversationLocal: (conversation: Conversation) => void;
  renameConversation: (conversationId: string, projectId: string, title: string) => Promise<void>;
  setCurrentConversation: (conversation: Conversation | null) => void;
  generateConversationTitle: () => Promise<void>;
  generateConversationSummary: () => Promise<void>;
  updateCurrentConversation: (conversation: Conversation) => void;
  clearPendingFlag: () => void;
  reset: () => void;
}

interface ListConversationsOptions {
  signal?: AbortSignal | undefined;
  silent?: boolean | undefined;
  executionTarget?: 'all' | 'local' | 'cloud' | undefined;
}

function isAbortSignal(
  value: AbortSignal | ListConversationsOptions | undefined
): value is AbortSignal {
  return (
    typeof value === 'object' && 'aborted' in value && typeof value.addEventListener === 'function'
  );
}

function normalizeListOptions(
  signalOrOptions: AbortSignal | ListConversationsOptions | undefined
): ListConversationsOptions {
  if (isAbortSignal(signalOrOptions)) {
    return { signal: signalOrOptions };
  }
  return signalOrOptions ?? {};
}

/**
 * Initial state for Conversations store
 */
export const initialState = {
  conversations: [],
  currentConversation: null,
  conversationsLoading: false,
  conversationsLoadingMore: false,
  conversationsError: null,
  isNewConversationPending: false,
  hasMoreConversations: false,
  projectConversationsHasMore: false,
  unboundConversationsHasMore: false,
  conversationsTotal: 0,
  conversationsNextOffset: 0,
  unboundConversationsNextOffset: 0,
  conversationListProjectId: null,
  executionTargetFilter: 'all' as const,
};

const groupedConversationListOptions = { groupByWorkspace: true };
const unboundConversationListOptions = { unboundOnly: true };
let listConversationsRequestSequence = 0;
let activeListConversationsRequest: {
  key: string;
  sequence: number;
} | null = null;
let loadMoreConversationsRequestSequence = 0;
let activeLoadMoreConversationsRequest: {
  projectId: string;
  sequence: number;
} | null = null;

function conversationListRequestKey(
  projectId: string,
  status: ConversationStatus | undefined,
  limit: number,
  executionTarget: 'all' | 'local' | 'cloud'
): string {
  return `${projectId}:${status ?? 'all'}:${String(limit)}:${executionTarget}`;
}

function startListConversationsRequest(key: string): number {
  const sequence = listConversationsRequestSequence + 1;
  listConversationsRequestSequence = sequence;
  activeListConversationsRequest = { key, sequence };
  return sequence;
}

function isActiveListConversationsRequest(sequence: number): boolean {
  return activeListConversationsRequest?.sequence === sequence;
}

function finishListConversationsRequest(sequence: number): void {
  if (isActiveListConversationsRequest(sequence)) {
    activeListConversationsRequest = null;
  }
}

function resetListConversationsRequestTracking(): void {
  activeListConversationsRequest = null;
  listConversationsRequestSequence += 1;
}

function startLoadMoreConversationsRequest(projectId: string): number {
  const sequence = loadMoreConversationsRequestSequence + 1;
  loadMoreConversationsRequestSequence = sequence;
  activeLoadMoreConversationsRequest = { projectId, sequence };
  return sequence;
}

function isActiveLoadMoreConversationsRequest(sequence: number, projectId: string): boolean {
  return (
    activeLoadMoreConversationsRequest?.sequence === sequence &&
    activeLoadMoreConversationsRequest.projectId === projectId
  );
}

function finishLoadMoreConversationsRequest(sequence: number, projectId: string): boolean {
  if (!isActiveLoadMoreConversationsRequest(sequence, projectId)) {
    return false;
  }
  activeLoadMoreConversationsRequest = null;
  return true;
}

function invalidateLoadMoreConversationsRequest(): void {
  activeLoadMoreConversationsRequest = null;
  loadMoreConversationsRequestSequence += 1;
}

function mergeUniqueConversations(
  existing: Conversation[],
  incoming: Conversation[]
): Conversation[] {
  if (existing.length === 0) {
    return incoming;
  }
  if (incoming.length === 0) {
    return existing;
  }

  const seenIds = new Set(existing.map((conversation) => conversation.id));
  const supplements = incoming.filter((conversation) => {
    if (seenIds.has(conversation.id)) {
      return false;
    }
    seenIds.add(conversation.id);
    return true;
  });
  return [...existing, ...supplements];
}

function appendUniqueConversations(
  existing: Conversation[],
  incoming: Conversation[]
): Conversation[] {
  if (existing.length === 0) {
    return incoming;
  }
  if (incoming.length === 0) {
    return existing;
  }

  const existingIds = new Set(existing.map((conversation) => conversation.id));
  return [...existing, ...incoming.filter((conversation) => !existingIds.has(conversation.id))];
}

function responseNextOffset(
  response: {
    next_offset?: number | null | undefined;
    offset?: number | undefined;
    items: Conversation[];
  },
  fallbackOffset: number
): number {
  if (typeof response.next_offset === 'number') {
    return response.next_offset;
  }
  const responseOffset = typeof response.offset === 'number' ? response.offset : fallbackOffset;
  return responseOffset + response.items.length;
}

/**
 * Conversations Store
 *
 * Zustand store for managing conversations state.
 */
export const useConversationsStore = create<ConversationsState>()(
  devtools(
    (set, get) => ({
      ...initialState,

      /**
       * List conversations for a project
       *
       * @param projectId - The project ID
       * @param status - Optional status filter
       * @param limit - Optional limit (default 10)
       */
      listConversations: async (
        projectId: string,
        status?: ConversationStatus,
        limit = 10,
        signalOrOptions?: AbortSignal | ListConversationsOptions
      ) => {
        const { signal, silent = false, executionTarget } = normalizeListOptions(signalOrOptions);
        const state = get();
        const requestedTarget = executionTarget ?? state.executionTargetFilter;
        if (requestedTarget !== state.executionTargetFilter) {
          set({ executionTargetFilter: requestedTarget });
        }
        const requestKey = conversationListRequestKey(projectId, status, limit, requestedTarget);
        if (activeListConversationsRequest?.key === requestKey) {
          return;
        }
        if (silent && state.conversationsLoading) {
          return;
        }
        if (state.conversationsLoading && activeListConversationsRequest === null) {
          return;
        }

        invalidateLoadMoreConversationsRequest();
        const requestSequence = startListConversationsRequest(requestKey);
        if (!silent) {
          set({
            conversationsLoading: true,
            conversationsLoadingMore: false,
            conversationsError: null,
          });
        } else if (state.conversationsLoadingMore) {
          set({ conversationsLoadingMore: false });
        }
        try {
          const listOptions = (base: { groupByWorkspace?: boolean; unboundOnly?: boolean }) =>
            requestedTarget === 'all' ? base : { ...base, executionTarget: requestedTarget };
          const [response, unboundResponse] = await Promise.all([
            agentService.listConversations(
              projectId,
              status,
              limit,
              0,
              signal,
              listOptions(groupedConversationListOptions)
            ),
            agentService.listConversations(
              projectId,
              status,
              limit,
              0,
              signal,
              listOptions(unboundConversationListOptions)
            ),
          ]);
          if (!isActiveListConversationsRequest(requestSequence)) {
            return;
          }
          set({
            conversations: mergeUniqueConversations(unboundResponse.items, response.items),
            hasMoreConversations: response.has_more || unboundResponse.has_more,
            projectConversationsHasMore: response.has_more,
            unboundConversationsHasMore: unboundResponse.has_more,
            conversationsTotal: response.total,
            conversationsNextOffset: responseNextOffset(response, 0),
            unboundConversationsNextOffset: responseNextOffset(unboundResponse, 0),
            conversationListProjectId: projectId,
            ...(!silent ? { conversationsLoading: false } : {}),
          });
          finishListConversationsRequest(requestSequence);
        } catch (error: unknown) {
          if (!isActiveListConversationsRequest(requestSequence)) {
            return;
          }
          finishListConversationsRequest(requestSequence);
          // Defect #15: silently swallow aborted requests so a stale
          // project switch does not surface as a user-facing error.
          if (signal?.aborted || (error as { name?: string }).name === 'CanceledError') {
            if (!silent) {
              set({ conversationsLoading: false });
            }
            return;
          }
          const err = error as {
            response?: { data?: { detail?: string | undefined } | undefined } | undefined;
            message?: string | undefined;
          };
          if (!silent) {
            set({
              conversationsError: err.response?.data?.detail || 'Failed to list conversations',
              conversationsLoading: false,
            });
          }
          throw error;
        }
      },

      loadMoreConversations: async (projectId: string, status?: ConversationStatus) => {
        const state = get();
        if (state.conversationsLoadingMore || !state.hasMoreConversations) {
          return;
        }

        const requestSequence = startLoadMoreConversationsRequest(projectId);
        set({ conversationsLoadingMore: true, conversationsError: null });
        try {
          const shouldLoadProjectConversations =
            state.projectConversationsHasMore ||
            (!state.unboundConversationsHasMore && state.hasMoreConversations);
          const shouldLoadUnboundConversations = state.unboundConversationsHasMore;
          const projectOffset = state.conversationsNextOffset;
          const unboundOffset = state.unboundConversationsNextOffset;
          const moreOptions = (base: { groupByWorkspace?: boolean; unboundOnly?: boolean }) =>
            state.executionTargetFilter === 'all'
              ? base
              : { ...base, executionTarget: state.executionTargetFilter };
          const [response, unboundResponse] = await Promise.all([
            shouldLoadProjectConversations
              ? agentService.listConversations(
                  projectId,
                  status,
                  10,
                  projectOffset,
                  undefined,
                  moreOptions(groupedConversationListOptions)
                )
              : Promise.resolve(null),
            shouldLoadUnboundConversations
              ? agentService.listConversations(
                  projectId,
                  status,
                  10,
                  unboundOffset,
                  undefined,
                  moreOptions(unboundConversationListOptions)
                )
              : Promise.resolve(null),
          ]);
          const latestState = get();
          if (!isActiveLoadMoreConversationsRequest(requestSequence, projectId)) {
            return;
          }
          if (
            latestState.conversationListProjectId !== null &&
            latestState.conversationListProjectId !== projectId
          ) {
            finishLoadMoreConversationsRequest(requestSequence, projectId);
            set({ conversationsLoadingMore: false });
            return;
          }
          const nextProjectHasMore = response?.has_more ?? latestState.projectConversationsHasMore;
          const nextUnboundHasMore =
            unboundResponse?.has_more ?? latestState.unboundConversationsHasMore;
          const incoming = mergeUniqueConversations(
            unboundResponse?.items ?? [],
            response?.items ?? []
          );
          finishLoadMoreConversationsRequest(requestSequence, projectId);
          set({
            conversations: appendUniqueConversations(latestState.conversations, incoming),
            hasMoreConversations: nextProjectHasMore || nextUnboundHasMore,
            projectConversationsHasMore: nextProjectHasMore,
            unboundConversationsHasMore: nextUnboundHasMore,
            conversationsTotal: response?.total ?? latestState.conversationsTotal,
            conversationsNextOffset: response
              ? responseNextOffset(response, projectOffset)
              : latestState.conversationsNextOffset,
            unboundConversationsNextOffset: unboundResponse
              ? responseNextOffset(unboundResponse, unboundOffset)
              : latestState.unboundConversationsNextOffset,
            conversationListProjectId: projectId,
            conversationsLoadingMore: false,
          });
        } catch (error: unknown) {
          if (!finishLoadMoreConversationsRequest(requestSequence, projectId)) {
            return;
          }
          const err = error as {
            response?: { data?: { detail?: string | undefined } | undefined } | undefined;
            message?: string | undefined;
          };
          set({
            conversationsError: err.response?.data?.detail || 'Failed to load more conversations',
            conversationsLoadingMore: false,
          });
        }
      },

      /**
       * Create a new conversation
       *
       * @param projectId - The project ID
       * @param title - Optional title (default "New Chat")
       * @returns The created conversation
       */
      createConversation: async (
        projectId: string,
        title = 'New Chat',
        selectedAgentId = DEFAULT_GENERAL_AGENT_ID,
        workspaceId?: string | null
      ) => {
        set({ conversationsLoading: true, conversationsError: null });
        try {
          const request: CreateConversationRequest = {
            project_id: projectId,
            title,
            agent_config: { selected_agent_id: selectedAgentId },
            ...(workspaceId ? { workspace_id: workspaceId } : {}),
          };
          const conversation = await agentService.createConversation(request);
          const { conversations } = get();
          set({
            conversations: [conversation, ...conversations],
            currentConversation: conversation,
            conversationsLoading: false,
            isNewConversationPending: true, // Mark as pending to prevent URL sync effect race condition
          });
          return conversation;
        } catch (error: unknown) {
          const err = error as {
            response?: { data?: { detail?: string | undefined } | undefined } | undefined;
            message?: string | undefined;
          };
          set({
            conversationsError: err.response?.data?.detail || 'Failed to create conversation',
            conversationsLoading: false,
          });
          throw error;
        }
      },

      /**
       * Get a specific conversation
       *
       * @param conversationId - The conversation ID
       * @param projectId - The project ID
       * @returns The conversation or null if not found
       */
      getConversation: async (conversationId: string, projectId: string) => {
        set({ conversationsLoading: true, conversationsError: null });
        try {
          const conversation = await agentService.getConversation(conversationId, projectId);
          set({ currentConversation: conversation, conversationsLoading: false });
          return conversation;
        } catch (error: unknown) {
          const err = error as {
            response?: { data?: { detail?: string | undefined } | undefined } | undefined;
            message?: string | undefined;
          };
          set({
            conversationsError: err.response?.data?.detail || 'Failed to get conversation',
            conversationsLoading: false,
          });
          return null;
        }
      },

      /**
       * Delete a conversation
       *
       * @param conversationId - The conversation ID
       * @param projectId - The project ID
       */
      deleteConversation: async (conversationId: string, projectId: string) => {
        const owner = getWebOperationAvailabilityV2().owner;
        set({ conversationsLoading: true, conversationsError: null });
        try {
          await agentService.deleteConversation(conversationId, projectId);
          if (getWebOperationAvailabilityV2().owner !== owner) return;
          const { conversations, currentConversation } = get();
          set({
            conversations: conversations.filter((c) => c.id !== conversationId),
            currentConversation:
              currentConversation?.id === conversationId ? null : currentConversation,
            conversationsLoading: false,
          });
          // Note: Conversation state cleanup is handled by the main agent store
        } catch (error: unknown) {
          if (getWebOperationAvailabilityV2().owner !== owner) throw error;
          const err = error as {
            response?: { data?: { detail?: string | undefined } | undefined } | undefined;
            message?: string | undefined;
          };
          set({
            conversationsError: err.response?.data?.detail || 'Failed to delete conversation',
            conversationsLoading: false,
          });
          throw error;
        }
      },

      /**
       * Optimistically remove a conversation from the local list WITHOUT hitting the API.
       * Returns the removed conversation (or null if not found) so callers can restore it on undo.
       */
      removeConversationLocal: (conversationId: string) => {
        const removed = get().conversations.find((c) => c.id === conversationId) ?? null;
        set((state) => ({
          conversations: state.conversations.filter((c) => c.id !== conversationId),
          currentConversation:
            state.currentConversation?.id === conversationId ? null : state.currentConversation,
        }));
        return removed;
      },

      /**
       * Restore a previously removed conversation back into the local list (no API call).
       * Used by the undo flow. Keeps the list sorted by insertion order.
       */
      restoreConversationLocal: (conversation: Conversation) => {
        set((state) => {
          if (state.conversations.some((c) => c.id === conversation.id)) return state;
          return { conversations: [conversation, ...state.conversations] };
        });
      },

      renameConversation: async (conversationId: string, projectId: string, title: string) => {
        try {
          const updatedConversation = await agentService.updateConversationTitle(
            conversationId,
            projectId,
            title
          );
          set((state) => ({
            conversations: state.conversations.map((c) =>
              c.id === conversationId ? updatedConversation : c
            ),
            currentConversation:
              state.currentConversation?.id === conversationId
                ? updatedConversation
                : state.currentConversation,
          }));
        } catch (error: unknown) {
          const err = error as {
            response?: { data?: { detail?: string | undefined } | undefined } | undefined;
            message?: string | undefined;
          };
          set({
            conversationsError: err.response?.data?.detail || 'Failed to rename conversation',
          });
          throw error;
        }
      },

      /**
       * Set the current conversation
       *
       * This is a simplified version that just sets the conversation.
       * The complex state saving/restoration logic remains in the main agent store.
       *
       * @param conversation - The conversation to set as current
       */
      setCurrentConversation: (conversation: Conversation | null) => {
        set((state) => {
          // Clear pending flag when setting a conversation
          const updates = {
            currentConversation: conversation,
            isNewConversationPending: conversation ? false : state.isNewConversationPending,
          };
          return updates;
        });
      },

      /**
       * Generate a title for the current conversation
       *
       * Auto-generates a title based on the conversation content.
       */
      generateConversationTitle: async () => {
        const { currentConversation, conversations } = get();

        if (!currentConversation) {
          return;
        }

        try {
          const updatedConversation = await agentService.generateConversationTitle(
            currentConversation.id,
            currentConversation.project_id
          );

          // Update in conversations list
          const updatedList = conversations.map((conv) =>
            conv.id === updatedConversation.id ? updatedConversation : conv
          );

          set({
            currentConversation: updatedConversation,
            conversations: updatedList,
          });
        } catch (error) {
          // Log error but don't throw - title generation is best-effort
          console.error('[ConversationsStore] Failed to generate conversation title:', error);
        }
      },

      /**
       * Generate a summary for the current conversation
       *
       * Auto-generates a summary based on the conversation content.
       */
      generateConversationSummary: async () => {
        const { currentConversation, conversations } = get();

        if (!currentConversation) {
          return;
        }

        try {
          const updatedConversation = await agentService.generateConversationSummary(
            currentConversation.id,
            currentConversation.project_id
          );

          const updatedList = conversations.map((conv) =>
            conv.id === updatedConversation.id ? updatedConversation : conv
          );

          set({
            currentConversation: updatedConversation,
            conversations: updatedList,
          });
        } catch (error) {
          console.error('[ConversationsStore] Failed to generate conversation summary:', error);
        }
      },

      /**
       * Update the current conversation object
       *
       * Updates both currentConversation and the entry in conversations list.
       *
       * @param conversation - The updated conversation object
       */
      updateCurrentConversation: (conversation: Conversation) => {
        set((state) => {
          // Only update if IDs match
          if (state.currentConversation?.id !== conversation.id) {
            return {};
          }

          // Update in conversations list
          const updatedList = state.conversations.map((conv) =>
            conv.id === conversation.id ? conversation : conv
          );

          return {
            currentConversation: conversation,
            conversations: updatedList,
          };
        });
      },

      /**
       * Clear the new conversation pending flag
       *
       * This flag is used to prevent URL sync effect race conditions.
       */
      clearPendingFlag: () => {
        set({ isNewConversationPending: false });
      },

      /**
       * Reset store to initial state
       *
       * Completely resets all state in this store.
       */
      reset: () => {
        resetListConversationsRequestTracking();
        invalidateLoadMoreConversationsRequest();
        set(initialState);
      },
    }),
    {
      name: 'ConversationsStore',
      enabled: import.meta.env.DEV,
    }
  )
);

/**
 * Derived selector: Get conversations list
 */
export const useConversations = () => useConversationsStore((state) => state.conversations);

/**
 * Derived selector: Get current conversation
 */
export const useCurrentConversation = () =>
  useConversationsStore((state) => state.currentConversation);

/**
 * Derived selector: Get conversations loading state
 */
export const useConversationsLoading = () =>
  useConversationsStore((state) => state.conversationsLoading);

/**
 * Derived selector: Get conversations error
 */
export const useConversationsError = () =>
  useConversationsStore((state) => state.conversationsError);

/**
 * Derived selector: Get new conversation pending flag
 */
export const useIsNewConversationPending = () =>
  useConversationsStore((state) => state.isNewConversationPending);

/**
 * Derived selector: Has more conversations to load
 */
export const useHasMoreConversations = () =>
  useConversationsStore((state) => state.hasMoreConversations);

/**
 * Derived selector: Get conversations loading more state
 */
export const useConversationsLoadingMore = () =>
  useConversationsStore((state) => state.conversationsLoadingMore);

/**
 * Type export for store (used in tests)
 */
export type ConversationsStore = ReturnType<typeof useConversationsStore.getState>;
