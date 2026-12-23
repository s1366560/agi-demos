// Conflict-free .changesets/*.json loader and strict schema v1 validator.
import { createHash } from 'node:crypto';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { BUMP_LEVELS, PRERELEASE_TAGS } from './semver.mjs';

const VALID_ID_RE = /^[a-z0-9][a-z0-9._-]{0,127}$/;
const TARGET_LEVELS = new Set(['patch', 'minor', 'major']);

function validateEntry(entry, file, knownPluginIds) {
  if (!entry || typeof entry !== 'object' || Array.isArray(entry)) {
    throw new Error(`${file}: each change entry must be a JSON object`);
  }
  const pluginId = entry.plugin_id;
  if (typeof pluginId !== 'string' || !VALID_ID_RE.test(pluginId)) {
    throw new Error(`${file}: invalid plugin_id '${String(pluginId)}'`);
  }
  const initial = entry.initial === true;
  if (!initial && knownPluginIds && !knownPluginIds.has(pluginId)) {
    throw new Error(`${file}: unknown plugin_id '${pluginId}' (set initial: true for a brand-new plugin)`);
  }
  const bump = entry.bump;
  if (!BUMP_LEVELS.includes(bump)) {
    throw new Error(`${file}: invalid bump '${String(bump)}' for ${pluginId}`);
  }
  const prereleaseTag = entry.prerelease_tag ?? null;
  if (bump === 'prerelease') {
    if (!PRERELEASE_TAGS.includes(prereleaseTag)) {
      throw new Error(`${file}: prerelease bump for ${pluginId} requires prerelease_tag in [${PRERELEASE_TAGS.join(', ')}]`);
    }
  } else if (prereleaseTag !== null) {
    throw new Error(`${file}: prerelease_tag is only allowed when bump is 'prerelease' (${pluginId})`);
  }
  const targetLevel = entry.target_level ?? 'patch';
  if (!TARGET_LEVELS.has(targetLevel)) {
    throw new Error(`${file}: invalid target_level '${String(targetLevel)}' for ${pluginId}`);
  }
  return {
    plugin_id: pluginId,
    bump,
    prerelease_tag: prereleaseTag,
    target_level: targetLevel,
    initial,
    revert_of: typeof entry.revert_of === 'string' && entry.revert_of.trim() ? entry.revert_of.trim() : null,
    reason: typeof entry.reason === 'string' ? entry.reason.trim() : '',
  };
}

export function loadChangesets(repoRoot, { changesetsDir = '.changesets', knownPluginIds = null } = {}) {
  const dir = path.join(path.resolve(repoRoot), changesetsDir);
  if (!existsSync(dir)) {
    return { files: [], byPlugin: new Map(), errors: [] };
  }
  const entries = readdirSync(dir, { withFileTypes: true })
    .filter((d) => d.isFile() && d.name.endsWith('.json'))
    .map((d) => d.name)
    .sort();

  const files = [];
  const byPlugin = new Map();
  const seenIds = new Set();

  for (const name of entries) {
    const rel = `${changesetsDir}/${name}`;
    const raw = readFileSync(path.join(dir, name), 'utf8');
    const doc = JSON.parse(raw);
    if (!doc || typeof doc !== 'object' || Array.isArray(doc)) {
      throw new Error(`${rel}: changeset root must be a JSON object`);
    }
    if (doc.schema_version !== 1) {
      throw new Error(`${rel}: unsupported schema_version '${String(doc.schema_version)}' (expected 1)`);
    }
    if (typeof doc.id !== 'string' || !VALID_ID_RE.test(doc.id)) {
      throw new Error(`${rel}: invalid changeset id '${String(doc.id)}'`);
    }
    if (seenIds.has(doc.id)) {
      throw new Error(`${rel}: duplicate changeset id '${doc.id}'`);
    }
    seenIds.add(doc.id);
    if (typeof doc.summary !== 'string' || !doc.summary.trim()) {
      throw new Error(`${rel}: changeset summary must be non-empty`);
    }
    if (!Array.isArray(doc.changes) || doc.changes.length === 0) {
      throw new Error(`${rel}: changeset must declare at least one change entry`);
    }

    const changes = doc.changes.map((c) => validateEntry(c, rel, knownPluginIds));
    const sha256 = createHash('sha256').update(raw).digest('hex');
    const record = {
      file: rel,
      id: doc.id,
      summary: doc.summary.trim(),
      sha256,
      changes,
    };
    files.push(record);

    for (const change of changes) {
      if (!byPlugin.has(change.plugin_id)) byPlugin.set(change.plugin_id, []);
      byPlugin.get(change.plugin_id).push({
        changeset_id: record.id,
        file: rel,
        summary: record.summary,
        ...change,
      });
    }
  }

  return { files, byPlugin, errors: [] };
}
