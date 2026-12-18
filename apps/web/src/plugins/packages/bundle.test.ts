// @vitest-environment node
import { build } from 'vite';
import { expect, it } from 'vitest';

it('keeps business UI and test fixtures out of every production chunk, including lazy imports', async () => {
  const result = await build({ logLevel: 'error', build: { write: false } });
  for (const rollup of Array.isArray(result) ? result : [result]) {
    if (!('output' in rollup)) throw Error('Unexpected watch build');
    const chunks = rollup.output.filter(item => item.type === 'chunk');
    expect(chunks.some(chunk => chunk.isEntry)).toBe(true);
    for (const chunk of chunks) {
      const modules = Object.keys(chunk.modules).map(id => id.replaceAll('\\', '/'));
      expect(modules.filter(id => /\/plugins\/[^/]+\/ui\/|\/apps\/web\/src\/integration\//.test(id))).toEqual([]);
      if (modules.some(id => id.includes('/i18n/legacy/'))) {
        expect(chunk.isDynamicEntry).toBe(true);
      }
    }
  }
}, 60000);
