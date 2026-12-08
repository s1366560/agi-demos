import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';

const desktopRoot = fileURLToPath(new URL('..', import.meta.url));
const sourceRoot = join(desktopRoot, 'src');

function productionSources(directory = sourceRoot) {
  const sources = [];
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) {
      if (path === join(sourceRoot, 'qa')) continue;
      sources.push(...productionSources(path));
    } else if (entry.isFile() && /\.(?:ts|tsx)$/u.test(entry.name)) {
      sources.push({
        path: relative(desktopRoot, path),
        source: readFileSync(path, 'utf8'),
      });
    }
  }
  return sources;
}

const sources = productionSources();
const sourceByPath = new Map(sources.map((entry) => [entry.path, entry.source]));

test('production renderer has no DOM file picker or Blob-anchor download fallback', () => {
  const violations = [];
  for (const { path, source } of sources) {
    if (/<input\b(?:(?!\/>)[\s\S])*?\btype=["']file["']/u.test(source)) {
      violations.push(`${path}: DOM file input`);
    }
    if (/document\.createElement\(["']a["']\)|\.download\s*=/u.test(source)) {
      violations.push(`${path}: Blob anchor download`);
    }
  }
  assert.deepEqual(violations, []);
});
