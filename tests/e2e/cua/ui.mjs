// Signed plugin in a private Electron profile. Optional macOS helper preflight
// only reads status. The UI never requests OS permissions or acts on real apps.
import assert from 'node:assert/strict';
import { launchDesktop } from './electron.mjs';
import { join, resolve } from 'node:path';
import test from 'node:test';

import { startHost } from '../lib/host_process.mjs';
import { signedPackages } from '../lib/signed_packages.mjs';

const api = '/api/v1/p/agistack.cua/access/';
const allowId = 'com.example.CuaUiProbe';
const denyId = 'com.example.CuaUiOther';
const screenshots = process.env.AGISTACK_CUA_UI_SCREENSHOTS;
const helper = process.platform === 'darwin' && process.env.AGISTACK_CUA_TEST_HELPER;

async function launch(kit, run) {
  const app = await launchDesktop(kit);
  try {
    const page = await app.firstWindow();
    page.setDefaultTimeout(15000);
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.name));
    page.on('console', (msg) => {
      if (['warning', 'error'].includes(msg.type())) errors.push(msg.type());
    });
    page.on('request', (req) => {
      const path = new URL(req.url()).pathname;
      if (path === api + 'request-permission' || path === api + 'open-settings') errors.push(path);
    });
    try {
      const open = async () => {
        await page.getByTestId('nav-view-agistack.cua:computer-use').click();
        if (!helper || kit.options.env.AGISTACK_CUA_HELPER_BIN !== resolve(helper)) {
          await page.getByTestId('cua-helper-warning').waitFor();
        }
        await page.getByPlaceholder('com.example.Editor').waitFor();
      };
      await open();
      assert.equal(new URL(page.url()).hostname, '127.0.0.1');
      assert.match(await page.title(), /AGI Stack/i);
      assert.equal(await page.locator('vite-error-overlay').count(), 0);
      const panel = page.getByTestId('cua-settings-panel');
      const check = async (name) => {
        assert.ok(await panel.evaluate((el) => el.clientWidth > 0 && el.scrollWidth <= el.clientWidth));
        if (screenshots) await page.screenshot({ path: join(screenshots, name + '.png') });
      };
      const toggle = page.getByTestId('cua-system-input-toggle');
      assert.equal(await toggle.isChecked(), false);
      assert.ok(await toggle.isDisabled());
      await run({ page, panel, open, check });
      assert.deepEqual(errors, []);
    } catch (error) {
      if (screenshots) await page.screenshot({ path: join(screenshots, 'error.png') });
      console.error({ errors });
      throw error;
    }
  } finally {
    await app.close();
  }
}

async function submit(page, button, action, body) {
  const response = page.waitForResponse((res) => new URL(res.url()).pathname === api + action);
  await button.click();
  const res = await response;
  assert.equal(res.status(), 200, action);
  assert.deepEqual(res.request().postDataJSON(), body);
  return res.json();
}

test(
  'Electron persists and removes Computer Use grants and refusals without OS permission prompts',
  { timeout: 300000 },
  async (t) => {
    const kit = signedPackages();
    t.after(kit.cleanup);
    kit.options.env.AGISTACK_CUA_HELPER_BIN = join(kit.stage, 'missing-helper');
    const host = await startHost(kit.options);
    try {
      await kit.install(host, ['cua']);
    } finally {
      await host.stop({ keepDirs: true });
    }

    await launch(kit, async ({ page, panel, check }) => {
      await page.getByTestId('cua-saved-empty').waitFor();
      if (process.platform === 'darwin') {
        for (const permission of ['accessibility', 'screen_recording']) {
          assert.ok(await page.getByTestId('cua-request-' + permission).isDisabled());
          assert.ok(await page.getByTestId('cua-open-settings-' + permission).isDisabled());
        }
      }
      await check('empty');
      const input = page.getByPlaceholder('com.example.Editor');
      for (const [id, decision, name, list] of [
        [allowId, 'always_allow', /^(Always allow|始终允许)$/, 'grants'],
        [denyId, 'always_deny', /^(Always deny|始终拒绝)$/, 'refusals'],
      ]) {
        const button = panel.getByRole('button', { name });
        assert.ok(await button.isDisabled());
        await input.fill(' ' + id + ' ');
        const data = await submit(page, button, 'decision', { id, decision });
        assert.equal(data[list][0].id, id);
        await page
          .getByTestId('cua-app-row-' + id)
          .getByText(name)
          .waitFor();
      }
      await check('saved');
    });

    if (helper) kit.options.env.AGISTACK_CUA_HELPER_BIN = resolve(helper);
    await launch(kit, async ({ page, check, open }) => {
      await page.getByTestId('cua-app-row-' + allowId).waitFor();
      await page.getByTestId('cua-app-row-' + denyId).waitFor();
      if (helper) {
        const refreshed = page.waitForResponse((res) => new URL(res.url()).pathname === api + 'system');
        await page.getByTestId('cua-refresh-btn').click();
        const system = await (await refreshed).json();
        assert.equal(system.helper_available, true);
        assert.equal(system.supports_system_input, false);
        for (const permission of ['accessibility', 'screen_recording']) {
          const row = page.getByTestId('cua-perm-' + permission);
          await row.locator('.status-' + system[permission]).waitFor();
          assert.ok(await page.getByTestId('cua-open-settings-' + permission).isEnabled());
          assert.equal(
            await page.getByTestId('cua-request-' + permission).count(),
            system[permission] === 'granted' ? 0 : 1,
          );
        }
        t.diagnostic(
          'Preflight Accessibility ' + system.accessibility + ', Screen Recording ' + system.screen_recording,
        );
      }
      await page.getByTestId('nav-host:settings').click();
      await page.getByTestId('settings-locale-select').selectOption('zh-CN');
      await page.keyboard.press('Escape');
      await page
        .getByTestId('cua-app-row-' + allowId)
        .getByText('始终允许')
        .waitFor();
      await page
        .getByTestId('cua-app-row-' + denyId)
        .getByText('始终拒绝')
        .waitFor();
      await check('localized');
      await page.setViewportSize({ width: 960, height: 620 });
      await check('restart');
      for (const [id, path, key] of [
        [allowId, 'revoke', 'revoked'],
        [denyId, 'retry-approval', 'cleared'],
      ]) {
        const result = await submit(page, page.getByTestId('cua-ask-again-' + id), path, { id });
        assert.equal(result[key], true);
        await page.getByTestId('cua-app-row-' + id).waitFor({ state: 'detached' });
      }
      await page.reload();
      await open();
      await page.getByTestId('cua-saved-empty').waitFor();
      await check('cleared');
    });
  },
);
