import { describe, expect, it } from 'vitest';
import { tenantLanding } from '../../../../agi-stack/packages/plugin-slots/src/tenantLanding';

describe('tenant overview landing', () => {
  const signedOverview = '/tenant/t/overview?packageScope=tenant&businessPackage=example.overview';
  it('uses a signed overview in the current tenant', () => {
    expect(tenantLanding('t', [{ enabled: true, addresses: [signedOverview] }])).toBe(signedOverview);
  });

  it('falls back without an enabled tenant overview', () => {
    expect(tenantLanding('t', [
      { enabled: false, addresses: [signedOverview] },
      { enabled: true, projectId: 'p', addresses: [signedOverview] },
      { enabled: true, addresses: ['/tenant/other/overview'] },
    ])).toBe('/tenant/t/projects');
  });
});
