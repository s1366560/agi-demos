import type { WorkspaceClient } from './workspaceClient';
import { workspaceInfoFromSwitch } from './workspaceUtils';

type Options =
  | { mode: 'workspace' }
  | { mode: 'add-folder'; root?: string; mounted?: ReadonlySet<string> };

/** A multi-select open is one switch. Adding folders must use each preceding revision. */
export async function commitWorkspaceSelection(
  client: WorkspaceClient,
  paths: readonly string[],
  options: Options,
) {
  const unique = new Set(paths.map(path => path.trim()).filter(Boolean));
  if (options.mode === 'add-folder') {
    for (const path of options.mounted ?? []) unique.delete(path);
  }
  const folders = Array.from(unique);
  if (!folders.length) return null;
  if (options.mode === 'workspace') {
    const switched = await client.switchWorkspace({
      path: folders[0], folders: folders.length > 1 ? folders : undefined,
    });
    return { switched, info: workspaceInfoFromSwitch(switched) };
  }

  let info;
  for (const path of folders) {
    info = await client.addWorkspaceFolder({
      path, workspace_root: options.root, make_primary: false,
    });
  }
  return info ? { switched: null, info } : null;
}
