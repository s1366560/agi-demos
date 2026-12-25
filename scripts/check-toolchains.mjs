#!/usr/bin/env node
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const EXCLUDED_DIRS = new Set(['node_modules', 'target', 'dist', '.git']);

function readText(root, rel, failures) {
  const full = path.join(root, rel);
  if (!existsSync(full)) {
    failures.push(`${rel}: required toolchain file is missing`);
    return null;
  }
  return readFileSync(full, 'utf8');
}

function walkFiles(dir, match, out = []) {
  if (!existsSync(dir)) return out;
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (entry.isDirectory()) {
      if (!EXCLUDED_DIRS.has(entry.name)) walkFiles(path.join(dir, entry.name), match, out);
    } else if (match(entry.name)) {
      out.push(path.join(dir, entry.name));
    }
  }
  return out;
}

function parseWorkspaceMembers(cargoToml) {
  const block = cargoToml.match(/members\s*=\s*\[([\s\S]*?)\]/);
  if (!block) return [];
  return [...block[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
}

function parsePackageSection(cargoToml, section) {
  const header = `[${section}]`;
  const lines = cargoToml.split(/\r?\n/);
  let inSection = false;
  const body = [];
  for (const line of lines) {
    const trimmed = line.trim();
    if (trimmed.startsWith('[') && trimmed.endsWith(']')) {
      if (inSection) break;
      if (trimmed === header) inSection = true;
      continue;
    }
    if (inSection) body.push(line);
  }
  return body.join('\n');
}

function checkCargoWorkspace(root, rustVersion, failures) {
  const rootToml = readText(root, 'Cargo.toml', failures);
  if (!rootToml) return [];

  const wsPkg = parsePackageSection(rootToml, 'workspace.package');
  const edition = wsPkg.match(/^edition\s*=\s*"([^"]+)"/m)?.[1];
  const rootRustVersion = wsPkg.match(/^rust-version\s*=\s*"([^"]+)"/m)?.[1];
  if (!edition) failures.push('Cargo.toml: missing [workspace.package] edition');
  if (rootRustVersion !== rustVersion) {
    failures.push(`Cargo.toml: [workspace.package] rust-version="${rootRustVersion ?? 'missing'}" does not match rust-toolchain.toml channel="${rustVersion}"`);
  }

  const members = parseWorkspaceMembers(rootToml);
  for (const member of members) {
    const rel = `${member}/Cargo.toml`;
    const content = readText(root, rel, failures);
    if (!content) continue;
    const pkg = parsePackageSection(content, 'package');
    if (member.startsWith('plugins/')) {
      if (/^(edition|rust-version)\.workspace\s*=/m.test(pkg)) {
        failures.push(`${rel}: plugin crates must declare explicit edition and rust-version (standalone E2E builds cannot inherit workspace fields)`);
      }
      const ed = pkg.match(/^edition\s*=\s*"([^"]+)"/m)?.[1];
      const rv = pkg.match(/^rust-version\s*=\s*"([^"]+)"/m)?.[1];
      if (edition && ed !== edition) {
        failures.push(`${rel}: expected explicit edition = "${edition}", found "${ed ?? 'missing'}"`);
      }
      if (rv !== rustVersion) {
        failures.push(`${rel}: expected explicit rust-version = "${rustVersion}", found "${rv ?? 'missing'}"`);
      }
    } else {
      if (!/^edition\.workspace\s*=\s*true$/m.test(pkg)) {
        failures.push(`${rel}: expected edition.workspace = true`);
      }
      if (!/^rust-version\.workspace\s*=\s*true$/m.test(pkg)) {
        failures.push(`${rel}: expected rust-version.workspace = true`);
      }
    }
  }
  return members;
}

