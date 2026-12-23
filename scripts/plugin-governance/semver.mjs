// Strict SemVer 2.0.0 parsing, comparison, range matching, and monotonic bumping.
// Mirrors crates/plugins/src/compat.rs numeric prerelease and range semantics.

const SEMVER_RE = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/;
const NUMERIC_ID_RE = /^(0|[1-9]\d*)$/;
const LEADING_ZERO_RE = /^0\d+$/;

export const PRERELEASE_TAGS = Object.freeze(['alpha', 'beta', 'rc']);
export const BUMP_LEVELS = Object.freeze(['none', 'patch', 'minor', 'major', 'prerelease', 'graduate']);
const STABLE_RANK = Object.freeze({ none: 0, patch: 1, minor: 2, major: 3 });

export function parseSemver(raw) {
  if (typeof raw !== 'string') throw new Error(`Invalid SemVer: ${String(raw)}`);
  const trimmed = raw.trim();
  const match = SEMVER_RE.exec(trimmed);
  if (!match) throw new Error(`Invalid SemVer: '${raw}'`);
  const [, maj, min, pat, preRaw, buildRaw] = match;
  const prerelease = [];
  if (preRaw !== undefined) {
    for (const part of preRaw.split('.')) {
      if (LEADING_ZERO_RE.test(part)) throw new Error(`Invalid SemVer numeric prerelease identifier: '${raw}'`);
      prerelease.push(NUMERIC_ID_RE.test(part) ? Number.parseInt(part, 10) : part);
    }
  }
  return {
    major: Number.parseInt(maj, 10),
    minor: Number.parseInt(min, 10),
    patch: Number.parseInt(pat, 10),
    prerelease,
    build: buildRaw ?? null,
    raw: trimmed,
  };
}

export function isPrerelease(raw) {
  return parseSemver(raw).prerelease.length > 0;
}

export function compareSemver(a, b) {
  const va = typeof a === 'string' ? parseSemver(a) : a;
  const vb = typeof b === 'string' ? parseSemver(b) : b;
  if (va.major !== vb.major) return va.major < vb.major ? -1 : 1;
  if (va.minor !== vb.minor) return va.minor < vb.minor ? -1 : 1;
  if (va.patch !== vb.patch) return va.patch < vb.patch ? -1 : 1;
  const aPre = va.prerelease;
  const bPre = vb.prerelease;
  if (aPre.length === 0 && bPre.length === 0) return 0;
  if (aPre.length === 0) return 1;
  if (bPre.length === 0) return -1;
  const len = Math.max(aPre.length, bPre.length);
  for (let i = 0; i < len; i += 1) {
    if (i >= aPre.length) return -1;
    if (i >= bPre.length) return 1;
    const x = aPre[i];
    const y = bPre[i];
    if (x === y) continue;
    const xNum = typeof x === 'number';
    const yNum = typeof y === 'number';
    if (xNum && yNum) return x < y ? -1 : 1;
    if (xNum !== yNum) return xNum ? -1 : 1;
    return x < y ? -1 : 1;
  }
  return 0;
}

export function maxSemver(versions) {
  let best = null;
  for (const v of versions) {
    if (!v) continue;
    if (best === null || compareSemver(v, best) > 0) best = v;
  }
  return best;
}

export function maxBumpLevel(levels) {
  let best = 'none';
  for (const lvl of levels) {
    if ((STABLE_RANK[lvl] ?? -1) > STABLE_RANK[best]) best = lvl;
  }
  return best;
}

function parseRangeBase(token) {
  const trimmed = token.trim().replace(/^v/, '');
  const [noBuild] = trimmed.split('+');
  const dash = noBuild.indexOf('-');
  const core = dash >= 0 ? noBuild.slice(0, dash) : noBuild;
  const pre = dash >= 0 ? noBuild.slice(dash + 1) : '';
  const parts = core.split('.');
  if (parts.length < 1 || parts.length > 3) throw new Error(`Invalid SemVer range token: '${token}'`);
  const nums = [0, 0, 0];
  for (let i = 0; i < parts.length; i += 1) {
    if (!/^\d+$/.test(parts[i])) throw new Error(`Invalid SemVer range token: '${token}'`);
    nums[i] = Number.parseInt(parts[i], 10);
  }
  return parseSemver(`${nums[0]}.${nums[1]}.${nums[2]}${pre ? `-${pre}` : ''}`);
}

