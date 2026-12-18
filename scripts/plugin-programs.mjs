// Assemble native CI outputs before the host CLI chunks, hashes and signs them.
import {copyFileSync, lstatSync, mkdirSync, readFileSync} from 'node:fs';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';

const targets = ['linux', 'macos', 'windows'].flatMap(system =>
  ['x86_64', 'aarch64'].map(arch => system + '-' + arch));

export function checkSizes(sizes) {
  const mib = 1024 * 1024;
  if (sizes.some(n => !n || n > 48 * mib)) throw new Error('MCP program must be nonempty and at most 48 MiB');
  // The host also checks the final total including manifests and locales.
  if (sizes.reduce((sum, n) => sum + n, 0) >= 64 * mib) throw new Error('No room for metadata in 64 MiB package');
}

function matches(bytes, target) {
  if (bytes.length < 64) return false;
  const [os, arch] = target.split('-');
  const arm = arch === 'aarch64';
  if (os === 'linux') {
    return bytes.readUInt32BE(0) === 0x7f454c46 && bytes[4] === 2 && bytes[5] === 1
      && bytes.readUInt16LE(18) === (arm ? 183 : 62);
  }
  if (os === 'macos') {
    return bytes.readUInt32LE(0) === 0xfeedfacf && bytes.readUInt32LE(4) === (arm ? 0x100000c : 0x1000007);
  }
  const pe = bytes.readUInt32LE(60);
  return bytes.readUInt16LE(0) === 0x5a4d && pe + 6 <= bytes.length
    && bytes.readUInt32LE(pe) === 0x4550 && bytes.readUInt16LE(pe + 4) === (arm ? 0xaa64 : 0x8664);
}

export function assemblePrograms(downloads, plugins) {
  for (const plugin of ['browser', 'lsp']) {
    const variants = targets.map(target => {
      const name = 'agistack-' + plugin + '-mcp' + (target.startsWith('windows-') ? '.exe' : '');
      const file = join(downloads, 'mcp-' + target, name);
      const stat = lstatSync(file);
      if (!stat.isFile()) throw new Error('Expected regular program file ' + file);
      return {file, name, target, size:stat.size};
    });
    checkSizes(variants.map(v => v.size));
    const programs = join(plugins, 'agistack.' + plugin, 'programs');
    mkdirSync(programs);
    for (const {file, name, target} of variants) {
      if (!matches(readFileSync(file), target)) throw new Error('Wrong program format or architecture for ' + file);
      mkdirSync(join(programs, target));
      copyFileSync(file, join(programs, target, name));
    }
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  assemblePrograms(process.argv[2], 'plugins');
}
