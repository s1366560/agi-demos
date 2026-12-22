// Shared production-client checks. The caller supplies a disposable Host and browser profile.
import assert from 'node:assert/strict';
import path from 'node:path';
import { assertGuestBoundary, botSurfaces, chat, guest } from '../../../tests/e2e/lib/plugin_frames.mjs';
import { waitUntil } from '../../../tests/e2e/lib/env.mjs';
import { mkdir } from 'node:fs/promises';

async function capture(page, name) {
  const dir = process.env.AGISTACK_SETTINGS_SCREENSHOTS;
  if (!dir) return;
  await mkdir(dir, { recursive: true });
  await page.screenshot({ path: path.join(dir, name + '.png') });
}

async function resize(page, app, width) {
  if (app) {
    await app.evaluate(({ BrowserWindow }, w) => BrowserWindow.getAllWindows()[0].setContentSize(w, 860), width);
  } else {
    await page.setViewportSize({ width, height: 860 });
  }
  await page.waitForFunction(w => window.innerWidth === w, width, {timeout:5000});
}

async function exerciseModeMenu(page) {
  const chatView = chat(page);
  const plus = chatView.getByTestId('composer-plus-btn');
  const panel = chatView.getByTestId('plus-command-popover');
  const mode = page.frameLocator('iframe[data-plan-role="mode"]');
  const input = chatView.locator('textarea.composer-textarea');
  const draft = await input.inputValue();
  for (const name of ['Plan', 'Execute']) {
    const toggle = mode.getByRole('button', {name, exact:true});
    await toggle.click({trial:true});
    assert.ok(await toggle.evaluate(el => {
      const r = el.getBoundingClientRect();
      return r.top >= 0 && r.bottom <= innerHeight && r.left >= 0 && r.right <= innerWidth;
    }), 'The whole mode button fits in its own document');
    await toggle.click();
    await panel.waitFor({state:'detached'});
    await plus.click();
    await mode.locator('button[aria-pressed=true]').filter({hasText:name}).waitFor();
    assert.equal(await input.inputValue(),draft);
  }
}

