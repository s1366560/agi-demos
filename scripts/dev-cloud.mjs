// Development only. The production Host still requires explicit Cloud auth and storage.
import {randomBytes} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {join, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {parseEnv} from 'node:util';
import {launch, prepareLocalMarket} from './plugin-local.mjs';

const script = fileURLToPath(import.meta.url);
const storage = /^(?:DATABASE_URL|AGISTACK_(?:STORAGE_BACKEND|PG_PROJECT_ID)|(?:AGISTACK_)?S3_[A-Z_]+|NEO4J_(?:URI|USER|PASSWORD))$/;
const settings = /^(?:SECRET_KEY|AGISTACK_BOOTSTRAP_ADMIN_(?:EMAIL|PASSWORD|ROLE|TENANT)|(?:OPENAI|ANTHROPIC|DEEPSEEK|GEMINI|OPENROUTER)_API_KEY|LLM_(?:PROVIDER|MODEL)|AGISTACK_MODELS_DEV_(?:URL|OFFLINE))$/;

function readConfig(root, name) {
  try {
    return parseEnv(readFileSync(join(root, name), 'utf8'));
  } catch (error) {
    if (error.code === 'ENOENT') return {};
    throw error;
  }
}

function hasOverride(env, name) {
  if (Object.hasOwn(env, name)) return true;
  // The Host accepts both S3_* and AGISTACK_S3_* for each S3 setting.
  if (name.startsWith('S3_')) return Object.hasOwn(env, 'AGISTACK_' + name);
  return name.startsWith('AGISTACK_S3_') && Object.hasOwn(env, name.slice('AGISTACK_'.length));
}

export function prepareDevCloud(args, options = {}) {
  const {root = resolve(import.meta.dirname, '..')} = options;
  // Consume the development switch here. The Host only accepts an explicit flag.
  const {DEV_MARKET_FAKE_DNS: marketDns, ...env} = options.env ?? process.env;
  const local = args[0] === '--local-market';
  // Build local packages before loading any Cloud credentials into the Host environment.
  const exe = process.platform === 'win32' ? 'agistack-host.exe' : 'agistack-host';
  const plan = local ? prepareLocalMarket('cloud', args.slice(1), {...options, env}) : {
    command: resolve(root, env.CARGO_TARGET_DIR || 'target', 'debug', exe),
    args: ['--profile', 'cloud', '--bind', '127.0.0.1:8000', ...args],
    env: {...env},
  };
  const file = readConfig(root, '.env');
  const explicitDir = plan.args.includes('--data-dir');
  const useFileStorage = !explicitDir && env.AGISTACK_STORAGE_BACKEND?.trim().toLowerCase() !== 'sqlite';
  for (const [name, value] of Object.entries(file)) {
    if (!value.trim() || hasOverride(env, name)) continue;
    if (settings.test(name) || (useFileStorage && storage.test(name))) {
      plan.env[name] = value;
    }
  }

  const bind = plan.args[plan.args.lastIndexOf('--bind') + 1];
  const loopback = /^(?:127\.\d+\.\d+\.\d+|\[::1\]):\d+$/.test(bind);
  const setting = (marketDns ?? file.DEV_MARKET_FAKE_DNS ?? '0').trim();
  if (setting !== '0' && setting !== '1') throw new Error('DEV_MARKET_FAKE_DNS must be 0 or 1');
  const flag = '--dev-market-fake-dns';
  if (setting === '1' && !plan.args.includes(flag)) plan.args.push(flag);
  if (plan.args.includes(flag)) {
    const profile = plan.args[plan.args.lastIndexOf('--profile') + 1];
    if (!loopback || profile !== 'cloud') throw new Error(flag + ' requires a loopback Cloud host');
  }
  const sample = readConfig(root, '.env.example').SECRET_KEY;
  if (!plan.env.SECRET_KEY || plan.env.SECRET_KEY.trim() === sample?.trim()) {
    if (!loopback) throw new Error('Set a private SECRET_KEY before binding Cloud outside loopback');
    plan.env.SECRET_KEY = randomBytes(32).toString('hex');
    plan.temporaryKey = true;
  }
  // An explicit directory opts into local SQLite only in the absence of cloud storage.
  // The Host remains responsible for rejecting incomplete or contradictory settings.
  if (loopback && !explicitDir) plan.args.push('--data-dir', '.agistack-data');
  return plan;
}

if (process.argv[1] === script) {
  try {
    const plan = prepareDevCloud(process.argv.slice(2));
    if (plan.temporaryKey) console.log('Using a temporary local signing key. Sign in again after restarting Cloud.');
    launch(plan);
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
