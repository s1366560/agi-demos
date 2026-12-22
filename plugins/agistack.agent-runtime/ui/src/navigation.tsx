import { useCallback, useEffect, useMemo, useState } from 'react';
import { Search } from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { SessionSearchHitDto } from '@agistack/plugin-contracts/generated/SessionSearchHitDto';
import { useAgentRuntime } from './AgentRuntimeContext';
import { useSessionStore } from './sessionStore';
import { SessionMenu } from './SessionMenu';
import { SessionSidebarList } from './SessionSidebarList';

export function useSessionNavigation(sdk: PluginUiSdk) {
  const { handleNewSession, selectAndHydrate } = useAgentRuntime();
  const source = useSessionStore(useShallow(s => ({
    sessions: s.sessions, sessionSummaries: s.sessionSummaries, activeSessionId: s.activeSessionId,
  })));
  const snapshot = useMemo(() => structuredClone(source), [source]);
  const sessionStatusById = useSessionStore(useShallow(s => s.sessionStatusById));
  const search = useCallback((q: string) => {
    const params = new URLSearchParams({ q, limit: '16' });
    return sdk.routes.fetch<SessionSearchHitDto[]>(`/sessions/search?${params}`);
  }, [sdk]);
  return {
    ...snapshot, sessionStatusById, search, handleNewSession, SessionMenu, selectAndHydrate,
  };
}

/** Session navigation stays usable without a workspace provider. */
export function SessionNavigator({ sdk, actions, openChat }: {
  sdk: PluginUiSdk;
  actions: ReturnType<typeof useSessionNavigation>;
  openChat: () => void;
}) {
  const [query, setQuery] = useState('');
  const [hits, setHits] = useState<SessionSearchHitDto[]>([]);
  const { search } = actions;
  useEffect(() => {
    setHits([]);
    if (!query.trim()) return;
    let current = true;
    const delay = setTimeout(() => {
      void search(query.trim()).then(rows => { if (current) setHits(rows); })
        .catch(() => { if (current) setHits([]); });
    }, 180);
    return () => { current = false; clearTimeout(delay); };
  }, [search, query]);
  const searchLabel = sdk.ui.translate('shell.searchPlaceholder');
  return <div className="session-navigator">
    <button type="button" className="btn" onClick={() => void actions.handleNewSession()}>
      {sdk.ui.translate('shell.newSession')}
    </button>
    <div className="sidebar-search">
      <Search size={13} aria-hidden="true" className="sidebar-search-icon" />
      <input className="text-input sidebar-search-input" type="search"
        value={query} onChange={event => setQuery(event.target.value)}
        aria-label={searchLabel} placeholder={searchLabel} />
    </div>
    <SessionSidebarList {...actions} searchQuery={query} searchHits={hits}
      onSelect={id => { void actions.selectAndHydrate(id); openChat(); }} />
  </div>;
}
