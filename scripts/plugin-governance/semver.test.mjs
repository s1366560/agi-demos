import assert from 'node:assert/strict';
import test from 'node:test';
import {
  bumpVersion,
  compareSemver,
  isPrerelease,
  maxSemver,
  parseSemver,
  satisfiesRange,
  trySatisfiesRange,
  validateSemverRange,
} from './semver.mjs';

test('parseSemver parses stable, prerelease, and build metadata strictly', () => {
  assert.deepEqual(parseSemver('0.3.13'), {
    major: 0, minor: 3, patch: 13, prerelease: [], build: null, raw: '0.3.13',
  });
  assert.deepEqual(parseSemver('0.4.0-rc.2'), {
    major: 0, minor: 4, patch: 0, prerelease: ['rc', 2], build: null, raw: '0.4.0-rc.2',
  });
  assert.deepEqual(parseSemver('1.2.3-beta.10+meta.1'), {
    major: 1, minor: 2, patch: 3, prerelease: ['beta', 10], build: 'meta.1', raw: '1.2.3-beta.10+meta.1',
  });
  assert.equal(isPrerelease('0.4.0-rc.1'), true);
  assert.equal(isPrerelease('0.4.0'), false);
  for (const bad of ['', '1.2', 'v1.2.3', '01.2.3', '1.2.3-', '1.2.3-rc.01', 'abc']) {
    assert.throws(() => parseSemver(bad), /Invalid SemVer/, `expected rejection for ${bad}`);
  }
});

test('compareSemver orders numeric prereleases and stable graduation like compat.rs', () => {
  assert.ok(compareSemver('1.0.0-rc.2', '1.0.0-rc.10') < 0);
  assert.ok(compareSemver('1.0.0-alpha.1', '1.0.0-beta.1') < 0);
  assert.ok(compareSemver('1.0.0-rc.10', '1.0.0') < 0);
  assert.equal(compareSemver('1.0.0-rc.10', '1.0.0-rc.10+build.1'), 0);
  assert.equal(maxSemver(['0.3.13', '0.3.14-rc.1', '0.3.12']), '0.3.14-rc.1');
  assert.equal(maxSemver(['0.3.14-rc.1', '0.3.14']), '0.3.14');
});

test('satisfiesRange evaluates caret, tilde, comparators, AND, and OR clauses', () => {
  assert.equal(satisfiesRange('0.2.0', '^0.2.0'), true);
  assert.equal(satisfiesRange('0.2.9', '^0.2.0'), true);
  assert.equal(satisfiesRange('0.3.0', '^0.2.0'), false);
  assert.equal(satisfiesRange('0.4.0-rc.1', '^0.3.0'), false);
  assert.equal(satisfiesRange('2.0.0-alpha.1', '^1.2.0'), false);
  assert.equal(satisfiesRange('1.3.0-rc.1', '~1.2.3'), false);
  assert.equal(satisfiesRange('1.4.2', '^1.2.0'), true);
  assert.equal(satisfiesRange('2.0.0', '^1.2.0'), false);
  assert.equal(satisfiesRange('1.2.9', '~1.2.3'), true);
  assert.equal(satisfiesRange('1.3.0', '~1.2.3'), false);
  assert.equal(satisfiesRange('0.2.0', '>=0.1.0 <1.0.0'), true);
  assert.equal(satisfiesRange('0.2.0', '>=2.0.0 || ^0.2.0'), true);
  assert.equal(satisfiesRange('0.2.0', '>=9.0.0'), false);
  assert.equal(satisfiesRange('0.3.13', '*'), true);
});

