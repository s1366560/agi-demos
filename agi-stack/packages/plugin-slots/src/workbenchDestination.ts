import { scopedPageLocation } from './pageLocation';
import { menuPath, type PackagePage, type PageTarget } from './richPage';

export function signedWorkbenchDestination(
  page: PackagePage,
  scope: { tenantId: string; projectId: string | null },
  plugin: string,
  target: PageTarget
) {
  if (!scope.tenantId || page.contributes_to || !page.targets.includes(target)) return null;
  const paths = [...new Set(page.routes.flatMap((pattern) => {
    const route = menuPath(pattern, scope);
    if (!route) return [];
    const { pathname, search } = scopedPageLocation(route, {
      tenant: scope.tenantId,
      ...(scope.projectId ? { project: scope.projectId } : { packageScope: 'tenant' }),
      businessPackage: plugin,
    });
    return pathname + (search ? '?' + search : '');
  }))];
  const path = paths[0];
  if (!path) return null;
  return {
    id: [scope.projectId || scope.tenantId, plugin, page.id].join('/'),
    label: page.title,
    path,
    paths,
  };
}
