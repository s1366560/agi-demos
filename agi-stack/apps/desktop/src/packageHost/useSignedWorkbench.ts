import { useSyncExternalStore } from 'react';
import {
  usePackageCatalog,
  type CatalogRelease,
} from '../../../../packages/plugin-marketplace-ui/src/usePackageCatalog';

import { splitPageLocation } from '../../../../packages/plugin-slots/src/pageLocation';
import { routeRank } from '../../../../packages/plugin-slots/src/richPage';
import { transport } from './transport';

const locationHash = () => window.location.hash;
function subscribe(listener: () => void) {
  window.addEventListener('hashchange', listener);
  return () => window.removeEventListener('hashchange', listener);
}

type SignedRoute = { projectId: string | null; pluginId: string; rank: string };
export type SignedWorkbench =
  | { kind: 'market' }
  | { kind: 'page'; route: SignedRoute; address: string };

function matchInstalledPage(
  items: CatalogRelease[],
  tenantId: string,
  projectId: string | null,
  pathname: string,
) {
  let match: SignedRoute | null = null;
  for (const release of items) {
    if (!release.actual_digest || !['enabled', 'failed'].includes(release.status)) continue;
    for (const page of release.pages ?? []) {
      if (!page.workbench || !page.targets.includes('desktop-renderer')) continue;
      for (const path of page.routes) {
        const rank = routeRank(path, pathname, { tenantId, projectId });
        if (rank !== null && (!match || rank > match.rank))
          match = { projectId, pluginId: release.plugin_id, rank };
      }
    }
  }
  return match;
}

/** Legacy deep links and marketplace launches resolve against the same installed page declarations. */
export function useSignedWorkbench(
  tenant: string,
  project: string | null,
  principal: string | undefined,
): SignedWorkbench | null {
  const address = useSyncExternalStore(subscribe, locationHash).slice(1);
  const { pathname } = splitPageLocation(address);
  const tenantBase = '/tenant/' + encodeURIComponent(tenant);
  const market = Boolean(tenant) && pathname === tenantBase + '/plugins';
  const tenantPath = pathname.startsWith(tenantBase + '/');
  const projectPath = Boolean(
    project &&
    (pathname.startsWith('/project/' + encodeURIComponent(project) + '/') ||
      pathname.startsWith(tenantBase + '/project/' + encodeURIComponent(project) + '/')),
  );
  const candidate = Boolean(tenant && principal && !market && (projectPath || tenantPath));
  const tenantCatalog = usePackageCatalog(
    transport,
    candidate && !projectPath ? tenant : '',
    null,
    0,
    principal,
  );
  const projectCatalog = usePackageCatalog(
    transport,
    candidate && project ? tenant : '',
    project,
    0,
    principal,
  );
  if (market) return { kind: 'market' };
  if (!candidate) return null;
  const tenantRoute = matchInstalledPage(tenantCatalog.items, tenant, null, pathname);
  const projectRoute = matchInstalledPage(projectCatalog.items, tenant, project, pathname);
  const route =
    projectRoute && (!tenantRoute || projectRoute.rank > tenantRoute.rank)
      ? projectRoute
      : tenantRoute;
  return route ? { kind: 'page', route, address } : null;
}
