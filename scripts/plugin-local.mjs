// The host reads signed archives only. Project compilation and development
// signing always happen here, in a separate process started by the developer.
import { execFileSync, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import {
  lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync,
  renameSync, rmSync, writeFileSync,
} from 'node:fs';
import { homedir } from 'node:os';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const script = fileURLToPath(import.meta.url);
const profiles = ['cloud', 'desktop'];
const stat = path => lstatSync(path, { throwIfNoEntry: false });

function checkPath(path, kind, mask) {
  const info = stat(path);
  const correctType = kind === 'directory' ? info?.isDirectory() : info?.isFile();
  if (!correctType || (process.getuid && (info.uid !== process.getuid() || (info.mode & mask)))) {
    throw new Error('Expected a private, user-owned ' + kind + ' at ' + path);
  }
}

function stateDirectory(root, home, cli) {
  const id = createHash('sha256').update(realpathSync(root)).digest('hex').slice(0, 16);
  const base = join(home, '.agistack', 'dev');
  for (const dir of [dirname(base), base]) {
    mkdirSync(dir, { recursive: true, mode: 0o700 });
    checkPath(dir, 'directory', 0o022);
  }
  const state = join(base, id);
  if (!stat(state)) {
    // Create trust only together with a brand new private environment. A missing
    // trust file in an existing profile can mean the developer revoked the key.
    const stage = mkdtempSync(join(base, '.init-'));
    try {
      mkdirSync(join(stage, 'keys'), { mode: 0o700 });
      mkdirSync(join(stage, 'archives'), { mode: 0o700 });
      cli('keygen', '--out', join(stage, 'keys', 'publisher.key'));
      const pub = readFileSync(join(stage, 'keys', 'publisher.pub'), 'utf8').trim();
      if (!pub) throw new Error('Missing development publisher public key');
      for (const profile of profiles) {
        const dir = join(stage, 'data', profile, 'profiles', profile);
        mkdirSync(dir, { recursive: true, mode: 0o700 });
        writeFileSync(join(dir, 'trusted_publishers.json'), JSON.stringify([pub]),
          { flag: 'wx', mode: 0o600 });
      }
      renameSync(stage, state);
    } catch (error) {
      rmSync(stage, { force: true, recursive: true });
      // Another launcher may have installed a complete environment first.
      if (!['EEXIST', 'ENOTEMPTY'].includes(error.code) || !stat(state)?.isDirectory()) throw error;
    }
  }
  for (const dir of [state, join(state, 'archives'), join(state, 'keys'), join(state, 'data')]) {
    checkPath(dir, 'directory', 0o077);
  }
  checkPath(join(state, 'keys', 'publisher.key'), 'file', 0o077);
  return state;
}

function projectPaths(root, selector) {
  if (!selector?.trim()) throw new Error('Usage: make plugin-local PLUGIN=<plugin-id|directory|all>');
  const workspace = join(root, 'plugins');
  const isProject = dir => stat(dir)?.isDirectory() && stat(join(dir, 'agistack-plugin.toml'))?.isFile();
  if (selector === 'all') {
    const projects = readdirSync(workspace).sort().map(id => join(workspace, id)).filter(isProject);
    if (!projects.length) throw new Error('No plugin projects under ' + workspace);
    return projects;
  }
  const byId = join(workspace, selector);
  if (basename(selector) === selector && isProject(byId)) return [byId];
  const path = resolve(root, selector);
  if (!isProject(path)) throw new Error('Expected a plugin project with agistack-plugin.toml at ' + path);
  return [path];
}

// Read the simple block sequence used by the two embedded profile files.
// Fail visibly on a format change instead of silently missing offline seeds.
function profileDefaults(root, profile) {
  const path = join(root, 'profiles', profile + '.yaml');
  const lines = readFileSync(path, 'utf8').split(/\r?\n/).map(line => line.replace(/\s*#.*$/, '').trimEnd());
  const start = lines.indexOf('default_plugins:');
  if (start < 0) throw new Error('Missing default_plugins sequence in ' + path);
  const ids = [];
  for (const line of lines.slice(start + 1)) {
    if (!line) continue;
    if (!line.startsWith(' ')) break;
    const item = /^ +- +([a-zA-Z0-9][a-zA-Z0-9._-]*)$/.exec(line);
    if (!item) throw new Error('Invalid default_plugins sequence in ' + path);
    ids.push(item[1]);
  }
  if (!ids.length) throw new Error('Empty default_plugins sequence in ' + path);
  return ids;
}

function missingDefaults(root, profile, archives, data) {
  const marker = join(data, 'profiles', profile, '.bootstrap-state.json');
  if (stat(marker)?.isFile()) {
    try {
      if (JSON.parse(readFileSync(marker, 'utf8')).completed === true) return [];
    } catch {
      // The host reports damaged bootstrap state and handles recovery.
      return [];
    }
  }
  const files = readdirSync(archives, { withFileTypes: true }).filter(item => item.isFile());
  // Match the exact or stable versioned names consumed by find_seed_archive.
  const stable = /^(?:0|[1-9]\d*)(?:\.(?:0|[1-9]\d*)){2}(?:\+[a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)*)?\.agipkg$/;
  return profileDefaults(root, profile).filter(id =>
    !files.some(({ name }) => name === id + '.agipkg' ||
      (name.startsWith(id + '-') && stable.test(name.slice(id.length + 1))))
  ).map(id => join(root, 'plugins', id));
}

export function prepareLocalMarket(mode, args, {
  root = resolve(dirname(script), '..'), home = homedir(), env = process.env, run = execFileSync,
} = {}) {
  if (mode !== 'publish' && !profiles.includes(mode)) throw new Error('Expected publish, cloud or desktop');
  const conflict = args.find(arg => ['--profile', '--data-dir', '--seed-plugins-dir', '--local-market-dir'].includes(arg));
  if (conflict) throw new Error('LOCAL_MARKET=1 manages ' + conflict + ' in an isolated profile');
  const projects = mode === 'publish' ? projectPaths(root, env.PLUGIN) : [];
  const exe = process.platform === 'win32' ? 'agistack-host.exe' : 'agistack-host';
  const host = resolve(root, env.AGISTACK_HOST_BIN || join(env.CARGO_TARGET_DIR || 'target', 'debug', exe));
  const cli = (...params) => run(host, ['plugin', ...params], { cwd: root, env, stdio: 'inherit' });
  const state = stateDirectory(root, home, cli);
  const archives = join(state, 'archives');
  const publish = project => cli('publish', project, '--key', join(state, 'keys', 'publisher.key'),
    '--target', 'dir://' + archives);
  if (mode === 'publish') {
    projects.forEach(publish);
    return { archives };
  }

  const data = join(state, 'data', mode);
  checkPath(data, 'directory', 0o077);
  const skip = args.includes('--disable-external-plugins') ||
    (mode === 'cloud' && (args.includes('--skip-default-plugins') || args.includes('--plugin-package')));
  if (!skip) missingDefaults(root, mode, archives, data).forEach(publish);
  const launchEnv = {
    ...env,
    AGISTACK_HOST_BIN: host,
    AGISTACK_DATA_DIR: data,
    AGISTACK_LOCAL_MARKET_DIR: archives,
    AGISTACK_SEED_PLUGINS_DIR: archives,
  };
  if (mode === 'cloud') {
    return {
      archives, command: host,
      args: ['--profile', 'cloud', '--bind', '127.0.0.1:8000', '--data-dir', data, ...args],
      env: { ...launchEnv, AGISTACK_STORAGE_BACKEND: 'sqlite' },
    };
  }
  return {
    archives, command: 'pnpm', args: ['--filter', '@agistack/desktop', 'start', ...args], env: launchEnv,
  };
}

export function launch(result) {
  if (result.archives) console.log('Local plugin market:', result.archives);
  if (!result.command) return;
  const child = spawn(result.command, result.args, { env: result.env, stdio: 'inherit' });
  for (const signal of ['SIGTERM', 'SIGINT']) {
    process.once(signal, () => child.kill(signal));
  }
  child.on('error', error => {
    console.error(error.message);
    process.exitCode = 1;
  });
  child.on('exit', (status, signal) => {
    process.exitCode = status ?? (signal === 'SIGINT' ? 130 : 1);
  });
}

if (process.argv[1] === script) {
  try {
    launch(prepareLocalMarket(process.argv[2], process.argv.slice(3)));
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
