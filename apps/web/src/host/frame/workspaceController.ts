import type { WorkspaceInfoDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceInfoDto';
import type { WorkspaceFolderDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceFolderDto';
import type { AgentPorts } from '@agistack/agent-runtime-ui/ports';
import { workspaceSnapshot, draftWorkspace, restoreWorkspace } from '@/plugins/packages/WorkspaceSnapshot';
import type { FrameChannel } from './channel';

const path = (value:unknown):value is string => typeof value === 'string' && value.length > 0 && value.length <= 8192 && !value.includes('\0');
const count = (value:unknown) => typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
function folder(f:WorkspaceFolderDto) {
  return f && path(f.path) && typeof f.name === 'string' && (f.git_branch == null || typeof f.git_branch === 'string');
}

export function validInfo(value:unknown):value is WorkspaceInfoDto {
  const info = value as WorkspaceInfoDto;
  return !!info && path(info.current_root) && (info.revision == null || count(info.revision)) &&
    Array.isArray(info.folders) && info.folders.every(folder) && Array.isArray(info.workspaces) &&
    info.workspaces.every(p=>p && path(p.primary_root) && typeof p.name === 'string' &&
      (p.workspace_id == null || path(p.workspace_id)) && Array.isArray(p.folders) && p.folders.every(folder)) &&
    Array.isArray(info.recent_workspaces) && info.recent_workspaces.every(path);
}

type Request = { method:string; args:unknown[]; finish:(error?:Error,result?:unknown)=>void };
type Workspace = NonNullable<AgentPorts['workspace']>;
const unavailable = () => Error('Workspace unavailable');
export function workspaceController(labels:(dictionary:unknown)=>void) {
  const snapshot = workspaceSnapshot();
  let post:((data:unknown)=>void)|undefined;
  let sequence = 0;
  let ready = false;
  let retired = false;
  const waiting = new Map<number,Request>();
  const invoke = <T>(method:string,...args:unknown[]) => new Promise<T>((resolve,reject)=>{
    if (retired || waiting.size >= 64) return reject(unavailable());
    const id = ++sequence;
    const timer = window.setTimeout(()=>finish(unavailable()),method === 'prepare' ? 120000 : 30000);
    function finish(error?:Error,result?:unknown) {
      window.clearTimeout(timer);
      waiting.delete(id);
      if (error) reject(error);
      else resolve(result as T);
    }
    waiting.set(id,{method,args,finish});
    if (ready) post?.({id,method,args});
  });
  const commands:Workspace = {
    ensureRoot:async()=>{
      await invoke('ensure');
      const info = snapshot.read();
      return info?.folders.length === 1 ? info.current_root : null;
    },
    draft:root=>draftWorkspace(snapshot.read(),root),
    restoreDraft:draft=>restoreWorkspace(snapshot.read(),draft),
    prepare:draft=>invoke('prepare',draft),
    files:(params,draft)=>invoke('files',params.toString(),draft),
    reload:()=>invoke('reload'),
  };
  const rescan = () => invoke<void>('rescan');
  function report(raw:unknown) {
    if (raw !== null && !validInfo(raw)) throw unavailable();
    snapshot.set(raw);
  }
  const connect:NonNullable<FrameChannel['connect']> = (send,signal)=>{
    retired = false;
    ready = false;
    post = send;
    signal.addEventListener('abort',()=>{
      if (post !== send) return;
      ready = false;
      retired = true;
      post = undefined;
      for (const request of waiting.values()) request.finish(unavailable());
      snapshot.set(null);
    },{once:true});
  };
  function receive(method:string,[id,value,error]:unknown[]) {
    if (!post) throw unavailable();
    if (method === 'ready' && !ready) {
      ready = true;
      labels(id);
      for (const [id,{method,args}] of waiting) post({id,method,args});
      return;
    }
    if (method === 'snapshot') return report(id);
    if (method === 'result' && typeof id === 'number') {
      const request = waiting.get(id);
      if (!request) return;
      if (error) return request.finish(typeof error === 'string' && error.length <= 240 ? Error(error) : unavailable());
      if (request.method === 'ensure') {
        try { report(value); } catch { return request.finish(unavailable()); }
      }
      request.finish(undefined,value);
      return;
    }
    throw unavailable();
  }
  const invalidate = (revision?:unknown) => {
    if (!count(revision) || revision === snapshot.read()?.revision) return;
    post?.({method:'refresh'});
  };
  return {snapshot,commands,rescan,connect,receive,invalidate};
}

export type WorkspaceController = ReturnType<typeof workspaceController>;
