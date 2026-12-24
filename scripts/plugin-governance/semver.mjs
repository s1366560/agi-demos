// Strict SemVer 2.0.0 parsing, comparison, Rust-parity range matching, and monotonic bumping.
// Mirrors crates/runtime/src/host_capabilities.rs::contract_version_satisfies and
// crates/plugins/src/compat.rs numeric prerelease and range semantics.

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

function parseRangeBasePartial(token) {
  const trimmed = token.trim().replace(/^v/, '');
  if (!trimmed) throw new Error(`Invalid SemVer range token: '${token}'`);
  const [noBuild] = trimmed.split('+');
  const dash = noBuild.indexOf('-');
  const core = dash >= 0 ? noBuild.slice(0, dash) : noBuild;
  const pre = dash >= 0 ? noBuild.slice(dash + 1) : null;
  if (pre !== null && !pre) throw new Error(`Invalid SemVer range token: '${token}'`);
  const parts = core.split('.');
  if (parts.length < 1 || parts.length > 3) throw new Error(`Invalid SemVer range token: '${token}'`);
  if (parts.length < 3 && pre !== null) throw new Error(`Invalid SemVer range token: '${token}'`);
  const nums = [0, 0, 0];
  for (let i = 0; i < parts.length; i += 1) {
    if (!NUMERIC_ID_RE.test(parts[i])) throw new Error(`Invalid SemVer range token: '${token}'`);
    nums[i] = Number.parseInt(parts[i], 10);
  }
  const ver = parseSemver(`${nums[0]}.${nums[1]}.${nums[2]}${pre !== null ? `-${pre}` : ''}`);
  return { ver, prec: parts.length };
}

function sameCorePrerelease(ver, base) {
  return base.prerelease.length > 0
    && ver.major === base.major
    && ver.minor === base.minor
    && ver.patch === base.patch;
}

function nextBound(base, prec) {
  if (prec === 1) return { major: base.major + 1, minor: 0, patch: 0, prerelease: [], build: null, raw: `${base.major + 1}.0.0` };
  if (prec === 2) return { major: base.major, minor: base.minor + 1, patch: 0, prerelease: [], build: null, raw: `${base.major}.${base.minor + 1}.0` };
  return { major: base.major, minor: base.minor, patch: base.patch + 1, prerelease: [], build: null, raw: `${base.major}.${base.minor}.${base.patch + 1}` };
}

function belowCore(ver, bound) {
  if (ver.major !== bound.major) return ver.major < bound.major;
  if (ver.minor !== bound.minor) return ver.minor < bound.minor;
  return ver.patch < bound.patch;
}

function matchesComparator(ver, comp) {
  if (comp === '*' || comp === 'x' || comp === 'X') {
    return { matched: true, optIn: false };
  }
  if (comp.startsWith('>=')) {
    const { ver: base } = parseRangeBasePartial(comp.slice(2));
    return { matched: compareSemver(ver, base) >= 0, optIn: sameCorePrerelease(ver, base) };
  }
  if (comp.startsWith('<=')) {
    const { ver: base, prec } = parseRangeBasePartial(comp.slice(2));
    const matched = prec < 3 ? belowCore(ver, nextBound(base, prec)) : compareSemver(ver, base) <= 0;
    return { matched, optIn: sameCorePrerelease(ver, base) };
  }
  if (comp.startsWith('>')) {
    const { ver: base, prec } = parseRangeBasePartial(comp.slice(1));
    const matched = prec < 3 ? compareSemver(ver, nextBound(base, prec)) >= 0 : compareSemver(ver, base) > 0;
    return { matched, optIn: sameCorePrerelease(ver, base) };
  }
  if (comp.startsWith('<')) {
    const { ver: base, prec } = parseRangeBasePartial(comp.slice(1));
    const matched = prec < 3 ? belowCore(ver, base) : compareSemver(ver, base) < 0;
    return { matched, optIn: sameCorePrerelease(ver, base) };
  }
  if (comp.startsWith('^')) {
    const { ver: base, prec } = parseRangeBasePartial(comp.slice(1));
    const upperPrec = (base.major > 0 || prec === 1) ? 1 : (base.minor > 0 || prec === 2) ? 2 : 3;
    const upper = nextBound(base, upperPrec);
    const matched = compareSemver(ver, base) >= 0 && belowCore(ver, upper);
    return { matched, optIn: sameCorePrerelease(ver, base) };
  }
  if (comp.startsWith('~')) {
    const { ver: base, prec } = parseRangeBasePartial(comp.slice(1));
    const upperPrec = prec === 1 ? 1 : 2;
    const upper = nextBound(base, upperPrec);
    const matched = compareSemver(ver, base) >= 0 && belowCore(ver, upper);
    return { matched, optIn: sameCorePrerelease(ver, base) };
  }
  if (comp.startsWith('==')) {
    throw new Error(`Invalid SemVer range token: '${comp}'`);
  }
  const rest = comp.startsWith('=') ? comp.slice(1) : comp;
  const { ver: base, prec } = parseRangeBasePartial(rest);
  const matched = prec < 3
    ? (compareSemver(ver, base) >= 0 && belowCore(ver, nextBound(base, prec)))
    : compareSemver(ver, base) === 0;
  return { matched, optIn: sameCorePrerelease(ver, base) };
}

export function satisfiesRange(version, range) {
  const ver = parseSemver(version);
  if (typeof range !== 'string') {
    throw new Error(`Invalid SemVer range: ${String(range)}`);
  }
  const trimmed = range.trim();
  if (!trimmed) {
    throw new Error('Invalid SemVer range: range must not be empty');
  }
  if (trimmed === '*') {
    return ver.prerelease.length === 0;
  }
  let matchedAny = false;
  const orClauses = trimmed.split('||');
  for (const rawClause of orClauses) {
    const clause = rawClause.trim();
    if (!clause) {
      throw new Error(`Invalid SemVer range '${range}': empty OR clause`);
    }
    const tokens = clause.split(/[\s,]+/).filter(Boolean);
    if (tokens.length === 0) {
      throw new Error(`Invalid SemVer range '${range}': empty comparator`);
    }
    let allOk = true;
    let prereleaseOptedIn = ver.prerelease.length === 0;
    for (const tok of tokens) {
      const { matched, optIn } = matchesComparator(ver, tok);
      if (optIn) prereleaseOptedIn = true;
      if (!matched) allOk = false;
    }
    if (allOk && prereleaseOptedIn) matchedAny = true;
  }
  return matchedAny;
}

export function validateSemverRange(range) {
  satisfiesRange('0.0.0', range);
}

export function trySatisfiesRange(version, range) {
  try {
    return { ok: true, matched: satisfiesRange(version, range), error: null };
  } catch (err) {
    return {
      ok: false,
      matched: false,
      error: err instanceof Error ? err.message : String(err),
    };
  }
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
