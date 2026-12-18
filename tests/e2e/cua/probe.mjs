import { execFileSync, spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { terminateChildProcess, waitUntil } from '../lib/env.mjs';

export async function fixture(t, source = 'Fixture.swift') {
  const root = mkdtempSync(join(realpathSync(tmpdir()), 'agistack-cua-'));
  const id = 'org.agistack.CuaProbe.' + randomUUID();
  const dir = join(root, 'Probe.app', 'Contents');
  const bin = join(dir, 'MacOS', 'Probe');
  const file = join(root, 'feedback.json');
  let child;
  t.after(async () => {
    if (child) await terminateChildProcess(child);
    rmSync(root, { recursive: true, force: true });
  });
  mkdirSync(join(dir, 'MacOS'), { recursive: true });
  writeFileSync(
    join(dir, 'Info.plist'),
    `<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>${id}</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleExecutable</key><string>Probe</string>
<key>CFBundleName</key><string>CUA Probe</string></dict></plist>`,
  );
  execFileSync('swiftc', [join('tests/e2e/cua', source), '-o', bin]);
  child = spawn(bin, [file], {
    env: { HOME: root, PATH: '/usr/bin:/bin' },
    stdio: ['ignore', 'ignore', 'inherit'],
  });
  const state = () => JSON.parse(readFileSync(file, 'utf8'));
  await waitUntil(() => state().pid === child.pid, { label: 'fixture launch' });
  const select = `const app = await cua.getApp("${id}");
    const windows = await app.getWindows();
    const win = await app.getWindow(windows.find(w => w.title === "AGI CUA Test").windowId);`;
  const change = async (phase) => {
    writeFileSync(file + '.phase', String(phase));
    await waitUntil(() => state().phase === phase, { label: 'fixture ' + phase });
  };
  return { id, state, select, child, change };
}
