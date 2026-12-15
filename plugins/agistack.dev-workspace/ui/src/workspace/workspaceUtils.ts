import type { CreateDirectoryRequest } from '@agistack/dev-workspace-contracts/generated/CreateDirectoryRequest';
import type { WorkspaceInfoDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceInfoDto';

export {
  folderBasename, defaultSessionWorkspaceRoot, normalizeWorkspaceInfo,
  getActiveWorkspaceFolders, getWorkspaceProfileFolders, workspaceInfoFromSwitch,
} from '../workspaceUtils';

export function formatShortPath(path: string, homePath: string | null): string {
  if (!path) return '';
  const normalized = path.replace(/\\/g, '/');
  if (homePath) {
    const cleanHome = homePath.replace(/\\/g, '/').replace(/\/+$/, '');
    if (normalized === cleanHome) return '~';
    if (normalized.startsWith(`${cleanHome}/`)) {
      return `~${normalized.slice(cleanHome.length)}`;
    }
  }
  return normalized;
}

export function buildBreadcrumbs(
  path: string,
  homePath: string | null,
): { label: string; fullPath: string }[] {
  if (!path) return [];
  const normalized = path.replace(/\\/g, '/');
  if (homePath && normalized.startsWith(homePath.replace(/\\/g, '/'))) {
    const cleanHome = homePath.replace(/\\/g, '/').replace(/\/+$/, '');
    const rest = normalized.slice(cleanHome.length).replace(/^\/+/, '');
    const crumbs: { label: string; fullPath: string }[] = [{ label: '~', fullPath: cleanHome }];
    if (rest) {
      let acc = cleanHome;
      for (const seg of rest.split('/')) {
        if (!seg) continue;
        acc = `${acc}/${seg}`;
        crumbs.push({ label: seg, fullPath: acc });
      }
    }
    return crumbs;
  }
  const parts = normalized.split('/').filter(Boolean);
  const crumbs: { label: string; fullPath: string }[] = [{ label: '/', fullPath: '/' }];
  let acc = '';
  for (const seg of parts) {
    acc = `${acc}/${seg}`;
    crumbs.push({ label: seg, fullPath: acc });
  }
  return crumbs;
}

// Resolve nested mounts to the most specific granted root before creating a directory.
export function directoryRequest(
  scope: WorkspaceInfoDto | null,
  parent: string,
  name: string,
): CreateDirectoryRequest {
  const folder = scope?.folders
    .map(({ path }) => path)
    .filter((root) => parent === root || parent.startsWith(root + '/'))
    .sort((a, b) => b.length - a.length)[0];
  return {
    parent: folder ? parent.slice(folder.length + 1) || '.' : parent,
    folder_root: folder,
    picker: folder ? undefined : true,
    revision: scope?.revision,
    name,
  };
}
