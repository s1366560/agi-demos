import type { CreateDirectoryRequest } from '@/generated/CreateDirectoryRequest';
import type { SwitchWorkspaceResponse } from '@/generated/SwitchWorkspaceResponse';
import type { WorkspaceFolderDto } from '@/generated/WorkspaceFolderDto';
import type { WorkspaceInfoDto } from '@/generated/WorkspaceInfoDto';
import type { WorkspaceProfileDto } from '@/generated/WorkspaceProfileDto';

export function folderBasename(path: string): string {
  const clean = path.replace(/[\\/]+$/, '');
  if (!clean) return '/';
  const parts = clean.split(/[\\/]/);
  return parts[parts.length - 1] || clean || '/';
}

/**
 * Normalize a `WorkspaceInfoDto` or `SwitchWorkspaceResponse` so `folders` and
 * `workspaces` are always populated even when older servers or tests return only
 * `current_root` and `recent_workspaces`.
 */
export function normalizeWorkspaceInfo(
  raw: Pick<WorkspaceInfoDto, 'current_root' | 'recent_workspaces'> &
    Partial<Pick<WorkspaceInfoDto, 'folders' | 'workspaces' | 'workspace_id' | 'revision'>>,
): WorkspaceInfoDto {
  const folders: WorkspaceFolderDto[] =
    raw.folders && raw.folders.length > 0
      ? raw.folders
      : raw.current_root
        ? [
            {
              path: raw.current_root,
              name: folderBasename(raw.current_root),
              is_primary: true,
            },
          ]
        : [];

  const recent = raw.recent_workspaces ?? [];
  const workspaces: WorkspaceProfileDto[] =
    raw.workspaces && raw.workspaces.length > 0
      ? raw.workspaces
      : (() => {
          const keys: string[] = [];
          if (raw.current_root) keys.push(raw.current_root);
          for (const r of recent) {
            if (r && !keys.includes(r)) keys.push(r);
          }
          return keys.map((key) => ({
            primary_root: key,
            name: folderBasename(key),
            folders:
              key === raw.current_root
                ? folders
                : [{ path: key, name: folderBasename(key), is_primary: true }],
          }));
        })();

  return {
    current_root: raw.current_root,
    workspace_id: raw.workspace_id,
    revision: raw.revision,
    folders,
    recent_workspaces: recent,
    workspaces,
  };
}

export function workspaceInfoFromSwitch(res: SwitchWorkspaceResponse): WorkspaceInfoDto {
  return normalizeWorkspaceInfo(res);
}

// An explicit root pins the Agent to one directory. Null lets the Host bind
// an implicit session to its authorized multi-folder workspace.
export function defaultSessionWorkspaceRoot(info: WorkspaceInfoDto | null): string | null {
  return (info?.folders?.length ?? 0) > 1 ? null : info?.current_root ?? null;
}

export function getActiveWorkspaceFolders(info: WorkspaceInfoDto | null): WorkspaceFolderDto[] {
  if (!info) return [];
  return normalizeWorkspaceInfo(info).folders;
}

export function getWorkspaceProfileFolders(
  info: WorkspaceInfoDto | null,
  workspaceRoot: string,
): WorkspaceFolderDto[] {
  if (!info) return [];
  const norm = normalizeWorkspaceInfo(info);
  const found = norm.workspaces.find((w) => w.primary_root === workspaceRoot);
  if (found && found.folders.length > 0) return found.folders;
  if (workspaceRoot === norm.current_root) return norm.folders;
  return [{ path: workspaceRoot, name: folderBasename(workspaceRoot), is_primary: true }];
}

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
