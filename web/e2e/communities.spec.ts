import type { Page } from '@playwright/test';

import { test, expect } from './base';

function communitiesGuest(page: Page) {
  return page.frameLocator('iframe[data-page-ready="true"]').frameLocator('iframe');
}

async function expectCommunitiesPageReady(page: Page): Promise<void> {
  const guest = communitiesGuest(page);
  await expect(guest.getByTestId('communities-list-root')).toBeVisible({ timeout: 10000 });
  await expect(guest.getByText(/Showing .* communities|No communities found/i).first()).toBeVisible({
    timeout: 10000,
  });
}

test.describe('Communities Management', () => {
  let projectName: string;
  let projectId: string;
  let tenantId: string;

  async function openCommunitiesPage(page: Page): Promise<void> {
    await page.goto(`/tenant/${tenantId}/project/${projectId}/communities`);
    await communitiesGuest(page).getByRole('heading', { name: 'Communities', exact: true }).waitFor();
  }

  test.beforeEach(async ({ page, request }) => {
    // Set Chinese locale
    await page.goto('http://localhost:3000');
    await page.evaluate(() => {
      localStorage.setItem('i18nextLng', 'en-US');
    });

    // Login
    await page.goto('/login');
    await expect(page.getByTestId('email-input')).toBeVisible();
    await expect(page.getByTestId('password-input')).toBeVisible();
    await page.getByTestId('email-input').fill('admin@memstack.ai');
    await page.getByTestId('password-input').fill('adminpassword');
    await page.getByRole('button', { name: /Sign In|登录/i }).click();

    // Wait for login to complete and redirect
    await page.waitForURL(
      (url) => {
        return !url.pathname.includes('/login');
      },
      { timeout: 10000 }
    );

    // Create project via API for stability
    projectName = `Communities Test ${Date.now()}`;
    const apiBase = 'http://localhost:8000/api/v1';
    const form = new URLSearchParams();
    form.append('username', 'admin@memstack.ai');
    form.append('password', 'adminpassword');
    const tokenResp = await request.post(`${apiBase}/auth/token`, {
      headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
      data: form.toString(),
    });
    const tokenJson = await tokenResp.json();
    const authHeaders = { Authorization: `Bearer ${tokenJson.access_token}` };
    const tenantsResp = await request.get(`${apiBase}/tenants/`, { headers: authHeaders });
    const tenantsJson = await tenantsResp.json();
    tenantId = tenantsJson.tenants?.[0]?.id || tenantsJson[0]?.id;
    const createResp = await request.post(`${apiBase}/projects/`, {
      headers: { ...authHeaders, 'Content-Type': 'application/json' },
      data: {
        name: projectName,
        description: 'E2E Communities',
        tenant_id: tenantId,
        is_public: false,
      },
    });
    const projectJson = await createResp.json();
    projectId = projectJson.project?.id ?? projectJson.id;
    await page.goto(`/tenant/${tenantId}/project/${projectId}`);

  });

  test('shows the signed communities list', async ({ page }) => {
    await openCommunitiesPage(page);
    await expectCommunitiesPageReady(page);
    const guest = communitiesGuest(page);
    await expect(guest.getByRole('heading', { name: 'Communities', exact: true })).toBeVisible();
  });

  test('refreshes the signed communities list', async ({ page }) => {
    await openCommunitiesPage(page);
    const guest = communitiesGuest(page);
    await expect(guest.getByRole('button', { name: /^Refresh$/i })).toBeVisible();
    await guest.getByRole('button', { name: /^Refresh$/i }).click();
    await expect(guest.getByRole('heading', { name: 'Communities', exact: true })).toBeVisible();
  });
});
