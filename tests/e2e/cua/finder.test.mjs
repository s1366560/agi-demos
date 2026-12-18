import assert from 'node:assert/strict';
import { mkdtempSync, realpathSync, writeFileSync, readdirSync, rmSync } from 'node:fs';
import { join, resolve } from 'node:path';
import test from 'node:test';
import { assertBinaryExists, waitUntil } from '../lib/env.mjs';
import { McpStdioClient } from '../lib/mcp_stdio.mjs';
import { openFinder } from './finder.mjs';
import { restrictedHelper } from './window_filter.mjs';
const helper = process.env.AGISTACK_CUA_TEST_HELPER;
test(
  'Finder selects the requested row and replaces selection without opening or renaming files',
  { skip: !helper || process.platform !== 'darwin' },
  async (t) => {
    const dir = mkdtempSync(join(realpathSync('/tmp'), 'CUA-Finder-'));
    const folder = mkdtempSync(join(realpathSync('/tmp'), 'CUA-List-'));

    const names = ['CUA-CEDAR-12.txt', 'CUA-ORBIT-33.txt', 'CUA-RIVER-25.txt'];
    for (const name of names) writeFileSync(join(folder, name), '', { flag: 'wx' });
    const finder = await openFinder(t, folder).finally(() =>
      t.after(() => {
        rmSync(dir, { recursive: true, force: true });
        rmSync(folder, { recursive: true, force: true });
      }),
    );
    const id = 'com.apple.finder';
    const scoped = restrictedHelper(dir, resolve(helper), [
      { kind: 'finder', id, title: finder.title, files: names },
    ]);
    const mcp = new McpStdioClient({
      command: assertBinaryExists('cua-mcp'),
      args: ['--helper-bin', scoped.executable],
    });
    t.after(() => mcp.close());
    await mcp.initialize();
    const call = async (code, fail) => {
      const { result } = await mcp.callTool('cua_run_code', { code });
      if (fail) {
        assert.equal(result.isError, true);
        assert.match(result.content[0].text, fail);
        return;
      }
      if (result.isError) assert.fail(result.content[0].text.slice(0, 210));
      return JSON.parse(result.content[0].text).output.result;
    };
    const select = `const app=await cua.getApp("${id}");const windows=await app.getWindows();const win=windows.find(w=>w.title==="${finder.title}");`;
    const read = 'const rows=await win.getElements({maxDepth:30,maxElements:500});';
    const windowId = await call(select + 'return win.windowId;');
    const recovered = await call(
      `const app=await cua.getApp("${id}");const win=await app.getWindow("${windowId}");` +
        read +
        'return rows.filter(x=>x.canSelect).length;',
    );
    assert.equal(recovered, 3);
    const els = await call(select + read + 'return rows;');
    t.diagnostic(
      JSON.stringify(
        els.map(({ role, selected, canSelect, canSetValue }) => ({ role, selected, canSelect, canSetValue })),
      ),
    );
    assert.equal(els.filter((e) => e.canSelect).length, 3);
    assert.ok(!els.some((e) => e.canSetValue));
    assert.equal(await finder.selected(), null);
    await call(
      select + read + 'await win.getElements();await win.selectItem(rows[0].elementId);',
      /stale_element|unsupported/i,
    );
    for (const name of names.slice(1)) {
      const act =
        select +
        read +
        'const file=rows.find(e=>e.canSelect && e.value.includes("' +
        name.slice(4, -4) +
        '"));';
      await call(act + 'return await win.selectItem(file.elementId);');
      await waitUntil(async () => (await finder.selected()) === name, {
        label: 'selected Finder row',
        timeoutMs: 3000,
      });
      assert.equal(await call(act + 'return file.selected;'), true);
    }
    assert.deepEqual(
      readdirSync(folder)
        .filter((x) => x.startsWith('CUA-'))
        .sort(),
      names,
    );
    await call(select + 'return await win.getScreenshot()', /unsupported/);
    await call('return await cua.listApps()', /unsupported/);
  },
);
