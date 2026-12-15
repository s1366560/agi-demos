import { useCallback, useEffect, useMemo, useState } from 'react';
import { useShallow } from 'zustand/react/shallow';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { SessionSearchHitDto } from '@agistack/plugin-contracts/generated/SessionSearchHitDto';
import { useAgentRuntime } from './AgentRuntimeContext';
import { useSessionStore } from './sessionStore';
import { SessionSidebarList } from './SessionSidebarList';

export function useSessionNavigation(sdk: PluginUiSdk) {
  const { handleNewSession, handleRenameSession, handleUpdateSessionMeta, handleDeleteSession, selectAndHydrate } = useAgentRuntime();
  const source = useSessionStore(useShallow(s => ({
    sessions: s.sessions, sessionSummaries: s.sessionSummaries, activeSessionId: s.activeSessionId,
  })));
  const snapshot = useMemo(() => structuredClone(source), [source]);
  const search = useCallback((q: string) => {
    const params = new URLSearchParams({ q, limit: '16' });
    return sdk.routes.fetch<SessionSearchHitDto[]>(`/sessions/search?${params}`);
  }, [sdk]);
  return {
    ...snapshot, search, handleNewSession, handleRenameSession,
    handleUpdateSessionMeta, handleDeleteSession, selectAndHydrate,
  };
}

/** Session navigation stays usable without a workspace provider. */
export function SessionNavigator({ sdk }: { sdk: PluginUiSdk }) {
  const actions = useSessionNavigation(sdk);
  const [query, setQuery] = useState('');
  const [hits, setHits] = useState<SessionSearchHitDto[]>([]);
  const { search } = actions;
  useEffect(() => {
    if (!query.trim()) return;
    let current = true;
    const delay = setTimeout(() => {
      void search(query.trim()).then(rows => { if (current) setHits(rows); })
        .catch(() => { if (current) setHits([]); });
    }, 180);
    return () => { current = false; clearTimeout(delay); };
  }, [search, query]);
  return <>
    <button type="button" className="btn" onClick={() => void actions.handleNewSession()}>
      {sdk.ui.translate('shell.newSession')}
    </button>
    <input type="search" value={query} onChange={event => setQuery(event.target.value)}
      placeholder={sdk.ui.translate('shell.searchPlaceholder')} />
    <SessionSidebarList {...actions} searchQuery={query} searchHits={hits}
      onSelect={actions.selectAndHydrate} onRename={actions.handleRenameSession} onDelete={actions.handleDeleteSession} />
  </>;
}
