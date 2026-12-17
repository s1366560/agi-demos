import { useSessionStore } from './sessionStore';

/** Only the Host's detached projection adapter needs this read-only source. */
export const activeSession = {
  subscribe: (listener: () => void) => useSessionStore.subscribe(listener),
  getWorkspaceSummary() {
    const {activeSessionId, sessionSummaries} = useSessionStore.getState();
    return activeSessionId ? sessionSummaries[activeSessionId] : undefined;
  },
  getSnapshot() {
    const { activeSessionId, snapshotsBySession } = useSessionStore.getState();
    const snapshot = activeSessionId ? snapshotsBySession[activeSessionId] : undefined;
    return {
      sessionId: activeSessionId,
      projections: snapshot?.plugin_projections,
      teamTasks: snapshot?.team_tasks,
    };
  },
};
