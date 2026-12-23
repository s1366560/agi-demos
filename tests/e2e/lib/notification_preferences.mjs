import assert from 'node:assert/strict';
import { waitUntil } from './env.mjs';
import { localId } from './local_market.mjs';

const preferences = '/api/v1/auth/me/notification-preferences';
const title = 'Signed plugin reminder';

export async function exerciseSignedNotice(page, revision, allowed) {
  const button = await waitUntil(async () => {
    for (const frame of page.frames()) {
      const candidate = frame.getByTestId('local-market-active').filter({ hasText: 'Revision ' + revision });
      if (await candidate.isVisible()) return candidate;
    }
  }, { label: 'live signed plugin revision ' + revision });
  await button.click();
  const bell = page.locator('.host-bell:visible');
  if (allowed) await bell.locator('.host-bell-dot').waitFor();
  assert.equal(await page.locator('.host-banner-strip, .host-feedback').count(), 0);
  await bell.click();
  const panel = page.locator('dialog.host-notifications');
  await panel.waitFor();
  const notice = panel.getByText(title, { exact: true });
  if (allowed) await notice.waitFor();
  assert.equal(await notice.count(), Number(allowed));
  await page.keyboard.press('Escape');
  await panel.waitFor({ state: 'detached' });
}

export async function openPreferences(page, enabled, granted = true) {
  await page.getByTestId('nav-host:settings').click();
  await page.getByTestId('settings-cat-notifications').click();
  const control = page.getByTestId('notification-toggle-' + localId);
  await control.waitFor({ state: 'attached' });
  await waitUntil(async () => await control.isEnabled() === granted && await control.isChecked() === enabled,
    { label: 'signed plugin personal notification switch' });
  return control;
}

export async function checkSettings(page, revision) {
  const granted = revision === 2;
  const control = await openPreferences(page, granted, granted);
  if (granted) {
    const saved = page.waitForResponse(response => response.url().endsWith(preferences) &&
      response.request().method() === 'PUT');
    await control.locator('..').locator('.toggle-track').click();
    const result = await saved;
    assert.equal(result.status(), 200);
    const body = result.request().postDataJSON();
    assert.deepEqual(Object.keys(body).sort(), [
      'enabled', 'expected_revision', 'expected_tenant_id', 'expected_user_id', 'plugin_id',
    ]);
    assert.equal(body.plugin_id, localId);
    assert.equal(body.enabled, false);
    assert.equal(body.expected_revision, 0);
    const { preferences: rows } = await result.json();
    assert.deepEqual(rows, [{ plugin_id: localId, enabled: false, revision: 1 }]);
    await waitUntil(async () => await control.isEnabled() && !await control.isChecked(),
      { label: 'confirmed personal mute' });
  }
  await page.getByTestId('settings-close-btn').click();
  await exerciseSignedNotice(page, revision, false);
}

export async function loginChrome(browser, host, email, password) {
  const page = await browser.newPage({ locale: 'en-US' });
  await page.goto(host.url);
  await page.getByTestId('host-login-email').fill(email);
  await page.getByTestId('host-login-password').fill(password);
  await page.getByTestId('host-login-submit').click();
  return page;
}

export async function revokeNotifications(page) {
  await page.getByRole('tab', { name: /^Installed/ }).click();
  await page.getByTestId('details-' + localId).click();
  await page.getByTestId('edit-perms-' + localId).click();
  const editor = page.getByTestId('perms-editor-' + localId);
  const toggle = editor.getByRole('checkbox', { name: 'Allow ordinary notifications from this plugin' });
  assert.equal(await toggle.isChecked(), true);
  await toggle.uncheck();
  await editor.getByRole('button', { name: 'Save Permissions' }).click();
  await editor.waitFor({ state: 'detached' });
  await openPreferences(page, false, false);
}
