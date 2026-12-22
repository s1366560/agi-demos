import assert from 'node:assert/strict';

export const publicRightbar = {
  async probe({ get, next }) {
    const values = [];
    for (const width of [120, 512, 600, 768]) {
      values.push(await get('/api/v1/p/agistack.rightbar/layout?width=' + width));
    }
    assert.deepEqual(values, next ? [1, 2, 2, 3] : [1, 1, 2, 2]);
  },
  async verify(root, next) {
    const guide = root.getByTestId('rightbar-guide');
    const add = root.getByTestId('rightbar-add-btn');
    await add.waitFor();
    if (!await guide.isVisible()) await add.click();
    const counter = guide.locator('h3 small');
    await counter.waitFor();
    const counts = (await counter.innerText()).match(/\d+/g)?.map(Number);
    assert.equal(counts?.length, next ? 2 : 1);
    assert.equal(counts[0], await guide.locator('.rb-card').count());
    assert.ok(counts[0] > 0 && counts.at(-1) >= counts[0]);
    return counter;
  },
};

// Recreate the earlier two-column behavior in the local publisher's second
// build. Public tests always run the original signed releases in version order.
export const localRightbar = {
  edits: [
    ['backend/src/lib.rs', '(width / 256).clamp(1, 3)', '(width / 276).clamp(1, 2)'],
    ['ui/src/Guide.tsx', '({shown.length} / {items.length})', '({items.length})'],
  ],
  probe: ctx => publicRightbar.probe({ ...ctx, next: !ctx.next }),
  verify: (root, next) => publicRightbar.verify(root, !next),
};
