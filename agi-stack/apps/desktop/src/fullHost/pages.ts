import { useCallback, useMemo, useState } from 'react';
import {
  usePackageCatalog,
  type CatalogRelease,
} from '../../../../packages/plugin-marketplace-ui/src/usePackageCatalog';
import { menuPath, type PackagePage } from '../../../../packages/plugin-slots/src/richPage';
import { transport } from '../packageHost/transport';
import { selectInstalledPage } from './workbenchModel';

export type InstalledPage = {
  enabled: boolean;
  digest: string;
  commands: readonly string[];
  projectId: string | null;
  pluginId: string;
  page: PackagePage;
  path: string | null;
};
export function matchPage(entries: readonly InstalledPage[], tenantId: string, address: string) {
  return selectInstalledPage(entries, tenantId, address);
}
function installedPages(
  items: CatalogRelease[],
  tenantId: string,
  projectId: string | null,
): InstalledPage[] {
  return items.flatMap((release) => {
    if (!release.actual_digest || !['enabled', 'failed'].includes(release.status)) return [];
    return (release.pages ?? [])
      .filter((page) => page.targets.includes('desktop-renderer') && page.routes.length > 0)
      .map((page) => {
        const paths = page.routes.map((route) => menuPath(route, { tenantId, projectId }));
        return {
          enabled: release.status === 'enabled',
          digest: release.actual_digest!,
          projectId,
          pluginId: release.plugin_id,
          commands: release.commands ?? [],
          page,
          path: paths.find((path) => path?.startsWith('/tenant/')) || paths.find(Boolean) || null,
        };
      });
  });
}

export function useInstalledPages(
  tenantId: string,
  projectId: string | null,
  authorityKey?: string,
) {
  const [revision, setRevision] = useState(0);
  const refresh = useCallback(() => setRevision((value) => value + 1), []);
  const project = usePackageCatalog(
    transport,
    projectId ? tenantId : '',
    projectId,
    revision,
    authorityKey,
  );
  const tenant = usePackageCatalog(transport, tenantId, null, revision, authorityKey);
  const entries = useMemo(
    () => [
      ...installedPages(project.items, tenantId, projectId),
      ...installedPages(tenant.items, tenantId, null),
    ],
    [project.items, tenant.items, tenantId, projectId],
  );
  return {
    entries,
    loading:
      !!tenantId &&
      ((!tenant.loaded && !tenant.error) || (!!projectId && !project.loaded && !project.error)),
    error: [project.error, tenant.error].filter(Boolean).join('\n') || null,
    refresh,
  };
}
