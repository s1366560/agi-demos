import fs from 'node:fs';
import path from 'node:path';
import { E2E_ROOT } from './env.mjs';
import { lineNumberAt, stripJsComments } from './source_parsers.mjs';

export const TIER_FILES = Object.freeze({
  1: [
    'tiers/tier1_sec_micro.test.mjs',
    'tiers/tier1_core_store.test.mjs',
    'tiers/tier1_side_webdesk.test.mjs',
    'tiers/tier1_phase_contracts.test.mjs',
    'tiers/tier1_phase_runtime.test.mjs',
    'tiers/tier1_ux_spec_contracts.test.mjs',
  ],
  2: [
    'tiers/tier2_sec_micro.test.mjs',
    'tiers/tier2_core_store.test.mjs',
    'tiers/tier2_side_webdesk.test.mjs',
    'tiers/tier2_security_resilience.test.mjs',
    'tiers/tier2_sandbox_isolation.test.mjs',
    'tiers/tier2_long_task_plugin_edges.test.mjs',
    'tiers/tier2_plugin_edges.test.mjs',
  ],
  3: [
    'tiers/tier3_combinations.test.mjs',
    'tiers/tier3_long_running_edge.test.mjs',
    'tiers/tier3_plugins_ux_comb.test.mjs',
  ],
  4: [
    'tiers/tier4_scenarios.test.mjs',
    'tiers/tier4_resilience_edge_journeys.test.mjs',
    'tiers/tier4_workbench_journeys.test.mjs',
  ],
});

export const COVERAGE_THRESHOLDS = Object.freeze({
  tierTotals: { 1: 30, 2: 30, 3: 10, 4: 6 },
  tier1Areas: ['SEC', 'MICRO', 'CORE', 'STORE', 'SIDE', 'WEBDESK'],
  tier2Areas: ['SEC', 'MICRO', 'CORE', 'STORE', 'SIDE', 'WEBDESK'],
  minPerArea: 5,
});

