import { createContext, useContext } from 'react';
import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { ArrowLeft, FolderOpen, X } from 'lucide-react';

import { useBotI18n, type BotTranslate } from './i18n';

import type { BotClient } from './client';
import type { BotFolder } from '@agistack/bot-contracts/generated/BotFolder';

function absolute(path: string) {
  return /^(?:\/|[A-Za-z]:[\\/]|\\\\)/.test(path);
}

export function displayFolder(path: string, root: string | undefined, bt: BotTranslate) {
  if (!path) return bt('bot.folder.noWorkspace');
  if (!root || absolute(path)) return path;
  if (path === '.') return root;
  const separator = root.startsWith('/') ? '/' : '\\';
  return root.replace(/[\\/]$/, '') + separator + path;
}

function folderError(bt: BotTranslate) {
  return bt('bot.folder.openError');
}

interface Props {
  list: BotClient['directories'];
  system: boolean;
  root?: string;
  choose: (path: string) => void;
}

export const FolderPicker = createContext<(() => Promise<string | null>) | undefined>(undefined);

function DirectoryPicker({ list, system, root, choose, close }: Props & { close: () => void }) {
  const { bt } = useBotI18n();
  const [address, setAddress] = useState('');
  const [folder, setFolder] = useState<BotFolder>();
  const [failed, setFailed] = useState(false);
  const request = useRef<AbortController>(undefined);

  // Only a successful response for the current address may be bound to the Bot.
  const reset = useCallback((path: string) => {
    request.current?.abort();
    setAddress(path);
    setFailed(false);
    setFolder(undefined);
  }, []);
  const open = useCallback(async (path: string) => {
    reset(path);
    const controller = new AbortController();
    request.current = controller;
    try {
      const result = await list(path, system ? 'system' : 'relative', controller.signal);
      if (controller.signal.aborted) return;
      setAddress(result.path);
      setFolder(result);
    } catch {
      if (!controller.signal.aborted) setFailed(true);
    }
  }, [list, reset, system]);
  useEffect(() => {
    void open('.');
    return () => request.current?.abort();
  }, [open]);
  return <div className="bot-folders">
    <div>
      {system && <div className="bot-row bot-folder-address">
        <input className="text-input" aria-label={bt('bot.folder.pathAria')}
          placeholder={bt('bot.folder.pathPlaceholder')} spellCheck={false}
          value={address} onFocus={e => e.currentTarget.select()} onChange={e => reset(e.target.value)}
          onKeyDown={e => {
            if (e.key === 'Enter' && !e.nativeEvent.isComposing && address) {
              e.preventDefault();
              void open(address);
            }
          }} />
        <button className="btn sm" disabled={!address} onClick={() => void open(address)}>
          {bt('bot.folder.open')}
        </button>
      </div>}
      <div className="bot-row">
        <button className="btn ghost icon-only sm" disabled={!folder?.parent}
          aria-label={bt('bot.folder.parentAria')}
          onClick={() => folder?.parent && void open(folder.parent)}><ArrowLeft size={14} /></button>
        <code className="bot-cut">{folder && displayFolder(folder.path, root, bt)}</code>
        <button className="btn ghost sm" onClick={close}>{bt('bot.common.cancel')}</button>
        <button className="btn sm" disabled={!folder} onClick={() => {
          if (folder) { choose(folder.path); close(); }
        }}>{bt('bot.folder.useFolder')}</button>
      </div>
    </div>
    {failed && <p role="alert">{folderError(bt)}</p>}
    {folder?.directories.length === 0 && <p>{bt('bot.folder.noSubfolders')}</p>}
    {folder?.directories.map(path => <button key={path} onClick={() => void open(path)} className="bot-row bot-entry">
      <FolderOpen size={14} /><span className="bot-cut">{path.split(/[\\/]/).at(-1)}</span></button>)}
  </div>;
}

export function WorkspaceFolder({ workspace, ...props }: Props & { workspace: string }) {
  const { bt } = useBotI18n();
  const id = useId();
  const { system, root, list, choose } = props;
  const directory = displayFolder(workspace, root, bt);
  const pickWorkspace = useContext(FolderPicker);
  const pick = system ? pickWorkspace : undefined;
  const [browsing, browse] = useState(false);
  const [picking, setPicking] = useState(false);
  const [failed, setFailed] = useState(false);
  const request = useRef<AbortController>(undefined);
  useEffect(() => () => request.current?.abort(), []);

  async function select() {
    if (!pick) return browse(!browsing);
    const controller = new AbortController();
    request.current = controller;
    setPicking(true);
    setFailed(false);
    try {
      const path = await pick();
      if (!path || controller.signal.aborted) return;
      const resolved = await list(path, 'resolve', controller.signal);
      if (!controller.signal.aborted) {
        if (absolute(resolved.path)) choose(resolved.path);
        else setFailed(true);
      }
    } catch {
      if (!controller.signal.aborted) setFailed(true);
    } finally {
      if (!controller.signal.aborted) setPicking(false);
    }
  }

  return <section className="bot-stack bot-permission">
    <label htmlFor={id}>{bt('bot.permissions.workspace')}</label>
    <div className="bot-row bot-workspace-choice">
      <FolderOpen size={16} aria-hidden />
      <output id={id} className="bot-text" title={directory}>{directory}</output>
      {workspace && <button className="btn ghost icon-only sm" disabled={picking} aria-label={bt('bot.folder.removeWorkspace')}
        title={bt('bot.folder.removeWorkspace')} onClick={() => { choose(''); browse(false); setFailed(false); }}><X size={14} /></button>}
      <button className="btn sm" disabled={picking || (!system && !root)} aria-expanded={pick ? undefined : browsing}
        onClick={() => void select()}>{bt('bot.folder.chooseFolder')}</button>
    </div>
    {failed && <p role="alert">{folderError(bt)}</p>}
    {browsing && <DirectoryPicker {...props} close={() => browse(false)} />}
    <p>{workspace ? bt('bot.folder.boundHint') : bt('bot.folder.unboundHint')}</p>
  </section>;
}
