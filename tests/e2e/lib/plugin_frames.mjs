import assert from 'node:assert/strict';

export function guestSelector(id, slot, version) {
  return 'iframe[data-plugin-frame="'+id+'"]' +
    (slot ? '[data-slot="'+slot+'"]' : '') + (version ? '[data-version="'+version+'"]' : '');
}

export function guest(root, id, slot, version) {
  return root.frameLocator(guestSelector(id,slot,version));
}

export function layoutFrame(page,id='agistack.rightbar') {
  return guest(page,id,'workspace.rightbar');
}

// Verify the actual document boundary in the loaded contribution, including
// Electron where native IPC must remain exclusive to the outer shell.
export async function assertGuestBoundary(node) {
  const result = await node.evaluate(() => {
    let parentAccess;
    try {
      parentAccess = window.parent.document === document ? 'same' : 'allowed';
    } catch (error) {
      parentAccess = error.name;
    }
    return { parentAccess, native: typeof window.agistackDesktop, require: typeof window.require };
  });
  assert.deepEqual(result, { parentAccess:'SecurityError', native:'undefined', require:'undefined' });
}

export function botSurfaces(page) {
  const header = guest(page,'agistack.bot','header.actions').getByTestId('open-bot-workspace');
  const view = guest(page.locator('dialog.standalone-view'),'agistack.bot');
  return {header,view,app:view.locator('.bot-app')};
}

// Select the document owned by the corresponding host role, independent of leases.
export const chat = page => page.frameLocator('iframe[data-channel="agent"]');
export const sessionList = page => page.frameLocator('iframe:is([data-channel="agent-sidebar"],[data-workspace-role="sidebar"])');