const TEST_DECL_RE = /\btest\(\s*(['"`])(T([1-4])-([A-Z]+)-(\d+)):\s*([^'"`\n]+?)\1/g;

const FORBIDDEN_PATTERNS = [
  { name: 'test.skip / test.todo', re: /\btest\.(?:skip|todo)\s*\(/g },
  { name: 'test.only', re: /\btest\.only\s*\(/g },
  { name: 't.skip', re: /\bt\.skip\s*\(/g },
  { name: 'skip: true / string option', re: /\bskip\s*:\s*(?:true\b|['"])/g },
  { name: 'todo: true option', re: /\btodo\s*:\s*true\b/g },
  { name: 'vacuous assert.ok(true)', re: /\bassert\.ok\s*\(\s*true\s*[,)]/g },
  {
    name: 'vacuous assert.equal/strictEqual(true)',
    re: /\bassert\.(?:equal|strictEqual)\s*\(\s*true\s*(?:\)|,\s*true\s*[,)])/g,
  },
];

export function resolveTierFiles(tiers, rootDir = E2E_ROOT) {
  const out = [];
  for (const tier of tiers) {
    const rels = TIER_FILES[tier];
    if (!rels) {
      throw new Error(`Unknown tier: ${tier}. Expected 1, 2, 3, or 4.`);
    }
    for (const rel of rels) {
      out.push(path.join(rootDir, rel));
    }
  }
  return out;
}

export function scanTestInventory(rootDir = E2E_ROOT) {
  const tests = [];
  const duplicates = [];
  const seenIds = new Set();
  const hygieneViolations = [];
  const misplacedTests = [];
  const byTier = { 1: [], 2: [], 3: [], 4: [] };
  const byTierArea = {
    1: {},
    2: {},
    3: {},
    4: {},
  };

  for (const tierNum of [1, 2, 3, 4]) {
    for (const relFile of TIER_FILES[tierNum]) {
      const absFile = path.join(rootDir, relFile);
      if (!fs.existsSync(absFile)) {
        throw new Error(`Missing tier test file: ${absFile}`);
      }
      const rawContent = fs.readFileSync(absFile, 'utf8');
      const stripped = stripJsComments(rawContent);
      const rawLines = rawContent.split(/\r?\n/);

      for (const pat of FORBIDDEN_PATTERNS) {
        pat.re.lastIndex = 0;
        let hm;
        while ((hm = pat.re.exec(stripped)) !== null) {
          const lineNum = lineNumberAt(stripped, hm.index);
          hygieneViolations.push({
            file: relFile,
            line: lineNum,
            pattern: pat.name,
            text: (rawLines[lineNum - 1] || '').trim(),
          });
        }
      }

      TEST_DECL_RE.lastIndex = 0;
      let match;
      while ((match = TEST_DECL_RE.exec(stripped)) !== null) {
        const id = match[2];
        const parsedTier = Number.parseInt(match[3], 10);
        const area = match[4];
        const title = match[6].trim();

        if (seenIds.has(id)) {
          duplicates.push(id);
        } else {
          seenIds.add(id);
        }

        if (parsedTier !== tierNum) {
          misplacedTests.push({
            id,
            parsedTier,
            fileTier: tierNum,
            file: relFile,
          });
        }

        const entry = { id, tier: parsedTier, area, title, file: relFile };
        tests.push(entry);
        byTier[parsedTier].push(entry);
        byTierArea[parsedTier][area] = (byTierArea[parsedTier][area] || 0) + 1;
      }
    }
  }

  return {
    total: tests.length,
    tests,
    duplicates,
    hygieneViolations,
    misplacedTests,
    countsByTier: {
      1: byTier[1].length,
      2: byTier[2].length,
      3: byTier[3].length,
      4: byTier[4].length,
    },
    countsByTierArea: byTierArea,
  };
}

export function validateInventoryCoverage(inventory = scanTestInventory()) {
  const failures = [];

  if (inventory.duplicates.length > 0) {
    failures.push(`Duplicate test IDs found: ${inventory.duplicates.join(', ')}`);
  }
  if (inventory.hygieneViolations.length > 0) {
    for (const v of inventory.hygieneViolations) {
      failures.push(`Forbidden pattern (${v.pattern}) in ${v.file}:${v.line}: ${v.text}`);
    }
  }
  if (inventory.misplacedTests && inventory.misplacedTests.length > 0) {
    for (const m of inventory.misplacedTests) {
      failures.push(
        `Misplaced test ID ${m.id} (declared Tier ${m.parsedTier}) found in Tier ${m.fileTier} file ${m.file}`,
      );
    }
  }

  for (const tierNum of [1, 2, 3, 4]) {
    const count = inventory.countsByTier[tierNum];
    const min = COVERAGE_THRESHOLDS.tierTotals[tierNum];
    if (count < min) {
      failures.push(`Tier ${tierNum} has ${count} tests, below required threshold ${min}`);
    }
  }

  for (const area of COVERAGE_THRESHOLDS.tier1Areas) {
    const count = inventory.countsByTierArea[1][area] || 0;
    if (count < COVERAGE_THRESHOLDS.minPerArea) {
      failures.push(
        `Tier 1 area ${area} has ${count} tests, below required threshold ${COVERAGE_THRESHOLDS.minPerArea}`,
      );
    }
  }

  for (const area of COVERAGE_THRESHOLDS.tier2Areas) {
    const count = inventory.countsByTierArea[2][area] || 0;
    if (count < COVERAGE_THRESHOLDS.minPerArea) {
      failures.push(
        `Tier 2 area ${area} has ${count} tests, below required threshold ${COVERAGE_THRESHOLDS.minPerArea}`,
      );
    }
  }

  return {
    ok: failures.length === 0,
    failures,
    inventory,
  };
}
