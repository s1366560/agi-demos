// Opt-in real app fixture. The caller owns the file and must remove it after close().
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { lstatSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, isAbsolute, join, resolve, sep } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { assertBinaryExists, waitUntil } from '../lib/env.mjs';
import { McpStdioClient } from '../lib/mcp_stdio.mjs';

const id = 'com.apple.TextEdit';
const swift = fileURLToPath(new URL('TextEditDocument.swift', import.meta.url));

function checkFixture(file) {
  assert.equal(process.platform, 'darwin');
  assert.ok(
    isAbsolute(file) && /^CUA-[A-Za-z0-9_-]+\.txt$/.test(basename(file)),
    'expected an absolute CUA-*.txt fixture',
  );
  const info = lstatSync(file);
  assert.ok(
    info.isFile() && info.nlink === 1 && info.uid === process.getuid(),
    'fixture must be a private regular file',
  );
  const path = realpathSync(file);
  assert.ok(
    [tmpdir(), '/tmp'].some((root) => path.startsWith(realpathSync(root) + sep)),
    'fixture must be temporary',
  );
  return path;
}

export async function openTextEdit(t, file) {
  const path = checkFixture(file);
  const initial = readFileSync(path, 'utf8');
  const root = mkdtempSync(join(realpathSync(tmpdir()), 'agistack-textedit-'));
  const command = join(root, 'document');
  let processArgs = [];
  let closed = false;
  function control(action) {
    const result = JSON.parse(
      execFileSync(command, [action, path, ...processArgs], {
        env: { PATH: '/usr/bin:/bin', HOME: root, TMPDIR: tmpdir() },
        encoding: 'utf8',
        maxBuffer: 4 * 1024 * 1024,
        timeout: 15000,
      }),
    );
    if (result.error) throw new Error(result.error);
    return result;
  }
  const state = () => {
    assert.equal(checkFixture(path), path);
    const doc = control('read');
    assert.equal(typeof doc.text, 'string', 'TextEdit test document is no longer available');
    return doc;
  };
  const read = async () => state().text;
  let saved;
  const close = async () => {
    if (closed) return saved;
    if (processArgs.length) {
      const status = control('status');
      if (!status.gone && !status.empty) {
        assert.equal(checkFixture(path), path);
        saved = control('close').text;
      }
      await waitUntil(
        () => {
          const status = control('status');
          return status.gone || status.empty;
        },
        { label: 'TextEdit test document closed', timeoutMs: 5000, intervalMs: 150 },
      );
      control('finish');
      await waitUntil(() => control('status').gone, {
        label: 'Dedicated TextEdit exited',
        timeoutMs: 5000,
        intervalMs: 200,
      });
    }
    closed = true;
    rmSync(root, { recursive: true, force: true });
    return saved;
  };
  // Existing UTF-8 documents auto-save on close on this macOS configuration.
  // The independent disk comparison is required even after a successful AXPress.
  const saveAndClose = async () => {
    const text = await close();
    assert.equal(typeof text, 'string', 'TextEdit window closed before verification');
    assert.equal(readFileSync(path, 'utf8'), text, 'TextEdit must persist its final display on close');
    return text;
  };
  t.after(close);
  execFileSync('swiftc', ['-parse-as-library', swift, '-o', command]);
  const { pid, started } = control('launch');
  processArgs = [String(pid), String(started)];
  const { title } = await waitUntil(
    () => {
      const doc = state();
      return doc.title && doc.text === initial && doc;
    },
    { label: 'TextEdit opened the exact fixture', timeoutMs: 10000, intervalMs: 200 },
  );
  const select = `const matches = (await cua.findApps("${id}")).filter(a => a.id === "${id}");
    if (matches.length !== 1 || matches[0].pid !== ${pid}) throw new Error("TextEdit process changed");
    const app = await cua.getApp("${id}");
    const windows = await app.getWindows();
    if (windows.length !== 1 || windows[0].title !== ${JSON.stringify(title)}) throw new Error("TextEdit document changed");
    const win = await app.getWindow(windows[0].windowId);`;
  return { id, pid, title, read, saveAndClose, close, select };
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const helper = process.env.AGISTACK_CUA_TEST_HELPER;
  test(
    'TextEdit MCP writes, replaces and saves only the temporary document',
    {
      skip: process.platform !== 'darwin' || !helper,
    },
    async (t) => {
      const mcp = new McpStdioClient({
        command: assertBinaryExists('cua-mcp'),
        args: ['--helper-bin', resolve(helper)],
      });
      t.after(() => mcp.close());
      await mcp.initialize();
      const call = async (code) => {
        const { result } = await mcp.callTool('cua_run_code', { code });
        if (result.isError) assert.fail(result.content[0].text.slice(0, 260));
        return JSON.parse(result.content[0].text).output.result;
      };
      const caps = await call('return await cua.getCapabilities()');
      assert.ok(caps.accessibility && caps.systemInput === false);
      const root = mkdtempSync(join(realpathSync(tmpdir()), 'agistack-cua-doc-'));
      const file = join(root, 'CUA-' + randomUUID() + '.txt');
      const original = 'CUA test document\n';
      let close;
      t.after(async () => {
        await close?.();
        rmSync(root, { recursive: true, force: true });
      });
      writeFileSync(file, original, { flag: 'wx', mode: 0o600 });
      const doc = await openTextEdit(
        {
          after: (fn) => {
            close = fn;
          },
        },
        file,
      );
      const find =
        doc.select +
        `
      const fields = (await win.getElements()).filter(e => e.role === 'AXTextArea' && e.canSetValue);
      if (fields.length !== 1) throw new Error("Expected one editable text area");
      const field = fields[0];`;
      assert.equal(await call(find + 'return field.value;'), original);
      for (const text of ['中文 Café\nSecond line', 'Replacement\n' + '文'.repeat(310)]) {
        const result = await call(
          find + `return await win.setValue(field.elementId, ${JSON.stringify(text)})`,
        );
        assert.ok(result.dispatched && !result.systemPointerMoved);
        await waitUntil(async () => (await doc.read()) === text, { label: 'full TextEdit value via AX' });
        const preview = await call(find + 'return field;');
        assert.equal(preview.value, text.slice(0, 256));
        assert.equal(!!preview.valueTruncated, text.length > 256);
      }
      const final = await doc.read();
      assert.equal(await doc.saveAndClose(), final);
    },
  );
}