function escapeRegExp(value) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function extractDockerfileStage(content, stageName) {
  const lines = content.split(/\r?\n/);
  const stageRe = new RegExp(`^FROM\\s+\\S+\\s+AS\\s+${escapeRegExp(stageName)}\\b`, 'i');
  let inStage = false;
  const body = [];
  for (const line of lines) {
    if (/^FROM\s+/i.test(line)) {
      if (inStage) break;
      if (stageRe.test(line)) inStage = true;
      continue;
    }
    if (inStage) body.push(line);
  }
  return body.join('\n');
}

function checkDockerfile(root, rustVersion, nodeMajor, members, failures) {
  const content = readText(root, 'Dockerfile', failures);
  if (content === null) return null;

  if (!new RegExp(`^FROM\\s+node:${nodeMajor}-slim\\s+AS\\s+web-builder\\b`, 'm').test(content)) {
    failures.push(`Dockerfile: expected "FROM node:${nodeMajor}-slim AS web-builder"`);
  }
  if (/\bcorepack\b/i.test(content)) {
    failures.push('Dockerfile: corepack is removed in Node.js 25+; install pnpm directly with npm');
  }
  const pnpmVersion = content.match(/\bpnpm@([0-9]+\.[0-9]+\.[0-9]+)\b/)?.[1] ?? null;
  if (!pnpmVersion) {
    failures.push('Dockerfile: expected pinned pnpm@<x.y.z> installation');
  }
  if (!new RegExp(`^FROM\\s+rust:${escapeRegExp(rustVersion)}-trixie\\s+AS\\s+rust-builder\\b`, 'm').test(content)) {
    failures.push(`Dockerfile: expected "FROM rust:${rustVersion}-trixie AS rust-builder"`);
  }
  if (!/^FROM\s+debian:trixie-slim\s+AS\s+runtime\b/m.test(content)) {
    failures.push('Dockerfile: expected "FROM debian:trixie-slim AS runtime" to match rust-builder glibc');
  }

  const rustStage = extractDockerfileStage(content, 'rust-builder');
  const requiredDirs = [...new Set(members.map((m) =>
    (m.startsWith('apps/') ? m.split('/').slice(0, 2).join('/') : m.split('/')[0]),
  ))].sort();
  for (const dir of requiredDirs) {
    const escaped = escapeRegExp(dir);
    const copyRe = new RegExp(`^COPY\\s+${escaped}\\s+${escaped}\\s*$`, 'm');
    if (!copyRe.test(rustStage)) {
      failures.push(`Dockerfile: missing "COPY ${dir} ${dir}" in rust-builder required by Cargo workspace members`);
    }
  }
  return pnpmVersion;
}

function extractWorkflowSteps(content, usesPrefix) {
  const lines = content.split(/\r?\n/);
  const steps = [];
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    const match = line.match(/^(\s*)(?:-\s*)?uses:\s*(\S+)/);
    if (!match || !match[2].startsWith(usesPrefix)) continue;
    const baseIndent = match[1].length;
    const block = [line];
    for (let j = i + 1; j < lines.length; j += 1) {
      const next = lines[j];
      const trimmed = next.trim();
      if (!trimmed || trimmed.startsWith('#')) {
        block.push(next);
        continue;
      }
      const indent = next.match(/^(\s*)/)[1].length;
      if (indent < baseIndent || (indent === baseIndent && trimmed.startsWith('- '))) break;
      block.push(next);
    }
    steps.push(block.join('\n'));
  }
  return steps;
}

