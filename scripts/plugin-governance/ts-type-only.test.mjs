import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import {
  isStrictTypeOnlyContractPackage,
  isStrictTypeOnlyTsSource,
} from './ts-type-only.mjs';

const REPO_ROOT = path.resolve(import.meta.dirname, '../..');

test('isStrictTypeOnlyTsSource accepts all real contract .ts files in repository', () => {
  const walkTs = (dir, out = []) => {
    if (!existsSync(dir)) return out;
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) walkTs(full, out);
      else if (entry.isFile() && (entry.name.endsWith('.ts') || entry.name.endsWith('.d.ts'))) {
        out.push(full);
      }
    }
    return out;
  };
  const contractRoots = [
    path.join(REPO_ROOT, 'packages/plugin-contracts/src'),
    ...readdirSync(path.join(REPO_ROOT, 'plugins'))
      .map((d) => path.join(REPO_ROOT, 'plugins', d, 'contracts/src'))
      .filter(existsSync),
  ];
  const files = contractRoots.flatMap((d) => walkTs(d));
  assert.ok(files.length >= 220, `Expected at least 220 real contract TS files, got ${files.length}`);

  const rejected = [];
  for (const file of files) {
    const src = readFileSync(file, 'utf8');
    if (!isStrictTypeOnlyTsSource(src)) {
      rejected.push(path.relative(REPO_ROOT, file));
    }
  }
  assert.deepEqual(rejected, [], 'Expected all real generated contract TS files to pass strict type-only verifier');
});

test('isStrictTypeOnlyTsSource accepts valid type-only constructs and rejects runtime / ASI smuggling', () => {
  const validSamples = [
    'export type Foo = { a: string, b?: number | null };\n',
    'import type { Bar } from "./Bar";\nexport type Foo = Record<string, import("./Baz").Baz> & { bar: readonly Bar[] };\n',
    'export type Union =\n  | "alpha"\n  | "beta"\n  | { kind: "nested", items: Array<Record<string, [string, number]>> };\n',
    'export interface MyContract<T = string> extends BaseContract {\n  readonly id: T;\n  optional?: (arg: string, count?: number) => void;\n}\n',
    'export type { Foo, Bar as Baz } from "./types";\nexport type * as AllTypes from "./all";\n',
    'export type Mapped = { [key in string]?: string };\n',
    '/* comment */\n// line comment\ntype Local = null | boolean | -1 | 0;\nexport type Pub = Local;\n',
  ];
  for (const src of validSamples) {
    assert.equal(isStrictTypeOnlyTsSource(src), true, `Expected valid type-only source to pass:\n${src}`);
  }

  const adversarialSamples = [
    'export const SNEAKY = 1;\n',
    'export let x = "a";\n',
    'export var y = 2;\n',
    'export function helper() { return 1; }\n',
    'export async function run() {}\n',
    'export class Foo {}\n',
    'export abstract class Bar {}\n',
    'export default {};\n',
    'export enum Status { Ok = "ok" }\n',
    'export const enum FastStatus { Ok = 1 }\n',
    'enum LocalEnum { A = 1 }\n',
    'export namespace Ns { export const x = 1; }\n',
    'declare const globalFlag: boolean;\n',
    'import "./side-effect";\n',
    'import Foo from "./foo";\n',
    'import { type Foo } from "./foo";\n',
    'export * from "./foo";\n',
    'export { Foo } from "./foo";\n',
    'export type Foo = string\nexport const SNEAKY = 1\n',
    'export type Foo = { a: string }\nconsole.log("pwn")\n',
    'export type Foo = alert("pwn")\n',
    'export type Foo = typeof runtimeVal;\n',
    'export type Id = `prefix-${string}`;\n',
    '/* unterminated comment\nexport type Foo = string;\n',
    'export type Foo = { a: "unterminated\n',
    'export type Foo = { a: string;\n',
    // CR / U+2028 / U+2029 line terminators end single-line // comments in JS/TS
    '// comment\rexport const PWN = 1;\n',
    '// comment\u2028export const PWN = 1;\n',
    '// comment\u2029export const PWN = 1;\n',
    // Contextual keyword [no LineTerminator here] ASI ambiguities (emit runtime JS in tsc)
    'type\nFoo = 1;\n',
    'type\nx = 1 | 2;\n',
    'type\nx = { a: 1, b: "hi" };\n',
    'type\nx = [1, 2];\n',
    'type\nfn = (a: number) => 1;\n',
    'type /*\n*/ Foo = 1;\n',
    'interface\nFoo { a: string }\n',
    'interface /*\n*/ Foo { a: string }\n',
    'export\ntype\nFoo = 1;\n',
    'export type\nFoo = 1;\n',
    'export type /*\n*/ Foo = 1;\n',
    'export\ninterface\nFoo { a: string }\n',
    'import\ntype\n{ Foo } from "./a";\n',
    'import type\n{ Foo } from "./a";\n',
    'import type\nFoo from "./a";\n',
    // Multi-line postfix [] / <> ASI ambiguities (emit runtime [0]/[Bar] in tsc)
    'export type A = Foo\n[0]\n',
    'export type A = Foo\n[Bar]\n',
    'export type A = { a: string }\n[0]\n',
    'export type A = Foo\n<Bar>\n',
    'export type A = (x: number)\n=> void;\n',
    // Missing same-line statement separator and trailing runtime statements
    'type A = string type B = number',
    'export type A = 1 export type B = 2',
    'import type { A } from "./a" export type B = A',
    'export type A = { a: string }\n{ b: 1 }\n',
    'type A = Foo\n- 1\n',
    'type A = Foo\n+ 1\n',
    // Ambiguous empty specifiers, contextual-keyword decl names, escaped line continuations
    'import type {} from "./side-effect";\n',
    'export type {} from "./side-effect";\n',
    'type type = 1;\n',
    'type from = 1;\n',
    'type async = 1;\n',
    'type using = 1;\n',
    'export type A = "a\\\nb";\n',
  ];
  for (const src of adversarialSamples) {
    assert.equal(isStrictTypeOnlyTsSource(src), false, `Expected adversarial/runtime source to FAIL CLOSED:\n${src}`);
  }
});

