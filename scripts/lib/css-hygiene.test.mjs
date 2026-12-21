import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { checkCssHygiene } from './css-hygiene.mjs';

function makeTempRepo() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'agistack-css-hygiene-'));
  fs.mkdirSync(path.join(dir, 'apps/web/src/styles'), { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'apps/web/src/styles/tokens.css'),
    ':root {\n  --accent: #111111;\n  --surface: #171717;\n}\n',
  );
  return dir;
}

test('flags raw hex/rgb colors and undefined vars in TSX inline styles while allowing HTML entities', () => {
  const dir = makeTempRepo();
  try {
    fs.writeFileSync(
      path.join(dir, 'apps/web/src/Sample.tsx'),
      `export function Sample() {
  return (
    <div style={{ color: '#ef4444', background: 'rgb(255, 0, 0)', border: '1px solid var(--missing-var)' }}>
      <span>&#123;ok&#125;</span>
    </div>
  );
}
`,
    );
    const res = checkCssHygiene(dir);
    assert.equal(res.ok, false);
    const joined = res.failures.join('\n');
    assert.match(joined, /#ef4444/);
    assert.match(joined, /rgb\(255,\s*0,\s*0\)/);
    assert.match(joined, /--missing-var/);
    assert.equal(joined.includes('&#123;') || joined.includes('&#125;'), false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('scans plugin UI TSX files and passes when only defined tokens are used', () => {
  const dir = makeTempRepo();
  try {
    const pluginSrc = path.join(dir, 'plugins/agistack.demo/ui/src');
    fs.mkdirSync(pluginSrc, { recursive: true });
    fs.writeFileSync(
      path.join(pluginSrc, 'Clean.tsx'),
      `export function Clean() {
  return <div style={{ color: 'var(--accent)', background: 'var(--surface)' }}>&#123;clean&#125;</div>;
}
`,
    );
    assert.equal(checkCssHygiene(dir).ok, true);

    fs.writeFileSync(
      path.join(pluginSrc, 'Bad.tsx'),
      `export function Bad() {
  return <div style={{ color: '#38D6FF', borderColor: 'var(--ghost-token)' }} />;
}
`,
    );
    const badRes = checkCssHygiene(dir);
    assert.equal(badRes.ok, false);
    const joined = badRes.failures.join('\n');
    assert.match(joined, /#38D6FF/);
    assert.match(joined, /--ghost-token/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
