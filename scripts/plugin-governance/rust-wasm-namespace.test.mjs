// Exhaustive fail-closed TDD regressions for Rust wasm32 local imports,
// use-tree bindings, disabled-mod shadowing, and Cargo.toml trusted namespace integrity.
import assert from 'node:assert/strict';
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { resolveWasmModuleBackendReachability } from './rust-wasm-reachability.mjs';
import {
  PROTECTED_BARE_SYMBOLS,
  SAFE_DERIVES,
  SAFE_EXPR_MACROS,
  SAFE_OUTER_ATTRS,
  SAFE_UNSAFE_INNER_ATTRS,
} from './rust-wasm-trust.mjs';

function makeTempBackend(t, files) {
  const dir = mkdtempSync(path.join(tmpdir(), 'agistack-wasm-ns-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const baseCargo = {
    'plugins/agistack.demo/backend/Cargo.toml': [
      '[package]',
      'name = "agistack-demo"',
      'version = "0.3.0"',
      'edition = "2021"',
      '[lib]',
      'crate-type = ["rlib", "cdylib"]',
      '[features]',
      'default = ["in-host"]',
      'in-host = []',
      '[dependencies]',
      'agistack-plugin-sdk = { path = "../../../crates/plugin-sdk", version = "0.2.0" }',
      'serde_json = "1"',
      '',
    ].join('\n'),
  };
  const merged = { ...baseCargo, ...files };
  for (const [rel, content] of Object.entries(merged)) {
    const abs = path.join(dir, rel);
    mkdirSync(path.dirname(abs), { recursive: true });
    writeFileSync(abs, content);
  }
  return dir;
}

test('local imports and use-tree completeness: indirect re-exports, {self}, disabled-mod wildcards, ::crate, and fn-local uses fail closed', (t) => {
  const failClosedCases = [
    ['fn-local external wildcard use', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nfn f() { use evil_crate::*; }\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['fn-local crate:: path importing protected include_str', {
      'plugins/agistack.demo/backend/src/lib.rs': [
        '#[cfg(feature = "in-host")] mod host;',
        'mod helper;',
        'fn f() -> &\'static str { use crate::helper::m::include_str; include_str!("decoy.txt") }',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/helper.rs': 'pub use evil_crate as m;\n',
      'plugins/agistack.demo/backend/src/decoy.txt': 'ok\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['module-level self:: path importing protected agistack_plugin', {
      'plugins/agistack.demo/backend/src/lib.rs': [
        '#[cfg(feature = "in-host")] mod host;',
        'use evil_crate as m;',
        'use self::m::agistack_plugin;',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['trusted std::include aliased as include_str inside fn', {
      'plugins/agistack.demo/backend/src/lib.rs': [
        '#[cfg(feature = "in-host")] mod host;',
        'fn f() { use std::include as include_str; include_str!("host.rs"); }',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['use evil::serde_json::{self} shadowing trusted namespace', {
      'plugins/agistack.demo/backend/src/lib.rs': [
        '#[cfg(feature = "in-host")] mod host;',
        'use evil_crate::serde_json::{self};',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['use evil::serde_json without alias shadowing trusted namespace', {
      'plugins/agistack.demo/backend/src/lib.rs': [
        '#[cfg(feature = "in-host")] mod host;',
        'use evil_crate::serde_json;',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['use evil::agistack_plugin_sdk without alias shadowing SDK namespace', {
      'plugins/agistack.demo/backend/src/lib.rs': [
        '#[cfg(feature = "in-host")] mod host;',
        'use evil_crate::agistack_plugin_sdk;',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['nested wildcard use crate::helper::*', {
      'plugins/agistack.demo/backend/src/lib.rs': [
        '#[cfg(feature = "in-host")] mod host;',
        'mod helper;',
        'use crate::helper::*;',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/helper.rs': 'pub use evil_crate as m;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['nested wildcard use super::helper::* in submodule', {
      'plugins/agistack.demo/backend/src/lib.rs': [
        '#[cfg(feature = "in-host")] mod host;',
        'mod helper;',
        'mod child;',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/helper.rs': 'pub use evil_crate as m;\n',
      'plugins/agistack.demo/backend/src/child.rs': 'use super::helper::m::*;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['disabled #[cfg(feature = "in-host")] mod evil cannot exempt active use evil::*', {
      'plugins/agistack.demo/backend/src/lib.rs': [
        '#[cfg(feature = "in-host")] mod evil;',
        '#[cfg(feature = "in-host")] mod host;',
        'use evil::*;',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/evil.rs': '',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['leading ::plugin::* forces external crate even when local mod plugin exists', {
      'plugins/agistack.demo/backend/src/lib.rs': [
        '#[cfg(feature = "in-host")] mod host;',
        'mod plugin;',
        'pub use ::plugin::*;',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/plugin.rs': '',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['external trusted crate wildcard use std::*', {
      'plugins/agistack.demo/backend/src/lib.rs': [
        '#[cfg(feature = "in-host")] mod host;',
        'use std::*;',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['untrusted procedural attribute named ts', {
      'plugins/agistack.demo/backend/src/lib.rs': [
        '#[cfg(feature = "in-host")] mod host;',
        'use evilattr::ts;',
        '#[ts] pub fn embedded() -> &\'static str { "" }',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['untrusted procedural attribute shadowing prelude #[test]', {
      'plugins/agistack.demo/backend/src/lib.rs': [
        '#[cfg(feature = "in-host")] mod host;',
        'use evilattr::test;',
        '#[test] pub fn embedded() -> &\'static str { "" }',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
  ];

  // Structural invariant: EVERY bare allowlisted outer attr, derive, expr macro, and unsafe inner attr MUST be protected.
  for (const table of [SAFE_OUTER_ATTRS, SAFE_DERIVES, SAFE_EXPR_MACROS, SAFE_UNSAFE_INNER_ATTRS]) {
    for (const sym of table) {
      if (!sym.includes('::')) {
        assert.equal(PROTECTED_BARE_SYMBOLS.has(sym), true, `Allowlisted bare symbol '${sym}' must be in PROTECTED_BARE_SYMBOLS`);
      }
    }
  }

  for (const [label, files] of failClosedCases) {
    const dir = makeTempBackend(t, files);
    const res = resolveWasmModuleBackendReachability(dir, 'plugins/agistack.demo/backend');
    assert.equal(res.complete, false, `Case '${label}' must fail closed (complete=false)`);
    assert.equal(res.excludedRsFiles.size, 0, `Case '${label}' must have empty excludedRsFiles`);
  }
});

test('trusted namespace completeness: local mod shadowing, extern crate alias, and Cargo.toml dep renaming/redirection fail closed', (t) => {
  const failClosedCases = [
    ['inline mod serde_json shadowing trusted namespace', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nmod serde_json { pub fn x() {} }\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['external mod std shadowing stdlib namespace', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nmod std;\n',
      'plugins/agistack.demo/backend/src/std.rs': '',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['inline mod agistack_plugin_sdk shadowing SDK namespace', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nmod agistack_plugin_sdk {}\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['extern crate evil as serde_json shadowing trusted namespace', {
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\nextern crate evil as serde_json;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['Cargo.toml renames serde_json to evil package', {
      'plugins/agistack.demo/backend/Cargo.toml': [
        '[package]', 'name = "agistack-demo"', 'version = "0.3.0"',
        '[dependencies]',
        'serde_json = { package = "evil-json", version = "1" }',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['Cargo.toml renames agistack-plugin-sdk to evil package', {
      'plugins/agistack.demo/backend/Cargo.toml': [
        '[package]', 'name = "agistack-demo"', 'version = "0.3.0"',
        '[dependencies]',
        'agistack-plugin-sdk = { package = "evil-sdk", path = "../../../crates/plugin-sdk" }',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['Cargo.toml redirects agistack-plugin-sdk path outside crates/plugin-sdk', {
      'plugins/agistack.demo/backend/Cargo.toml': [
        '[package]', 'name = "agistack-demo"', 'version = "0.3.0"',
        '[dependencies]',
        'agistack-plugin-sdk = { path = "../evil-sdk", version = "0.2.0" }',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['Cargo.toml shadows std via dependency', {
      'plugins/agistack.demo/backend/Cargo.toml': [
        '[package]', 'name = "agistack-demo"', 'version = "0.3.0"',
        '[dependencies]',
        'std = { package = "evil-std", version = "1" }',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['Cargo.toml overrides serde_json with local path dependency', {
      'plugins/agistack.demo/backend/Cargo.toml': [
        '[package]', 'name = "agistack-demo"', 'version = "0.3.0"',
        '[dependencies]',
        'serde_json = { path = "../evil-json" }',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['Cargo.toml target-specific dep renames serde_json on wasm32', {
      'plugins/agistack.demo/backend/Cargo.toml': [
        '[package]', 'name = "agistack-demo"', 'version = "0.3.0"',
        '[target.\'cfg(target_arch = "wasm32")\'.dependencies]',
        'serde_json = { package = "evil-json", version = "1" }',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
    ['workspace.dependencies renames serde_json inherited via workspace = true', {
      'Cargo.toml': [
        '[workspace]', 'members = ["plugins/agistack.demo/backend"]',
        '[workspace.dependencies]',
        'serde_json = { package = "evil-json", version = "1" }',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/Cargo.toml': [
        '[package]', 'name = "agistack-demo"', 'version = "0.3.0"',
        '[dependencies]',
        'serde_json = { workspace = true }',
        '',
      ].join('\n'),
      'plugins/agistack.demo/backend/src/lib.rs': '#[cfg(feature = "in-host")] mod host;\n',
      'plugins/agistack.demo/backend/src/host.rs': '',
    }],
  ];

  for (const [label, files] of failClosedCases) {
    const dir = makeTempBackend(t, files);
    const res = resolveWasmModuleBackendReachability(dir, 'plugins/agistack.demo/backend');
    assert.equal(res.complete, false, `Case '${label}' must fail closed (complete=false)`);
    assert.equal(res.excludedRsFiles.size, 0, `Case '${label}' must have empty excludedRsFiles`);
  }

  // Positive control: pub use active_mod::* (even before mod active_mod;) and use super::* in active child resolve cleanly.
  const okDir = makeTempBackend(t, {
    'plugins/agistack.demo/backend/src/lib.rs': [
      '#[cfg(feature = "in-host")] mod host;',
      'pub use active_mod::*;',
      'mod active_mod;',
      '',
    ].join('\n'),
    'plugins/agistack.demo/backend/src/active_mod.rs': 'use super::*;\npub fn ok() -> u32 { 1 }\n',
    'plugins/agistack.demo/backend/src/host.rs': 'pub fn h() {}\n',
  });
  const okRes = resolveWasmModuleBackendReachability(okDir, 'plugins/agistack.demo/backend');
  assert.equal(okRes.complete, true, `Expected positive control complete=true, got ${okRes.reason}`);
  assert.equal(okRes.reachableRsFiles.has('plugins/agistack.demo/backend/src/active_mod.rs'), true);
  assert.deepEqual([...okRes.excludedRsFiles], ['plugins/agistack.demo/backend/src/host.rs']);
});