test('isStrictTypeOnlyContractPackage accepts type-only packages and rejects runtime exports', () => {
  assert.equal(
    isStrictTypeOnlyContractPackage(readFileSync(path.join(REPO_ROOT, 'packages/plugin-contracts/package.json'), 'utf8')),
    true,
  );
  assert.equal(
    isStrictTypeOnlyContractPackage(JSON.stringify({
      name: '@agistack/demo-contracts',
      exports: { '.': { types: './src/index.ts' }, './generated/*': { types: './src/generated/*.ts' } },
    })),
    true,
  );

  const nonTypeOnly = [
    JSON.stringify({ name: 'x', main: './src/index.js', exports: { '.': { types: './src/index.ts' } } }),
    JSON.stringify({ name: 'x', module: './src/index.mjs', exports: { '.': { types: './src/index.ts' } } }),
    JSON.stringify({ name: 'x', sideEffects: true, exports: { '.': { types: './src/index.ts' } } }),
    JSON.stringify({ name: 'x', dependencies: { lodash: '^4.0.0' }, exports: { '.': { types: './src/index.ts' } } }),
    JSON.stringify({ name: 'x', exports: { '.': { types: './src/index.ts', import: './src/index.mjs' } } }),
    JSON.stringify({ name: 'x', exports: { '.': { types: './src/index.ts', default: './src/index.ts' } } }),
    JSON.stringify({ name: 'x', exports: { '.': './src/index.ts' } }),
    JSON.stringify({ name: 'x', exports: {} }),
    JSON.stringify({ name: 'x' }),
    '{ invalid json',
  ];
  for (const pkg of nonTypeOnly) {
    assert.equal(isStrictTypeOnlyContractPackage(pkg), false, `Expected package.json to FAIL CLOSED:\n${pkg}`);
  }
});
