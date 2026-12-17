import type { WorkspaceClient } from './workspaceClient';
import { workspaceInfoFromSwitch } from './workspaceUtils';

type Options = {revision?:number} & (
  | { mode: 'workspace' }
  | { mode: 'add-folder'; root?: string; mounted?: ReadonlySet<string> }
);

/** Commit the whole staged set against the revision the user saw. */
export async function commitWorkspaceSelection(
  client: WorkspaceClient,
  paths: readonly string[],
  options: Options,
) {
  const unique = new Set(paths.map(path => path.trim()).filter(Boolean));
  const version = options.revision == null ? {} : {revision:options.revision};
  if (options.mode === 'add-folder') {
    const mounted = options.mounted ?? new Set(options.root ? [options.root] : []);
    for (const path of mounted) unique.delete(path);
    if (!unique.size) return null;
    if (!mounted.size) throw new Error('Workspace is not ready');
    const info = await client.updateWorkspaceFolders({
      ...version, workspace_root: options.root, folders:[...mounted,...unique],
    });
    return {switched:null, info};
  }
  const folders = Array.from(unique);
  if (!folders.length) return null;
  const switched = await client.switchWorkspace({
    ...version, path: folders[0], folders: folders.length > 1 ? folders : undefined,
  });
  return { switched, info: workspaceInfoFromSwitch(switched) };
}
