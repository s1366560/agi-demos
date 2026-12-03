import { describe, expect, it } from 'vitest';
import { signedWorkbenchDestination } from '../../../../agi-stack/packages/plugin-slots/src/workbenchDestination';
const scope = { tenantId: 't', projectId: 'p' };
const page = {
  id: 'chat',
  title: 'Chat',
  targets: ['web', 'desktop-renderer'] as const,
  routes: ['/tenant/:tenantId/project/:projectId/chat', '/tenant/:tenantId/project/:projectId/chat/:id'],
};
describe('signed workbench destinations', () => {
  it('projects identical scoped destinations for Web and Electron', () => {
    const web = signedWorkbenchDestination(page, scope, 'fixture.package', 'web');
    expect(web).toEqual(signedWorkbenchDestination(page, scope, 'fixture.package', 'desktop-renderer'));
    expect(web?.paths).toHaveLength(1);
    expect(web?.path).toContain('project=p');
    expect(web?.path).toContain('businessPackage=fixture.package');
  });
  it('does not expose attached-only, wrong-target, or unscoped project pages', () => {
    expect(signedWorkbenchDestination({ ...page, contributes_to: 'host/pane@1' }, scope, 'fixture.package', 'web')).toBeNull();
    expect(signedWorkbenchDestination({ ...page, targets: ['web'] }, scope, 'fixture.package', 'desktop-renderer')).toBeNull();
    expect(signedWorkbenchDestination(page, { ...scope, projectId: null }, 'fixture.package', 'web')).toBeNull();
  });
});
