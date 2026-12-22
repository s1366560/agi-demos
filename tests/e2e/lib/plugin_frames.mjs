import assert from 'node:assert/strict';
import { waitUntil } from './env.mjs';

export function guestSelector(id, slot, version) {
  return 'iframe[data-plugin-frame="'+id+'"]' +
    (slot ? '[data-slot="'+slot+'"]' : '') + (version ? '[data-version="'+version+'"]' : '');
}

export function guest(root, id, slot, version) {
  return root.frameLocator(guestSelector(id,slot,version));
}

// A guest button can be visible while a sibling iframe still overlaps its
// position. Check the shell's hit target as well as the guest DOM.
export async function visibleInShell(page,node,role) {
  const rect=await node.boundingBox();
  assert.ok(rect);
  await page.waitForFunction(({x,y,role})=>document.elementFromPoint(x,y)?.dataset.channel===role,
    {x:rect.x+rect.width/2,y:rect.y+rect.height/2,role});
}

// After a modal closes or a dock moves, Chromium may still send the pointer
// to the outer iframe element. Verify real hit testing inside the guest before
// committing a single click. Replaying a click could open a second tab.
export async function clickGuestControl(control) {
  await waitUntil(async () => {
    await control.hover();
    return control.evaluate(node => node.matches(':hover'));
  }, { timeoutMs: 15000, label: 'pointer reaches the guest control' });
  await control.click();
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
