// Share the real workspace chooser across the Bot and Docker ACP tests.
// Electron's OS dialog is the only mocked boundary. The renderer still has
// to invoke the preload bridge and save the selection through the Host.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

async function nativeSelection(electron, trigger, target) {
  const probe = await electron.evaluateHandle(({dialog}, target) => {
    const original = dialog.showOpenDialog;
    const result = {};
    dialog.showOpenDialog = async (...args) => {
      dialog.showOpenDialog = original;
      result.properties = args.at(-1).properties;
      return {canceled:!target, filePaths:target ? [target] : []};
    };
    return result;
  }, target);
  await trigger.click();
  const properties = await probe.evaluate(async result => {
    const deadline = Date.now() + 2500;
    while (!result.properties && Date.now() < deadline) {
      await new Promise(resolve => setTimeout(resolve, 20));
    }
    return result.properties;
  });
  await probe.dispose();
  assert(properties?.includes('openDirectory'), 'Bot must open the native directory picker');
}

module.exports = function folderPicker(dialog, workspace, electron) {
  const absolute = folder => fs.realpathSync(path.resolve(workspace, folder));
  const stored = (folder = '.') => electron ? absolute(folder) : folder;
  const button = name => dialog.getByRole('button', {name, exact:true});
  const chooseFolder = async (folder = '.', chinese = false) => {
    const trigger = button(chinese ? '选择目录' : 'Choose folder');
    const output = dialog.locator('output');
    if (electron) {
      const before = await output.textContent();
      await nativeSelection(electron, trigger, folder && absolute(folder));
      if (!folder) {
        assert.equal(await output.textContent(), before, 'Cancelling changed the Bot folder');
        return;
      }
    } else {
      await trigger.click();
      if (path.isAbsolute(folder)) {
        const field = dialog.getByLabel('Folder path', {exact:true});
        await field.fill(folder);
        await field.press('Enter');
      } else if (folder !== '.') {
        await button(folder).click();
      }
      await button(chinese ? '选择此目录' : 'Use this folder').click();
    }
    await dialog.getByText(absolute(folder), {exact:true}).waitFor();
  };
  return {chooseFolder, stored};
};