export async function exerciseSettings(page, app) {
  const profile = app ? 'desktop' : 'cloud';
  page.setDefaultTimeout(8000);
  const modal = page.getByTestId('settings-modal');
  const hotkey = process.platform === 'darwin' ? 'Meta+,' : 'Control+,';
  const launcher = page.getByTestId('nav-host:settings');
  const editorFrame = guest(modal,'agistack.llm-router');
  const selectorFrame = guest(page,'agistack.llm-router','composer.model-selector');
  const search = modal.getByRole('searchbox');
  const configReads = [];
  const observe = req => {
    if (new URL(req.url()).pathname.match(/\/plugins\/[^/]+\/config$/)) configReads.push(req.method());
  };
  page.on('request', observe);
  await launcher.waitFor({timeout:10000});
  for (const [width, locale, theme] of [[1100, 'zh-CN', 'dark'], [1280, 'en', 'light'], [1440, 'en', 'system']]) {
    await resize(page, app, width);
    await launcher.focus();
    if (app && width === 1100) {
      await app.evaluate(({ Menu }) => {
        const items = Menu.getApplicationMenu().items.flatMap(item => item.submenu?.items ?? []);
        items.find(item => item.accelerator === 'CmdOrCtrl+,').click();
      });
    } else {
      await page.keyboard.press(hotkey);
    }
    await modal.waitFor({ timeout: 5000 });
    await page.getByTestId('settings-locale-select').selectOption(locale);
    await page.getByTestId('theme-card-' + theme).click();
    assert.equal(await modal.getByTestId('unified-settings-assembler').count(), 0);
    assert.equal(await page.locator('html').getAttribute('lang'), locale);
    if (theme !== 'system') assert.equal(await page.locator('html').getAttribute('data-theme'), theme);
    assert.ok(await modal.getByTestId('settings-cat-workspace').isVisible());
    assert.equal(await modal.getByTestId('settings-cat-extensions').count(), 0);
    assert.equal(await modal.getByTestId('settings-cat-skills-mcp').count(), 0);
    assert.ok(await modal.evaluate(el => el.clientWidth >= el.scrollWidth && el.getBoundingClientRect().left >= 0));
    await capture(page, profile + '-' + width + '-' + theme);
    await modal.getByTestId('settings-cat-notifications').click();
    const notices = modal.getByTestId('notification-settings');
    await notices.waitFor();
    const agent = notices.getByTestId('notification-toggle-agistack.agent-runtime');
    assert.ok(await agent.isDisabled(), 'installation without ui:notify keeps notifications disabled');
    assert.ok(!await agent.isChecked());
    assert.equal(await modal.getByTestId('unified-settings-assembler').count(), 0);
    await page.keyboard.press('Escape');
    await modal.waitFor({state:'detached', timeout:3000});
    await page.waitForFunction(() => document.activeElement?.getAttribute('data-testid') === 'nav-host:settings',
      undefined, { timeout: 3000 });
  }
  assert.deepEqual(configReads, []);
  await launcher.focus();
  await page.keyboard.press(process.platform === 'darwin' ? 'Meta+k' : 'Control+k');
  await page.getByLabel('Filter commands').fill('设置');
  await page.keyboard.press('Enter');
  await modal.waitFor({timeout:5000});
  await page.keyboard.press('Escape');
  await page.waitForFunction(() => document.activeElement?.getAttribute('data-testid') === 'nav-host:settings',
    undefined, {timeout:3000});
  await launcher.click();
  await search.fill('智能体');
  await modal.getByTestId('settings-cat-agent-loop').click();
  const permissions = guest(modal,'agistack.agent-runtime').locator('select').first();
  await permissions.waitFor({timeout:5000});
  await assertGuestBoundary(permissions);
  await capture(page, profile + '-permissions');
  await search.fill('docker_image');
  await modal.locator('.settings-rail-nav button').first().click({timeout:5000});
  const schema = modal.getByTestId('schema-settings-agistack.tools-workspace');
  await schema.waitFor({timeout:5000});
  assert.equal(await modal.getByTestId('settings-cat-workspace').getAttribute('aria-current'), 'page');
  assert.equal(await modal.getByTestId('unified-settings-assembler').count(), 1);
  assert.deepEqual(configReads, ['GET', 'GET']);
  assert.ok(await schema.locator('[data-setting=docker_image]').evaluate(el => el === document.activeElement));
  page.off('request', observe);
  await capture(page, profile + '-plugin');
  await search.fill('catalog_url');
  await modal.locator('.settings-rail-nav button').first().click();
  const url = editorFrame.getByTestId('models-dev-url-input');
  await url.waitFor({timeout:5000});
  await assertGuestBoundary(url);
  await page.keyboard.press('Escape');
  if (!app) {
    await page.getByRole('button',{name:'Collapse sidebar'}).click();
    await resize(page, app, 390);
  }
  const message = chat(page).locator('textarea.composer-textarea');
  const previous = await message.inputValue();
  await message.fill('Keep this draft through a mode change');
  await chat(page).getByTestId('composer-plus-btn').click({timeout:5000});
  const options = chat(page).getByLabel('Agent preset for subsequent messages');
  await options.waitFor({timeout:5000});
  assert.equal(await options.locator('option').count(), 3, 'Host default and two discoverable presets');
  await exerciseModeMenu(page);
  await page.keyboard.press('Escape');
  await chat(page).getByTestId('plus-command-popover').waitFor({state:'detached'});
  await message.fill(previous);
  if (!app) {
    await resize(page, app, 1440);
    await page.locator('[data-testid="host-app-shell"]:not(.left-overlay-mode)').waitFor();
    await chat(page).getByRole('button',{name:'Open sidebar'}).click();
    await launcher.waitFor();
    // The picker intentionally dismisses on an anchor resize. Wait for both
    // documents to agree on its new location after the sidebar opens.
    await waitUntil(async () => {
      const slot = await page.locator('[data-chat-slot="model"]').boundingBox();
      const anchor = await chat(page).locator('[data-host-slot="model"]').boundingBox();
      return slot && anchor && ['x','y','width','height'].every(k => Math.abs(slot[k]-anchor[k]) <= 1);
    }, {label:'Model selector follows the resized composer',timeoutMs:5000});
  }
  const model = selectorFrame.getByTestId('composer-model-selector');
  await assertGuestBoundary(model);
  await model.click({timeout:5000});
  await selectorFrame.getByTestId('composer-model-manage-btn').click({timeout:5000});
  await modal.getByTestId('unified-settings-assembler').waitFor({timeout:5000});
  await editorFrame.getByTestId('llm-provider-select').waitFor({timeout:5000});
  assert.equal(await editorFrame.getByTestId('llm-tab-network').count(),0);
  await capture(page, profile + '-model');
  await editorFrame.getByTestId('llm-advanced').click();
  assert.equal(await editorFrame.getByTestId('llm-tab-network').count(), 0);
  await modal.getByTestId('settings-cat-network').click();
  const policy = modal.getByTestId('network-security-pane');
  const defaultMode = profile === 'cloud' ? 'strict' : 'unrestricted';
  const selected = policy.getByTestId('network-mode-' + defaultMode);
  await selected.waitFor({timeout:5000});
  assert.equal(await selected.getAttribute('aria-checked'), 'true');
  assert.equal(await policy.getByRole('radio', {checked:true}).count(), 1);
  await capture(page, profile + '-network');
  await page.keyboard.press('Escape');
  const {app:bot,header} = botSurfaces(page);
  await header.click({timeout:5000});
  await bot.getByRole('button', {name:'Create Bot',exact:true}).first().click({timeout:8000});
  const editor = bot.locator('dialog.bot-modal[open]');
  const name = editor.getByLabel('Bot name', {exact:true});
  await name.fill('Example assistant');
  await editor.getByRole('button', {name:'Create Bot',exact:true}).click();
  await editor.waitFor({state:'hidden',timeout:8000});
  const draft = bot.locator('.bot-composer textarea');
  await draft.fill('Keep this draft');
  await page.keyboard.press(hotkey);
  await modal.waitFor({timeout:4000});
  assert.ok(await modal.evaluate(el => el.contains(document.activeElement)));
  await page.keyboard.press('Escape');
  await modal.waitFor({state:'hidden',timeout:4000});
  assert.equal(await draft.inputValue(), 'Keep this draft');
  await bot.locator('.bot-composer textarea:focus').waitFor({timeout:3000});
  await bot.getByRole('button',{name:'Bot settings',exact:true}).click();
  assert.equal(await editor.getByRole('navigation').getByRole('button').count(), 6);
  await editor.getByRole('button',{name:'Connections & collaboration'}).click();
  await editor.getByRole('checkbox',{name:'agent:default',exact:true}).waitFor({timeout:5000});
  assert.equal(await editor.getByRole('checkbox',{name:/^agent:builtin:/}).count(),2);
  await capture(page, profile + '-bot');
  await page.keyboard.press('Escape');
  await editor.waitFor({state:'hidden',timeout:4000});
  await bot.getByRole('button',{name:'Back to workbench'}).click();
  await bot.waitFor({state:'hidden',timeout:4000});
}
