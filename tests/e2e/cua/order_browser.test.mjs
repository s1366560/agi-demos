import { createHash } from 'node:crypto';
import { restrictedHelper } from './window_filter.mjs';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import test from 'node:test';
import assert from 'node:assert/strict';
import { McpStdioClient } from '../lib/mcp_stdio.mjs';
import { assertBinaryExists, waitUntil } from '../lib/env.mjs';
import { makeOrder, openBrowser, browserId } from './order_browser.mjs';
const helper = process.env.AGISTACK_CUA_TEST_HELPER;
test(
  'Chrome for Testing uses a pixel-only order, a writable receipt and a verifiable AX submit',
  { skip: !helper || process.platform !== 'darwin' },
  async (t) => {
    const dir = mkdtempSync(join(tmpdir(), 'cua-browser-'));
    const order = makeOrder();
    const browser = await openBrowser(t, dir, order).finally(() => {
      t.after(() => rmSync(dir, { recursive: true, force: true }));
    });
    const mcp = new McpStdioClient({
      command: assertBinaryExists('cua-mcp'),
      args: ['--helper-bin', resolve(helper)],
    });
    t.after(() => mcp.close());
    await mcp.initialize();
    const call = async (code, client = mcp) => {
      const { result } = await client.callTool('cua_run_code', { code });
      if (result.isError) assert.fail(result.content[0].text.slice(0, 250));
      return JSON.parse(result.content[0].text).output.result;
    };
    const rows = await call('return await cua.findApps("' + browserId + '")');
    assert.deepEqual(
      rows.map((r) => r.pid),
      [browser.pid],
    );
    const select = `const app=await cua.getApp("${browserId}");const windows=await app.getWindows();const win=windows.find(w=>w.title.includes("${browser.title}"));`;
    await waitUntil(async () => await call(select + 'return !!win;'), {
      timeoutMs: 7000,
      label: 'order window',
    });
    const els = await call(select + 'return await win.getElements({maxElements:500,maxDepth:30});');
    assert.ok(!JSON.stringify(els).includes(order.code));
    const filter = restrictedHelper(dir, resolve(helper), [
      { kind: 'browser', id: browserId, title: browser.title },
    ]);
    const scoped = new McpStdioClient({
      command: assertBinaryExists('cua-mcp'),
      args: ['--helper-bin', filter.executable],
    });
    t.after(() => scoped.close());
    await scoped.initialize();
    const capture = await call(
      select + 'const shot=await win.getScreenshot(); return [shot.width,shot.height];',
      scoped,
    );
    console.log('capture', capture);
    const lookup =
      select +
      `const els=await win.getElements({maxElements:500,maxDepth:30});const get=name=>els.find(e=>e.title===name||e.description===name);`;
    await call(
      lookup +
        `await win.setValue(get("Receipt").elementId,"${order.receipt}");await win.invoke(get("Submit order").elementId);`,
      scoped,
    );
    await waitUntil(() => browser.submissions.length, { timeoutMs: 3000, label: 'Chrome submitted' });
    assert.deepEqual(browser.submissions, [order.receipt]);
    assert.match(
      await call(select + 'return await win.getAccessibilityTree({maxDepth:30});', scoped),
      /Order accepted/,
    );
    const record = filter.events().at(-1);
    assert.ok(record.accepted);
    assert.equal(record.valueHash, createHash('sha256').update(order.receipt).digest('hex'));
  },
);

test('quote selection excludes the cheapest unlisted vendor and uses both visible offers', () => {
  const order = makeOrder('quote');
  assert.equal(order.eligible.length, 2);
  const offers = order.products
    .filter((p) => order.eligible.includes(p.name))
    .sort((a, b) => a.price - b.price);
  assert.equal(offers.length, 2);
  const excluded = order.products.find((p) => !order.eligible.includes(p.name));
  assert.ok(excluded.price < offers[0].price && offers[0].price < offers[1].price);
  assert.equal(order.item.name, offers[0].name);
  assert.equal(
    order.receipt,
    [order.code, offers[0].name, order.qty, offers[0].price, order.qty * offers[0].price].join(' '),
  );
  assert.throws(() => makeOrder('typo'), /Unknown/);
});