function matchesComparator(ver, comp) {
  if (comp === '*' || comp === 'x' || comp === 'X') return true;
  if (comp.startsWith('>=')) return compareSemver(ver, parseRangeBase(comp.slice(2))) >= 0;
  if (comp.startsWith('<=')) return compareSemver(ver, parseRangeBase(comp.slice(2))) <= 0;
  if (comp.startsWith('>')) return compareSemver(ver, parseRangeBase(comp.slice(1))) > 0;
  if (comp.startsWith('<')) return compareSemver(ver, parseRangeBase(comp.slice(1))) < 0;
  if (comp.startsWith('^')) {
    const base = parseRangeBase(comp.slice(1));
    if (compareSemver(ver, base) < 0) return false;
    if (base.major > 0) return ver.major === base.major;
    if (base.minor > 0) return ver.major === 0 && ver.minor === base.minor;
    return ver.major === 0 && ver.minor === 0 && ver.patch === base.patch;
  }
  if (comp.startsWith('~')) {
    const base = parseRangeBase(comp.slice(1));
    return compareSemver(ver, base) >= 0 && ver.major === base.major && ver.minor === base.minor;
  }
  const rest = comp.startsWith('=') ? comp.slice(1) : comp;
  return compareSemver(ver, parseRangeBase(rest)) === 0;
}

export function satisfiesRange(version, range) {
  const ver = parseSemver(version);
  const trimmed = (range ?? '').trim();
  if (!trimmed || trimmed === '*' || trimmed.toLowerCase() === 'latest') return true;
  for (const orClause of trimmed.split('||')) {
    const clause = orClause.trim();
    if (!clause) continue;
    const tokens = clause.split(/[\s,]+/).filter(Boolean);
    if (tokens.every((tok) => matchesComparator(ver, tok))) return true;
  }
  return false;
}

function nextCoreFromStable(v, level) {
  if (level === 'major') return `${v.major + 1}.0.0`;
  if (level === 'minor') return `${v.major}.${v.minor + 1}.0`;
  if (level === 'patch') return `${v.major}.${v.minor}.${v.patch + 1}`;
  throw new Error(`Unsupported stable bump level: '${level}'`);
}

function bumpStableAbove(base, level) {
  if (base.prerelease.length === 0) return nextCoreFromStable(base, level);
  const core = `${base.major}.${base.minor}.${base.patch}`;
  if (level === 'patch') return core;
  if (level === 'minor') return base.patch === 0 ? core : `${base.major}.${base.minor + 1}.0`;
  if (level === 'major') return base.minor === 0 && base.patch === 0 ? core : `${base.major + 1}.0.0`;
  throw new Error(`Unsupported stable bump level: '${level}'`);
}

export function bumpVersion({
  current,
  publishedFloor = null,
  level,
  prereleaseTag = null,
  targetLevel = 'patch',
}) {
  const cur = parseSemver(current);
  const floor = publishedFloor ? parseSemver(publishedFloor) : null;
  if (level === 'none') return cur.raw;

  if (level === 'graduate') {
    if (cur.prerelease.length === 0) {
      throw new Error(`Cannot graduate '${current}': version is not a prerelease`);
    }
    const target = `${cur.major}.${cur.minor}.${cur.patch}`;
    if (floor && compareSemver(target, floor) <= 0) {
      throw new Error(`Cannot graduate '${current}' to '${target}': published floor is already '${floor.raw}'`);
    }
    return target;
  }

  const effectiveBase = floor && compareSemver(floor, cur) > 0 ? floor : cur;

  if (level === 'patch' || level === 'minor' || level === 'major') {
    return bumpStableAbove(effectiveBase, level);
  }

  if (level === 'prerelease') {
    if (!PRERELEASE_TAGS.includes(prereleaseTag)) {
      throw new Error(`Unsupported prerelease tag '${prereleaseTag}' (expected: ${PRERELEASE_TAGS.join(', ')})`);
    }
    const nextRank = PRERELEASE_TAGS.indexOf(prereleaseTag);
    if (effectiveBase.prerelease.length === 0) {
      const nextCore = nextCoreFromStable(effectiveBase, targetLevel);
      return `${nextCore}-${prereleaseTag}.1`;
    }
    const curCore = `${effectiveBase.major}.${effectiveBase.minor}.${effectiveBase.patch}`;
    const escalated = targetLevel === 'major'
      ? (effectiveBase.minor === 0 && effectiveBase.patch === 0 ? curCore : `${effectiveBase.major + 1}.0.0`)
      : targetLevel === 'minor'
        ? (effectiveBase.patch === 0 ? curCore : `${effectiveBase.major}.${effectiveBase.minor + 1}.0`)
        : curCore;
    if (escalated !== curCore) {
      return `${escalated}-${prereleaseTag}.1`;
    }
    const [curTag, curNum] = effectiveBase.prerelease;
    const curRank = typeof curTag === 'string' ? PRERELEASE_TAGS.indexOf(curTag) : -1;
    if (curRank < 0 || typeof curNum !== 'number') {
      return `${curCore}-${prereleaseTag}.1`;
    }
    if (nextRank < curRank) {
      throw new Error(`Cannot regress prerelease tag from '${curTag}' to '${prereleaseTag}' on ${curCore}`);
    }
    if (nextRank > curRank) {
      return `${curCore}-${prereleaseTag}.1`;
    }
    return `${curCore}-${prereleaseTag}.${curNum + 1}`;
  }

  throw new Error(`Unsupported bump level: '${level}'`);
}
