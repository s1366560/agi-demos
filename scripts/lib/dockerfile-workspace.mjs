import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';

export const WORKSPACE_DOCKERFILES = [
  'Dockerfile',
  'Dockerfile.operator',
  'Dockerfile.backup',
];

function normalizePath(value) {
  return value.replace(/^\.\//, '').replace(/\/+$/, '') || '.';
}

function stripTomlComment(line) {
  let inString = false;
  let escaped = false;
  for (let i = 0; i < line.length; i += 1) {
    const ch = line[i];
    if (inString) {
      if (escaped) {
        escaped = false;
      } else if (ch === '\\') {
        escaped = true;
      } else if (ch === '"') {
        inString = false;
      }
    } else if (ch === '"') {
      inString = true;
    } else if (ch === '#') {
      return line.slice(0, i);
    }
  }
  return line;
}

export function parseWorkspaceMembers(cargoTomlText) {
  const cleaned = cargoTomlText
    .split(/\r?\n/)
    .map(stripTomlComment)
    .join('\n');
  const workspaceSection = cleaned.match(
    /^\[workspace\]\s*$([\s\S]*?)(?=^\[[^\]]+\]\s*$|(?![\s\S]))/m,
  );
  if (!workspaceSection) {
    return null;
  }
  const membersMatch = workspaceSection[1].match(/\bmembers\s*=\s*\[([\s\S]*?)\]/);
  if (!membersMatch) {
    return null;
  }
  const members = [];
  for (const match of membersMatch[1].matchAll(/"([^"]+)"/g)) {
    members.push(normalizePath(match[1]));
  }
  return members;
}

function joinDockerfileContinuations(text) {
  const rawLines = text.split(/\r?\n/);
  const logical = [];
  let current = '';
  for (const rawLine of rawLines) {
    const trimmed = rawLine.trim();
    if (!current && (!trimmed || trimmed.startsWith('#'))) {
      continue;
    }
    if (trimmed.endsWith('\\')) {
      current += `${trimmed.slice(0, -1)} `;
    } else {
      logical.push((current + trimmed).trim());
      current = '';
    }
  }
  if (current.trim()) {
    logical.push(current.trim());
  }
  return logical;
}

function parseCopySources(rest) {
  let remaining = rest.trim();
  while (remaining.startsWith('--')) {
    const spaceIdx = remaining.search(/\s/);
    if (spaceIdx === -1) {
      return [];
    }
    const flag = remaining.slice(0, spaceIdx);
    if (flag.startsWith('--from=')) {
      return [];
    }
    remaining = remaining.slice(spaceIdx).trim();
  }
  if (remaining.startsWith('[')) {
    try {
      const parsed = JSON.parse(remaining);
      if (Array.isArray(parsed) && parsed.length >= 2) {
        return parsed.slice(0, -1).map((item) => normalizePath(String(item)));
      }
    } catch {
      return [];
    }
    return [];
  }
  const tokens = remaining.split(/\s+/).filter(Boolean);
  if (tokens.length < 2) {
    return [];
  }
  return tokens.slice(0, -1).map(normalizePath);
}

export function extractRustBuilderCopySources(dockerfileText) {
  const lines = joinDockerfileContinuations(dockerfileText);
  let inRustBuilder = false;
  let foundRustBuilder = false;
  const sources = [];

  for (const line of lines) {
    const fromMatch = line.match(/^FROM\s+(.+)$/i);
    if (fromMatch) {
      inRustBuilder = /\bAS\s+rust-builder\b/i.test(fromMatch[1]);
      if (inRustBuilder) {
        foundRustBuilder = true;
      }
      continue;
    }
    if (!inRustBuilder) {
      continue;
    }
    const copyMatch = line.match(/^COPY\s+(.+)$/i);
    if (copyMatch) {
      sources.push(...parseCopySources(copyMatch[1]));
    }
  }

  return foundRustBuilder ? sources : null;
}

function isPathCovered(targetPath, copySources) {
  const normalizedTarget = normalizePath(targetPath);
  return copySources.some((src) => {
    if (src === '.') {
      return true;
    }
    return normalizedTarget === src || normalizedTarget.startsWith(`${src}/`);
  });
}

export function checkDockerfilesWorkspaceMembers(
  repoRoot,
  failures,
  dockerfileNames = WORKSPACE_DOCKERFILES,
) {
  const cargoPath = path.join(repoRoot, 'Cargo.toml');
  if (!existsSync(cargoPath)) {
    failures.push('Cargo.toml missing (cannot verify Dockerfile workspace members)');
    return;
  }
  const members = parseWorkspaceMembers(readFileSync(cargoPath, 'utf8'));
  if (!members || members.length === 0) {
    failures.push('Cargo.toml missing non-empty [workspace].members list');
    return;
  }

  for (const name of dockerfileNames) {
    const dfPath = path.join(repoRoot, name);
    if (!existsSync(dfPath)) {
      failures.push(`${name}: missing required container build definition`);
      continue;
    }
    const sources = extractRustBuilderCopySources(readFileSync(dfPath, 'utf8'));
    if (!sources) {
      failures.push(`${name}: missing 'AS rust-builder' stage`);
      continue;
    }
    for (const requiredFile of ['Cargo.toml', 'Cargo.lock']) {
      if (!isPathCovered(requiredFile, sources)) {
        failures.push(`${name}: rust-builder stage is missing '${requiredFile}'`);
      }
    }
    const missing = members.filter((member) => !isPathCovered(member, sources));
    if (missing.length > 0) {
      failures.push(
        `${name}: rust-builder stage is missing Cargo workspace member(s): ${missing.join(', ')}`,
      );
    }
  }
}