test('satisfiesRange matches Rust prerelease opt-in semantics and rejects invalid ranges strictly', () => {
  // Stable ranges MUST NOT match unrequested prereleases (matches Rust host_capabilities.rs).
  assert.equal(satisfiesRange('0.3.1-beta.1', '^0.3.0'), false);
  assert.equal(satisfiesRange('2.1.1-alpha.1', '^2.1.0'), false);
  assert.equal(satisfiesRange('2.1.0-beta.1', '>=2.0.0'), false);
  assert.equal(satisfiesRange('1.0.0-beta.1', '*'), false);
  assert.equal(satisfiesRange('0.3.1-beta.1', '^0.3.0-beta.1'), false);

  // Explicit prerelease on the same [major, minor, patch] core opts in.
  assert.equal(satisfiesRange('0.3.0-beta.2', '^0.3.0-beta.1'), true);
  assert.equal(satisfiesRange('0.3.0-beta.1', '>=0.3.0-beta.1 <0.4.0'), true);
  assert.equal(satisfiesRange('0.3.0', '^0.3.0-beta.1'), true);
  assert.equal(satisfiesRange('0.3.0-alpha.9', '^0.3.0-beta.1'), false);

  // Partial bounds match Rust next_bound / below_core semantics.
  assert.equal(satisfiesRange('0.3.5', '^0.3'), true);
  assert.equal(satisfiesRange('0.4.0', '^0.3'), false);
  assert.equal(satisfiesRange('0.3.9', '<=0.3'), true);
  assert.equal(satisfiesRange('0.4.0', '<=0.3'), false);
  assert.equal(satisfiesRange('0.4.0', '>0.3'), true);
  assert.equal(satisfiesRange('0.3.9', '>0.3'), false);
  assert.equal(satisfiesRange('1.9.0', '~1'), true);
  assert.equal(satisfiesRange('2.0.0', '~1'), false);
  assert.equal(satisfiesRange('1.2.9', '=1.2'), true);
  assert.equal(satisfiesRange('1.3.0', '=1.2'), false);

  // Invalid ranges fail strictly (including trailing malformed OR clauses).
  for (const bad of ['', '   ', '^0.2.0 || ', '|| ^0.2.0', '^1.0.0 || bogus', '==1.0.0', '>>1.0.0', '^1.2-beta.1', '01.0.0', 'not-a-range']) {
    assert.throws(() => validateSemverRange(bad), /Invalid SemVer range|empty/i, `expected rejection for '${bad}'`);
    assert.throws(() => satisfiesRange('0.2.0', bad), /Invalid SemVer range|empty/i, `expected satisfiesRange throw for '${bad}'`);
    const res = trySatisfiesRange('0.2.0', bad);
    assert.equal(res.ok, false, `expected trySatisfiesRange ok=false for '${bad}'`);
    assert.ok(res.error);
  }
});

test('bumpVersion computes patch, minor, major, prerelease, graduate, and enforces monotonic floor', () => {
  assert.equal(bumpVersion({ current: '0.3.13', level: 'patch' }), '0.3.14');
  assert.equal(bumpVersion({ current: '0.3.13', level: 'minor' }), '0.4.0');
  assert.equal(bumpVersion({ current: '0.3.13', level: 'major' }), '1.0.0');

  // Entering prerelease from stable
  assert.equal(bumpVersion({ current: '0.3.13', level: 'prerelease', prereleaseTag: 'rc', targetLevel: 'minor' }), '0.4.0-rc.1');
  assert.equal(bumpVersion({ current: '0.3.13', level: 'prerelease', prereleaseTag: 'alpha' }), '0.3.14-alpha.1');

  // Advancing within prerelease and switching tags
  assert.equal(bumpVersion({ current: '0.4.0-rc.1', level: 'prerelease', prereleaseTag: 'rc' }), '0.4.0-rc.2');
  assert.equal(bumpVersion({ current: '0.4.0-alpha.3', level: 'prerelease', prereleaseTag: 'beta' }), '0.4.0-beta.1');
  assert.throws(
    () => bumpVersion({ current: '0.4.0-rc.1', level: 'prerelease', prereleaseTag: 'alpha' }),
    /Cannot regress prerelease tag/,
  );

  // Graduating prerelease to stable
  assert.equal(bumpVersion({ current: '0.4.0-rc.2', level: 'graduate' }), '0.4.0');
  assert.throws(() => bumpVersion({ current: '0.4.0', level: 'graduate' }), /not a prerelease/);

  // Published floor higher than source version (prevents version collision)
  assert.equal(
    bumpVersion({ current: '0.3.13', publishedFloor: '0.3.14', level: 'patch' }),
    '0.3.15',
  );
  // Reject invalid prerelease tag
  assert.throws(
    () => bumpVersion({ current: '0.3.13', level: 'prerelease', prereleaseTag: 'nightly' }),
    /Unsupported prerelease tag/,
  );
});
