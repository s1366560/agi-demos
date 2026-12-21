import { createContext, useCallback, useContext, useLayoutEffect, useRef, useState, useSyncExternalStore, type ReactNode } from 'react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { getActiveWorkspaceFolders } from './workspaceUtils';
import type { WorkspaceStore } from './workspaceStore';
import { useFeedbackCopy, useWorkspaceNotice } from './feedback';

type TerminalFailure = 'start' | 'end' | 'terminal' | 'offline';
type TerminalIssue = { session:string|null; failure:TerminalFailure };
type Health = {
  terminal: (issue?:TerminalIssue) => void;
  sidebar: (visible:boolean) => void;
  review: () => void;
  refresh: () => void;
  notify: () => void;
  check: boolean;
  unavailable: boolean;
};
const Context = createContext<Health | null>(null);
export const useWorkspaceHealth = () => useContext(Context);

export function WorkspaceHealth({sdk, store, refresh, children}: {
  sdk:PluginUiSdk; store:WorkspaceStore; refresh:()=>Promise<unknown>; children:ReactNode;
}) {
  const copy = useFeedbackCopy();
  const epoch = store(state=>state.epoch);
  const info = store(state=>state.workspaceInfo);
  const unavailable = store(state=>state.unavailable);
  const check = store(state=>state.check);
  const [sidebar, setSidebar] = useState(false);
  const [reviewOwner, setReviewOwner] = useState<PluginUiSdk>();
  const reviewing = reviewOwner === sdk;
  const [terminal, setTerminal] = useState<TerminalIssue & {owner:PluginUiSdk}>();
  const reportTerminal = useCallback((issue?:TerminalIssue) => {
    setTerminal(issue && {...issue, owner:sdk});
  }, [sdk]);
  const session = useSyncExternalStore(sdk.scope.subscribe, () => sdk.scope.getSnapshot().sessionId);
  const terminalView = sdk.pluginId + ':terminal';
  const failure = terminal?.owner === sdk && terminal.session === session ? terminal.failure : undefined;
  useLayoutEffect(() => {
    if (terminal && !failure) setTerminal(undefined);
  }, [terminal, failure]);
  useWorkspaceNotice(sdk, 'terminal-page', failure && copy[failure], false, copy.focus,
    () => sdk.ui.navigate(terminalView), session, terminalView);
  const [loading, setLoading] = useState(false);
  const dialog = useRef<HTMLDialogElement>(null);
  const read = async () => {
    if (loading) return;
    setLoading(true);
    try { await refresh(); } finally { setLoading(false); }
  };
  const review = () => { setReviewOwner(sdk); void read(); };
  useWorkspaceNotice(sdk,'workspace',check ? copy.check : unavailable ? copy.load : undefined,
    reviewing || sidebar,check ? copy.review : copy.retry,check ? review : read);
  useLayoutEffect(() => {
    const node = dialog.current;
    if (!node || !reviewing) return;
    if (node.showModal) node.showModal();
    else node.open = true;
    return () => node.close?.();
  }, [reviewing]);
  const close = () => setReviewOwner(undefined);
  return <Context.Provider value={{terminal:reportTerminal,sidebar:setSidebar,review,refresh:read,check,unavailable,
    notify:() => { if (epoch === store.getState().epoch) store.getState().setCheck(true); }}}>
    {children}
    {reviewing && <dialog className="ws-review" ref={dialog} aria-label={copy.review}
      onCancel={e=>{e.preventDefault();close();}}>
      <strong>{copy.review}</strong>
      <p>{copy.check}</p>
      {loading ? <p role="status">{copy.retry}…</p> : info ? <ul>
        {getActiveWorkspaceFolders(info).map(folder => <li key={folder.path}>{folder.name}</li>)}
      </ul> : <p role="alert">{copy.load}</p>}
      <footer>
        <button type="button" className="btn ghost sm" onClick={close}>{copy.close}</button>
        <button type="button" className="btn sm" disabled={loading} onClick={read}>{copy.retry}</button>
        <button type="button" className="btn primary sm" disabled={!info || loading} onClick={()=>{
          store.getState().setCheck(false);
          close();
        }}>{copy.checked}</button>
      </footer>
    </dialog>}
  </Context.Provider>;
}

export function WorkspaceSidebarIssue() {
  const state = useWorkspaceHealth();
  const register = state?.sidebar;
  const copy = useFeedbackCopy();
  useLayoutEffect(()=>{
    register?.(true);
    return ()=>register?.(false);
  },[register]);
  if (!state || (!state.check && !state.unavailable)) return null;
  return <div role="status" className="ws-inline-issue">
    <span>{state.check ? copy.check : copy.load}</span>
    <button type="button" className="btn sm" onClick={state.check ? state.review : state.refresh}>
      {state.check ? copy.review : copy.retry}
    </button>
  </div>;
}
