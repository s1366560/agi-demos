import { createContext, useContext } from 'react';
import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { ArrowLeft, FolderOpen, X } from 'lucide-react';

import { useCopy } from './shared';

import type { BotClient } from './client';
import type { BotFolder } from '@agistack/bot-contracts/generated/BotFolder';

function absolute(path: string) {
  return /^(?:\/|[A-Za-z]:[\\/]|\\\\)/.test(path);
}

export function displayFolder(path: string, root: string | undefined, copy: ReturnType<typeof useCopy>) {
  if (!path) return copy('未绑定工作区', 'No workspace');
  if (!root || absolute(path)) return path;
  if (path === '.') return root;
  const separator = root.startsWith('/') ? '/' : '\\';
  return root.replace(/[\\/]$/, '') + separator + path;
}

function folderError(copy: ReturnType<typeof useCopy>) {
  return copy('无法打开此目录。请检查路径和访问权限，或选择其他目录。',
    'Cannot open this folder. Check the path and access permissions or choose another folder.');
}

interface Props {
  list: BotClient['directories'];
  system: boolean;
  root?: string;
  choose: (path: string) => void;
}

export const FolderPicker = createContext<(() => Promise<string | null>) | undefined>(undefined);

function DirectoryPicker({ list, system, root, choose, close }: Props & {close: () => void}) {
  const copy = useCopy();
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
        <input className="text-input" aria-label={copy('目录路径', 'Folder path')}
          placeholder={copy('输入目录的绝对路径', 'Enter an absolute path')} spellCheck={false}
          value={address} onFocus={e => e.currentTarget.select()} onChange={e => reset(e.target.value)}
          onKeyDown={e => {
            if (e.key === 'Enter' && !e.nativeEvent.isComposing && address) {
              e.preventDefault();
              void open(address);
            }
          }} />
        <button className="btn sm" disabled={!address} onClick={() => void open(address)}>
          {copy('打开', 'Open')}
        </button>
      </div>}
      <div className="bot-row">
        <button className="btn ghost icon-only sm" disabled={!folder?.parent}
          aria-label={copy('上级目录', 'Parent directory')}
          onClick={() => folder?.parent && void open(folder.parent)}><ArrowLeft size={14} /></button>
        <code className="bot-cut">{folder && displayFolder(folder.path, root, copy)}</code>
        <button className="btn ghost sm" onClick={close}>{copy('取消', 'Cancel')}</button>
        <button className="btn sm" disabled={!folder} onClick={() => {
          if (folder) { choose(folder.path); close(); }
        }}>{copy('选择此目录', 'Use this folder')}</button>
      </div>
    </div>
    {failed && <p role="alert">{folderError(copy)}</p>}
    {folder?.directories.length === 0 && <p>{copy('没有子目录', 'No subfolders')}</p>}
    {folder?.directories.map(path => <button key={path} onClick={() => void open(path)} className="bot-row bot-entry">
      <FolderOpen size={14} /><span className="bot-cut">{path.split(/[\\/]/).at(-1)}</span></button>)}
  </div>;
}

export function WorkspaceFolder({workspace, ...props}: Props & {workspace: string}) {
  const copy = useCopy();
  const id = useId();
  const {system, root, list, choose} = props;
  const directory = displayFolder(workspace, root, copy);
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
    <label htmlFor={id}>{copy('工作区', 'Workspace')}</label>
    <div className="bot-row bot-workspace-choice">
      <FolderOpen size={16} aria-hidden />
      <output id={id} className="bot-text" title={directory}>{directory}</output>
      {workspace && <button className="btn ghost icon-only sm" disabled={picking} aria-label={copy('解除绑定', 'Remove workspace')}
        title={copy('解除绑定', 'Remove workspace')} onClick={() => { choose(''); browse(false); setFailed(false); }}><X size={14} /></button>}
      <button className="btn sm" disabled={picking || (!system && !root)} aria-expanded={pick ? undefined : browsing}
        onClick={() => void select()}>{copy('选择目录', 'Choose folder')}</button>
    </div>
    {failed && <p role="alert">{folderError(copy)}</p>}
    {browsing && <DirectoryPicker {...props} close={() => browse(false)} />}
    <p>{workspace
      ? copy('文件操作和沙箱命令仅限所选工作区。', 'File operations and sandboxed commands are limited to this workspace.')
      : copy('未绑定时可对话和协作，不能访问本地文件或执行命令。', 'Chat and collaboration are available without local files or commands.')}</p>
  </section>;
}
