import { workspaceScope } from '@agistack/dev-workspace-ui/runtime';
import type { RightbarOpen } from '@agistack/plugin-ui-sdk';

export function changesTab(path?: string): RightbarOpen {
  return { entryId: 'agistack.deliverables:changes', params: path ? { path } : undefined };
}

export function fileResource(source: typeof workspaceScope | undefined, path: string, line?: number, folderRoot?: string) {
  return (source?.fileResource ?? workspaceScope.fileResource)(path, line, folderRoot);
}