function checkWorkflows(root, rustVersion, pnpmVersion, failures) {
  const wfDir = path.join(root, '.github/workflows');
  if (!existsSync(wfDir)) return;
  const files = readdirSync(wfDir).filter((f) => f.endsWith('.yml') || f.endsWith('.yaml')).sort();

  for (const file of files) {
    const rel = `.github/workflows/${file}`;
    const content = readFileSync(path.join(wfDir, file), 'utf8');

    for (const match of content.matchAll(/uses:\s*dtolnay\/rust-toolchain@([^\s]+)/g)) {
      if (match[1] !== rustVersion) {
        failures.push(`${rel}: expected uses: dtolnay/rust-toolchain@${rustVersion}, found @${match[1]}`);
      }
    }
    if (/^\s+node-version:/m.test(content)) {
      failures.push(`${rel}: use node-version-file: .node-version instead of hardcoded node-version`);
    }
    for (const step of extractWorkflowSteps(content, 'actions/setup-node@')) {
      if (!/(?:^|\n)\s+node-version-file:\s*['"]?\.node-version['"]?/.test(step)) {
        failures.push(`${rel}: actions/setup-node must set node-version-file: .node-version`);
      }
    }
    if (pnpmVersion) {
      for (const step of extractWorkflowSteps(content, 'pnpm/action-setup@')) {
        const ver = step.match(/(?:^|\n)\s+version:\s*['"]?([^\s'"]+)['"]?/)?.[1];
        if (ver !== pnpmVersion) {
          failures.push(`${rel}: pnpm/action-setup version="${ver ?? 'missing'}" must match Dockerfile pnpm@${pnpmVersion}`);
        }
      }
    }
    for (const old of content.matchAll(/uses:\s*(actions\/(?:checkout|setup-node|upload-artifact|download-artifact|deploy-pages)@v[1-4]|pnpm\/action-setup@v[1-4]|actions\/upload-pages-artifact@v[1-3])\b/g)) {
      failures.push(`${rel}: outdated Node 20 GitHub Action "${old[1]}"`);
    }
  }
}

function checkNodeTypes(root, nodeMajor, failures) {
  const pkgFiles = [];
  for (const dir of ['apps', 'packages', 'plugins']) {
    walkFiles(path.join(root, dir), (name) => name === 'package.json', pkgFiles);
  }
  const majorRe = new RegExp(`^\\^?${nodeMajor}\\.`);
  for (const file of pkgFiles.sort()) {
    const rel = path.relative(root, file).split(path.sep).join('/');
    const pkg = JSON.parse(readFileSync(file, 'utf8'));
    for (const section of ['dependencies', 'devDependencies', 'peerDependencies', 'optionalDependencies']) {
      const spec = pkg[section]?.['@types/node'];
      if (spec && !majorRe.test(spec)) {
        failures.push(`${rel}: @types/node "${spec}" must target Node.js major ${nodeMajor}`);
      }
    }
  }

  const wsFile = path.join(root, 'pnpm-workspace.yaml');
  if (existsSync(wsFile)) {
    const lines = readFileSync(wsFile, 'utf8').split(/\r?\n/);
    let inOverrides = false;
    for (const line of lines) {
      if (/^overrides:\s*$/.test(line)) {
        inOverrides = true;
        continue;
      }
      if (inOverrides && line.trim() && !/^\s+/.test(line)) {
        inOverrides = false;
      }
      if (inOverrides) {
        const match = line.match(/^\s+['"]?@types\/node['"]?:\s*['"]?([^\s'"]+)['"]?/);
        if (match && !majorRe.test(match[1])) {
          failures.push(`pnpm-workspace.yaml: overrides @types/node "${match[1]}" must target Node.js major ${nodeMajor}`);
        }
      }
    }
  }
}

function checkReadme(root, rustVersion, nodeMajor, failures) {
  const content = readText(root, 'README.md', failures);
  if (content === null) return;
  if (!new RegExp(`Rust\\s+${escapeRegExp(rustVersion)}\\b`).test(content)) {
    failures.push(`README.md: Prerequisites must reference Rust ${rustVersion}`);
  }
  if (!new RegExp(`Node\\.js\\s+${nodeMajor}\\b`).test(content)) {
    failures.push(`README.md: Prerequisites must reference Node.js ${nodeMajor}`);
  }
}

function readWorkspaceOverrides(wsFile) {
  const overrides = new Map();
  if (!existsSync(wsFile)) return overrides;
  const lines = readFileSync(wsFile, 'utf8').split(/\r?\n/);
  let inOverrides = false;
  for (const line of lines) {
    if (/^overrides:\s*$/.test(line)) {
      inOverrides = true;
      continue;
    }
    if (inOverrides && line.trim() && !/^\s+/.test(line)) inOverrides = false;
    if (!inOverrides || /^\s*#/.test(line)) continue;
    const match = line.match(/^\s+['"]?([^'":]+)['"]?:\s*['"]?([^\s'"]+)['"]?/);
    if (match) overrides.set(match[1].trim(), match[2]);
  }
  return overrides;
}

// Electron < 40 installs with extract-zip@2, whose yauzl@2 dependency silently
// stops extracting on Node.js 26 and leaves dist/ incomplete (no path.txt).
function checkElectronExtraction(root, nodeMajor, failures) {
  if (Number(nodeMajor) < 26) return;
  const desktopPkgPath = path.join(root, 'apps/desktop/package.json');
  if (!existsSync(desktopPkgPath)) return;
  let pkg;
  try {
    pkg = JSON.parse(readFileSync(desktopPkgPath, 'utf8'));
  } catch {
    failures.push('apps/desktop/package.json: invalid JSON');
    return;
  }
  const spec = pkg.devDependencies?.electron ?? pkg.dependencies?.electron;
  const electronMajor = Number(spec?.match(/(\d+)/)?.[1]);
  if (!spec || !electronMajor || electronMajor >= 40) return;
  const yauzl = readWorkspaceOverrides(path.join(root, 'pnpm-workspace.yaml')).get('extract-zip>yauzl');
  const yauzlMajor = Number(yauzl?.match(/(\d+)/)?.[1]);
  if (!yauzlMajor || yauzlMajor < 3) {
    failures.push(
      `apps/desktop: electron ${electronMajor} installs with extract-zip@2, whose yauzl@2 extraction silently stops on Node.js ${nodeMajor}; ` +
        'add pnpm-workspace.yaml overrides "extract-zip>yauzl": "3.4.0" or upgrade electron to >=40',
    );
  }
}

export function checkToolchains(repoRoot) {
  const failures = [];
  const toolchainToml = readText(repoRoot, 'rust-toolchain.toml', failures);
  const rustVersion = toolchainToml?.match(/^channel\s*=\s*"([^"]+)"/m)?.[1] ?? null;
  if (toolchainToml !== null && !rustVersion) {
    failures.push('rust-toolchain.toml: missing channel = "<version>"');
  }

  const nodeFile = readText(repoRoot, '.node-version', failures);
  const nodeVersion = nodeFile?.trim() ?? null;
  const nodeMajor = nodeVersion?.match(/^(\d+)\.\d+\.\d+$/)?.[1] ?? null;
  if (nodeFile !== null && !nodeMajor) {
    failures.push(`.node-version: expected semantic version like "26.15.1", found "${nodeVersion}"`);
  }

  const members = rustVersion ? checkCargoWorkspace(repoRoot, rustVersion, failures) : [];
  const pnpmVersion = rustVersion && nodeMajor
    ? checkDockerfile(repoRoot, rustVersion, nodeMajor, members, failures)
    : null;
  if (rustVersion) checkWorkflows(repoRoot, rustVersion, pnpmVersion, failures);
  if (nodeMajor) {
    checkNodeTypes(repoRoot, nodeMajor, failures);
    checkElectronExtraction(repoRoot, nodeMajor, failures);
  }
  if (rustVersion && nodeMajor) checkReadme(repoRoot, rustVersion, nodeMajor, failures);

  return {
    ok: failures.length === 0,
    rustVersion,
    nodeVersion,
    pnpmVersion,
    failures,
  };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
  const result = checkToolchains(repoRoot);
  if (!result.ok) {
    console.error(`Toolchain consistency check FAILED (${result.failures.length} violation(s)):`);
    for (const failure of result.failures) {
      console.error(`  - ${failure}`);
    }
    process.exit(1);
  }
  console.log(`Toolchain consistency check PASSED: Rust ${result.rustVersion}, Node.js ${result.nodeVersion}, pnpm ${result.pnpmVersion}`);
}
