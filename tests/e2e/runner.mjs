#!/usr/bin/env node
import { spawnSync } from 'node:child_process';
import path from 'node:path';
import { E2E_ROOT } from './lib/env.mjs';
import {
  resolveTierFiles,
  scanTestInventory,
  validateInventoryCoverage,
} from './lib/inventory.mjs';

function printHelp() {
  const lines = [
    'AGI Stack Opaque-Box E2E Test Runner (Node 22 ESM, zero external deps)',
    '',
    'Usage:',
    '  node tests/e2e/runner.mjs --self-test               Run harness self-test suite (no Rust binaries needed)',
    '  node tests/e2e/runner.mjs --list [--json]           List all discovered 4-tier tests & coverage matrix',
    '  node tests/e2e/runner.mjs --tier <1|2|3|4>          Run a specific tier (repeatable)',
    '  node tests/e2e/runner.mjs --all                     Run all 4 tiers (Tiers 1-4)',
    '  node tests/e2e/runner.mjs --filter <regex>          Filter tests by name pattern (--test-name-pattern)',
    '  node tests/e2e/runner.mjs --help                    Show this help message',
    '',
    'Environment variables:',
    '  AGISTACK_HOST_BIN           Override path to agistack-host binary',
    '  AGISTACK_EXECD_BIN          Override path to agistack-execd binary',
    '  AGISTACK_BROWSER_MCP_BIN    Override path to agistack-browser-mcp binary',
    '  AGISTACK_CUA_MCP_BIN        Override path to agistack-cua-mcp binary',
    '  AGISTACK_E2E_TIMEOUT_MS     Default per-operation timeout in milliseconds (default: 30000)',
  ];
  process.stdout.write(`${lines.join('\n')}\n`);
}

function parseTierList(raw) {
  const out = [];
  for (const part of raw.split(',')) {
    const trimmed = part.trim();
    if (!/^[1-4]$/.test(trimmed)) {
      throw new Error(`Invalid tier '${part}'. Expected 1, 2, 3, or 4.`);
    }
    out.push(Number.parseInt(trimmed, 10));
  }
  return out;
}

function parseArgs(argv) {
  const opts = {
    tiers: [],
    all: false,
    list: false,
    json: false,
    selfTest: false,
    filter: null,
    help: false,
  };

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--help' || arg === '-h') {
      opts.help = true;
    } else if (arg === '--all') {
      opts.all = true;
    } else if (arg === '--list') {
      opts.list = true;
    } else if (arg === '--json') {
      opts.json = true;
    } else if (arg === '--self-test') {
      opts.selfTest = true;
    } else if (arg === '--tier') {
      const next = argv[i + 1];
      if (!next) throw new Error('--tier requires a value (1, 2, 3, or 4)');
      i += 1;
      opts.tiers.push(...parseTierList(next));
    } else if (arg.startsWith('--tier=')) {
      const val = arg.slice('--tier='.length);
      if (!val) throw new Error('--tier requires a value (1, 2, 3, or 4)');
      opts.tiers.push(...parseTierList(val));
    } else if (arg === '--filter') {
      const next = argv[i + 1];
      if (!next) throw new Error('--filter requires a regex pattern');
      i += 1;
      opts.filter = next;
    } else if (arg.startsWith('--filter=')) {
      const val = arg.slice('--filter='.length);
      if (!val) throw new Error('--filter requires a regex pattern');
      opts.filter = val;
    } else {
      throw new Error(`Unknown CLI argument: ${arg}`);
    }
  }

  return opts;
}

function runList(asJson) {
  const validation = validateInventoryCoverage(scanTestInventory());
  const { inventory } = validation;

  if (asJson) {
    process.stdout.write(
      `${JSON.stringify(
        {
          ok: validation.ok,
          failures: validation.failures,
          total: inventory.total,
          countsByTier: inventory.countsByTier,
          countsByTierArea: inventory.countsByTierArea,
          tests: inventory.tests,
        },
        null,
        2,
      )}\n`,
    );
  } else {
    process.stdout.write(`AGI Stack E2E Test Inventory (${inventory.total} tests)\n`);
    process.stdout.write('================================================\n');
    for (const tierNum of [1, 2, 3, 4]) {
      const tierTests = inventory.tests.filter((t) => t.tier === tierNum);
      const areaSummary = Object.entries(inventory.countsByTierArea[tierNum])
        .map(([k, v]) => `${k}:${v}`)
        .join(', ');
      process.stdout.write(`\nTier ${tierNum} (${tierTests.length} tests | ${areaSummary}):\n`);
      for (const t of tierTests) {
        process.stdout.write(`  - ${t.id}: ${t.title} [${t.file}]\n`);
      }
    }
    process.stdout.write('\nCoverage Validation: ');
    process.stdout.write(validation.ok ? 'PASS\n' : `FAIL (${validation.failures.join('; ')})\n`);
  }

  process.exit(validation.ok ? 0 : 1);
}

function runNodeTestFiles(files, filterPattern) {
  const nodeArgs = [
    '--no-warnings=ExperimentalWarning',
    '--test',
    '--test-reporter=spec',
  ];
  if (filterPattern) {
    nodeArgs.push(`--test-name-pattern=${filterPattern}`);
  }
  nodeArgs.push(...files);

  const proc = spawnSync(process.execPath, nodeArgs, {
    stdio: 'inherit',
    env: process.env,
  });

  if (proc.error) {
    process.stderr.write(`Runner failed to execute node --test: ${proc.error.message}\n`);
    process.exit(1);
  }
  process.exit(proc.status ?? 1);
}

function main() {
  let opts;
  try {
    opts = parseArgs(process.argv.slice(2));
  } catch (err) {
    process.stderr.write(`Error: ${err.message}\n`);
    printHelp();
    process.exit(2);
  }

  if (opts.help || (!opts.list && !opts.selfTest && !opts.all && opts.tiers.length === 0)) {
    printHelp();
    process.exit(opts.help ? 0 : 2);
  }

  if (opts.list) {
    runList(opts.json);
    return;
  }

  if (opts.selfTest) {
    if (opts.filter) {
      try {
        new RegExp(opts.filter);
      } catch (err) {
        process.stderr.write(`Error: Invalid --filter regex '${opts.filter}': ${err.message}\n`);
        process.exit(2);
      }
    }
    runNodeTestFiles([path.join(E2E_ROOT, 'self_test.mjs')], opts.filter);
    return;
  }

  const selectedTiers = opts.all
    ? [1, 2, 3, 4]
    : [...new Set(opts.tiers)].sort((a, b) => a - b);

  if (opts.filter) {
    let filterRe;
    try {
      filterRe = new RegExp(opts.filter);
    } catch (err) {
      process.stderr.write(`Error: Invalid --filter regex '${opts.filter}': ${err.message}\n`);
      process.exit(2);
    }
    const inventory = scanTestInventory();
    const tierSet = new Set(selectedTiers);
    const matching = inventory.tests.filter(
      (t) => tierSet.has(t.tier) && filterRe.test(`${t.id}: ${t.title}`),
    );
    if (matching.length === 0) {
      process.stderr.write(
        `Error: --filter '${opts.filter}' matched 0 tests in selected tier(s) [${selectedTiers.join(', ')}].\n`,
      );
      process.exit(2);
    }
  }

  const files = resolveTierFiles(selectedTiers);
  runNodeTestFiles(files, opts.filter);
}

main();
