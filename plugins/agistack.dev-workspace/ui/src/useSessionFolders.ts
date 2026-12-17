import { useMemo } from 'react';
import { useWorkspacePorts } from './ports';
import { useWorkspaceStore } from './activeWorkspace';
import { folderBasename } from './workspaceUtils';

/** Keep the pinned view separate from the registry used by settings and the picker. */
export function useSessionFolders(sessionId?: string | null) {
  const active = useWorkspaceStore(s => s.workspaceInfo);
  const {sessionWorkspace: session} = useWorkspacePorts();
  return useMemo(() => {
    if (!session || session.session_id !== sessionId || !session.workspace_root) {
      return {workspaceInfo:active, pinned:false};
    }
    const binding = session.workspace_binding;
    const paths = binding?.folders ?? [{path:session.workspace_root,branch:null}];
    const folders = paths.map(({path,branch}, index) => {
      const name = folderBasename(path);
      const repeated = paths.some((other,i)=>i !== index && folderBasename(other.path) === name);
      return {path, name:repeated ? path : name, is_primary:!index, git_branch:branch ?? undefined};
    });
    return {pinned:true, workspaceInfo:{
      workspace_id:binding?.workspace_id, revision:active?.revision,
      current_root:session.workspace_root, folders, recent_workspaces:[], workspaces:[],
    }};
  },[active, session, sessionId]);
}
