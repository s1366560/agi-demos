import { buildPlugin } from './build.mjs';

const [root, output] = process.argv.slice(2);
if (!root || !output) throw new Error('Usage: node cli.mjs <plugin-root> <output-directory>');
await buildPlugin(root, output);
