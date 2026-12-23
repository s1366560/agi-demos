import { useEffect, type ContextType, type PropsWithChildren } from 'react';
import type { PluginUiSdk, RecoveryStore } from '@agistack/plugin-ui-sdk';
import { PageActions, RecoveryProvider } from './recovery';
import { useStatus } from './BotHeaderAction';

type Page = NonNullable<ContextType<typeof PageActions>> & {
  recovery:(scope:string)=>RecoveryStore;
  indicator:(unread:number|null,pending:number|null)=>void;
  modal:(visible:boolean)=>void;
};

// The observer and the interactive workspace use one SDK and one notification
// registry. Only the counters travel back to the independent header document.
export function StandaloneProvider({sdk,page,children}:PropsWithChildren<{sdk:PluginUiSdk;page:Page}>) {
  const status = useStatus(sdk,true);
  useEffect(()=>{
    page.indicator(status?.unread ?? null,status?.pending_approvals ?? null);
  },[page,status]);
  useEffect(()=>{
    const modal = () => page.modal(!!document.querySelector('dialog[open], [role="dialog"][aria-modal="true"]'));
    modal();
    document.addEventListener('bot-modal-change',modal);
    return ()=>document.removeEventListener('bot-modal-change',modal);
  },[page]);
  return <PageActions.Provider value={page}>
    <RecoveryProvider value={page.recovery}>{children}</RecoveryProvider>
  </PageActions.Provider>;
}
