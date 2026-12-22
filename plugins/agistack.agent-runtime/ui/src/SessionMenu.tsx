import { useState } from 'react';
import { Archive, ArchiveRestore, Pencil, Pin, PinOff, Trash2 } from 'lucide-react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { useSessionStore } from './sessionStore';
import { useAgentRuntime } from './AgentRuntimeContext';
import { ActionPopover } from './ActionPopover';

type MenuActions = Pick<ReturnType<typeof useAgentRuntime>,
  'handleUpdateSessionMeta'|'handleDeleteSession'|'handleRenameSession'>;
export function SessionActions({ id, close, actions, snapshot }: {
  id:string; close:()=>void; actions?:MenuActions;
  snapshot?:import('@agistack/plugin-contracts/generated/SessionSummaryDto').SessionSummaryDto;
}) {
  const { t } = useI18n();
  const runtime = useAgentRuntime();
  const { handleUpdateSessionMeta, handleDeleteSession, handleRenameSession } = actions ?? runtime;
  const summary = useSessionStore(s => snapshot ?? s.sessionSummaries[id]);
  const [action, setAction] = useState<'rename' | 'delete'>();
  const [title, setTitle] = useState(summary?.title ?? '');
  const archived = summary?.archived;
  const pinned = summary?.pinned;

  if (action === 'rename') {
    return <form onSubmit={e => {
      e.preventDefault();
      if (!title.trim()) return;
      close();
      void handleRenameSession(id, title.trim());
    }}>
      <input aria-label={t('session.rename')} className="text-input" autoFocus
        value={title} onChange={e => setTitle(e.target.value)} />
      <button type="submit" className="btn sm primary" disabled={!title.trim()}>{t('common.save')}</button>
      <button type="button" className="btn sm" onClick={close}>{t('common.cancel')}</button>
    </form>;
  }
  if (action === 'delete') {
    return <>
      <p>{t('session.confirmDelete', { name: summary?.title || id })}</p>
      <button type="button" autoFocus onClick={close}>{t('common.cancel')}</button>
      <button type="button" className="destructive" onClick={() => {
        close();
        void handleDeleteSession(id);
      }}><Trash2 size={14} />{t('common.delete')}</button>
    </>;
  }
  return <>
    {!archived && <button type="button" onClick={() => {
      close();
      void handleUpdateSessionMeta(id, { pinned: !pinned });
    }}>
      {pinned ? <PinOff size={14} /> : <Pin size={14} />}{t(pinned ? 'session.unpin' : 'session.pin')}
    </button>}
    <button type="button" onClick={() => setAction('rename')}><Pencil size={14} />{t('common.rename')}</button>
    <button type="button" onClick={() => {
      close();
      void handleUpdateSessionMeta(id, { archived: !archived });
    }}>
      {archived ? <ArchiveRestore size={14} /> : <Archive size={14} />}
      {t(archived ? 'session.unarchive' : 'session.archive')}
    </button>
    <button type="button" className="destructive" onClick={() => setAction('delete')}>
      <Trash2 size={14} />{t('common.delete')}
    </button>
  </>;
}

export function SessionMenu({ id }: { id: string }) {
  const { t } = useI18n();
  const name = useSessionStore(s => s.sessionSummaries[id]?.title || id);
  // The workspace tree can embed this menu inside its own CSS scope.
  return <div data-plugin="agistack.agent-runtime" style={{ display: 'contents' }}>
    <ActionPopover label={t('session.manage', { name })}>
      {close => <SessionActions id={id} close={close} />}
    </ActionPopover>
  </div>;
}
