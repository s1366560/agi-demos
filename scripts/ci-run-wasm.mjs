#!/usr/bin/env node
// Incremental Wasm32 build and guest test runner driven by ci-impact.mjs wasm_plan.
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { WASM_CORE_CRATES, WASM_GUEST_CRATES } from './lib/ci-graph.mjs';

export function buildWasmCommands(wasmPlan, targetDir) {
  if (!wasmPlan || !['none', 'incremental', 'full'].includes(wasmPlan.mode)) {
    throw new Error(`Unsupported wasm_plan mode: ${wasmPlan?.mode ?? 'missing'}`);
  }
  if (wasmPlan.mode === 'none') return [];

  const isFull = wasmPlan.mode === 'full';
  const core = isFull || wasmPlan.core === true;
  const observabilityJs = isFull || wasmPlan.observability_js === true;
  const wasmModuleGuest = isFull || wasmPlan.wasm_module_guest === true;
  const parallelRecords = isFull || wasmPlan.parallel_records === true;

  const guestSet = new Set(isFull ? WASM_GUEST_CRATES : (wasmPlan.guest_crates ?? []));
  if (observabilityJs) guestSet.add('agistack-observability');
  if (parallelRecords) guestSet.add('agistack-deliverables');
  const guestCrates = [...guestSet];

  const commands = [];

  if (wasmModuleGuest) {
    commands.push({ cmd: 'cargo', args: ['build', '--locked', '-p', 'agistack-plugin-host'], env: {} });
  }
  if (observabilityJs) {
    commands.push({
      cmd: 'cargo',
      args: ['build', '--locked', '-p', 'agistack-observability', '--features', 'in-host'],
      env: {},
    });
  }
  if (core) {
    commands.push({
      cmd: 'cargo',
      args: [
        'build',
        '--locked',
        ...WASM_CORE_CRATES.flatMap((pkg) => ['-p', pkg]),
        '--target',
        'wasm32-unknown-unknown',
      ],
      env: {},
    });
  }
  if (guestCrates.length > 0) {
    commands.push({
      cmd: 'cargo',
      args: [
        'build',
        '--locked',
        ...guestCrates.flatMap((pkg) => ['-p', pkg]),
        '--no-default-features',
        '--target',
        'wasm32-unknown-unknown',
      ],
      env: {},
    });
  }
  if (observabilityJs) {
    commands.push({
      cmd: 'node',
      args: ['--test', 'plugins/agistack.observability/tests/guest.mjs'],
      env: {},
    });
  }
  if (wasmModuleGuest) {
    commands.push({
      cmd: 'cargo',
      args: [
        'build',
        '--locked',
        '-p',
        'agistack-observability',
        '-p',
        'agistack-rightbar',
        '--release',
        '--target',
        'wasm32-unknown-unknown',
        '--no-default-features',
      ],
      env: {},
    });
    commands.push({
      cmd: 'cargo',
      args: ['test', '--locked', '-p', 'agistack-plugins', '--test', 'wasm_module_guest', '--', '--ignored'],
      env: {
        AGISTACK_TEST_GUEST: path.join(targetDir, 'wasm32-unknown-unknown/release/agistack_observability.wasm'),
        AGISTACK_TEST_RIGHTBAR: path.join(targetDir, 'wasm32-unknown-unknown/release/agistack_rightbar.wasm'),
      },
    });
  }
  if (parallelRecords) {
    commands.push({
      cmd: 'cargo',
      args: ['test', '--locked', '-p', 'agistack-plugins', '--test', 'parallel_records', '--', '--ignored'],
      env: {
        AGISTACK_TEST_RECORDS: path.join(targetDir, 'wasm32-unknown-unknown/debug/agistack_deliverables.wasm'),
      },
    });
  }

  return commands;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { values } = parseArgs({
    options: {
      'plan-json': { type: 'string' },
      'plan-file': { type: 'string' },
      'dry-run': { type: 'boolean', default: false },
    },
  });

  let rawPlan;
  if (values['plan-json']) {
    rawPlan = JSON.parse(values['plan-json']);
  } else if (values['plan-file']) {
    const parsed = JSON.parse(readFileSync(values['plan-file'], 'utf8'));
    rawPlan = parsed.wasm_plan ?? parsed;
  } else {
    throw new Error('Expected --plan-json or --plan-file');
  }

  const targetDir = path.resolve(process.env.CARGO_TARGET_DIR || 'target');
  const commands = buildWasmCommands(rawPlan, targetDir);
  if (commands.length === 0) {
    console.log('Wasm incremental plan: no wasm32 targets or guest tests impacted; skipping.');
    process.exit(0);
  }

  for (const step of commands) {
    const envPrefix = Object.entries(step.env).map(([k, v]) => `${k}=${v}`).join(' ');
    console.log(`+ ${envPrefix ? `${envPrefix} ` : ''}${step.cmd} ${step.args.join(' ')}`);
    if (!values['dry-run']) {
      execFileSync(step.cmd, step.args, {
        cwd: process.cwd(),
        env: { ...process.env, ...step.env },
        stdio: 'inherit',
      });
    }
  }
}
