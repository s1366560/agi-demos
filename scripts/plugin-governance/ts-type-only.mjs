// Zero-dependency, fail-closed TypeScript type-only source and contract package verifier.
// Used by Layer-1 dependency analysis to prove that a TS contract package and a touched
// .ts/.d.ts file emit zero runtime JavaScript bytes; any ambiguity or unsupported syntax
// fails closed (returns false) so callers fall back to conservative L1 impact.

const FORBIDDEN_PKG_RUNTIME_FIELDS = [
  'main', 'module', 'browser', 'bin', 'unpkg', 'jsdelivr', 'jsnext:main', 'source', 'react-native',
];
const ALLOWED_TYPE_TARGET_RE = /\.(?:[cm]?ts|d\.[cm]?ts)$/;

const FORBIDDEN_TYPE_REF_KEYWORDS = new Set([
  'abstract', 'async', 'await', 'class', 'const', 'debugger', 'declare', 'default',
  'delete', 'do', 'else', 'enum', 'export', 'extends', 'finally', 'for', 'function',
  'if', 'implements', 'import', 'in', 'instanceof', 'interface', 'let', 'module',
  'namespace', 'new', 'package', 'private', 'protected', 'public', 'return', 'static',
  'super', 'switch', 'this', 'throw', 'try', 'typeof', 'var', 'while', 'with', 'yield',
]);

const FORBIDDEN_DECL_NAMES = new Set([
  ...FORBIDDEN_TYPE_REF_KEYWORDS,
  'accessor', 'as', 'asserts', 'from', 'infer', 'is', 'keyof', 'out',
  'override', 'readonly', 'satisfies', 'type', 'unique', 'using',
]);

const PRIMITIVE_TYPE_KEYWORDS = new Set([
  'any', 'bigint', 'boolean', 'false', 'never', 'null', 'number', 'object',
  'string', 'symbol', 'true', 'undefined', 'unknown', 'void',
]);

const MAX_PARSE_DEPTH = 64;

function isLineTerminator(ch) {
  return ch === '\n' || ch === '\r' || ch === '\u2028' || ch === '\u2029';
}

function isPlainObject(v) {
  return Boolean(v) && typeof v === 'object' && !Array.isArray(v);
}

function validateTypeOnlyExportValue(val, depth = 0) {
  if (depth > 8 || !isPlainObject(val)) return false;
  const entries = Object.entries(val);
  if (entries.length === 0) return false;
  for (const [key, child] of entries) {
    if (key !== 'types') return false;
    if (typeof child === 'string') {
      if (!child.trim() || !ALLOWED_TYPE_TARGET_RE.test(child.trim())) return false;
    } else if (!validateTypeOnlyExportValue(child, depth + 1)) {
      return false;
    }
  }
  return true;
}

export function isStrictTypeOnlyContractPackage(pkgJsonText) {
  if (typeof pkgJsonText !== 'string' || !pkgJsonText.trim()) return false;
  let pkg;
  try {
    pkg = JSON.parse(pkgJsonText);
  } catch {
    return false;
  }
  if (!isPlainObject(pkg)) return false;
  for (const field of FORBIDDEN_PKG_RUNTIME_FIELDS) {
    if (pkg[field] !== undefined && pkg[field] !== null) return false;
  }
  if (pkg.sideEffects === true) return false;
  if (isPlainObject(pkg.dependencies) && Object.keys(pkg.dependencies).length > 0) return false;
  if (!isPlainObject(pkg.exports)) return false;
  const entries = Object.entries(pkg.exports);
  if (entries.length === 0) return false;

  const hasSubpathKeys = entries.some(([k]) => k.startsWith('.'));
  if (hasSubpathKeys) {
    for (const [key, val] of entries) {
      if (!key.startsWith('.')) return false;
      if (!validateTypeOnlyExportValue(val)) return false;
    }
    return true;
  }
  return validateTypeOnlyExportValue(pkg.exports);
}

function tokenizeTs(source) {
  const tokens = [];
  const len = source.length;
  let i = 0;
  let line = 1;

  while (i < len) {
    const ch = source[i];
    if (ch === ' ' || ch === '\t' || ch === '\f' || ch === '\v') {
      i += 1;
      continue;
    }
    if (isLineTerminator(ch)) {
      if (ch === '\r' && source[i + 1] === '\n') i += 2;
      else i += 1;
      line += 1;
      continue;
    }
    if (ch === '/' && source[i + 1] === '/') {
      i += 2;
      while (i < len && !isLineTerminator(source[i])) i += 1;
      continue;
    }
    if (ch === '/' && source[i + 1] === '*') {
      i += 2;
      let closed = false;
      while (i + 1 < len) {
        if (isLineTerminator(source[i])) {
          if (source[i] === '\r' && source[i + 1] === '\n') i += 2;
          else i += 1;
          line += 1;
          continue;
        }
        if (source[i] === '*' && source[i + 1] === '/') {
          i += 2;
          closed = true;
          break;
        }
        i += 1;
      }
      if (!closed) return null;
      continue;
    }
    if (ch === '"' || ch === "'") {
      const quote = ch;
      const startLine = line;
      i += 1;
      let value = '';
      let closed = false;
      while (i < len) {
        const c = source[i];
        if (isLineTerminator(c)) return null;
        if (c === '\\') {
          if (i + 1 >= len || isLineTerminator(source[i + 1])) return null;
          value += source[i + 1];
          i += 2;
          continue;
        }
        if (c === quote) {
          i += 1;
          closed = true;
          break;
        }
        value += c;
        i += 1;
      }
      if (!closed) return null;
      tokens.push({ type: 'string', value, line: startLine });
      continue;
    }
    if (/[0-9]/.test(ch)) {
      const start = i;
      if (ch === '0' && (source[i + 1] === 'x' || source[i + 1] === 'X')) {
        i += 2;
        if (i >= len || !/[0-9a-fA-F]/.test(source[i])) return null;
        while (i < len && /[0-9a-fA-F_]/.test(source[i])) i += 1;
      } else {
        while (i < len && /[0-9_]/.test(source[i])) i += 1;
        if (source[i] === '.' && /[0-9]/.test(source[i + 1] ?? '')) {
          i += 1;
          while (i < len && /[0-9_]/.test(source[i])) i += 1;
        }
        if (source[i] === 'e' || source[i] === 'E') {
          i += 1;
          if (source[i] === '+' || source[i] === '-') i += 1;
          if (i >= len || !/[0-9]/.test(source[i])) return null;
          while (i < len && /[0-9_]/.test(source[i])) i += 1;
        }
      }
      if (source[i] === 'n') i += 1;
      tokens.push({ type: 'number', value: source.slice(start, i), line });
      continue;
    }
    if (/[A-Za-z_$]/.test(ch)) {
      const start = i;
      i += 1;
      while (i < len && /[A-Za-z0-9_$]/.test(source[i])) i += 1;
      tokens.push({ type: 'ident', value: source.slice(start, i), line });
      continue;
    }
    if (source.startsWith('...', i)) {
      tokens.push({ type: 'punct', value: '...', line });
      i += 3;
      continue;
    }
    if (source.startsWith('=>', i)) {
      tokens.push({ type: 'punct', value: '=>', line });
      i += 2;
      continue;
    }
    // Emit single '>' so nested generics like Array<Record<string, Foo>> parse cleanly.
    if ('{}()[]<>;,:=|&?.*-+'.includes(ch)) {
      tokens.push({ type: 'punct', value: ch, line });
      i += 1;
      continue;
    }
    // Fail closed on backticks, decorators, regexes, or any unsupported token.
    return null;
  }
  return tokens;
}

class StrictTypeParser {
  constructor(tokens) {
    this.tokens = tokens;
    this.pos = 0;
  }

  peek(offset = 0) {
    return this.tokens[this.pos + offset] ?? null;
  }

  eof() {
    return this.pos >= this.tokens.length;
  }

  consume() {
    return this.tokens[this.pos++] ?? null;
  }

  matchPunct(val) {
    const t = this.peek();
    if (t && t.type === 'punct' && t.value === val) {
      this.pos += 1;
      return true;
    }
    return false;
  }

  matchIdent(val) {
    const t = this.peek();
    if (t && t.type === 'ident' && t.value === val) {
      this.pos += 1;
      return true;
    }
    return false;
  }

  expectIdent() {
    const t = this.peek();
    if (!t || t.type !== 'ident') return null;
    this.pos += 1;
    return t;
  }

  expectString() {
    const t = this.peek();
    if (!t || t.type !== 'string') return null;
    this.pos += 1;
    return t;
  }

  prevLine() {
    return this.tokens[this.pos - 1]?.line ?? -1;
  }

  hasSameLineNext() {
    const next = this.peek();
    return Boolean(next) && next.line === this.prevLine();
  }

  consumeStatementBoundary() {
    const endLine = this.prevLine();
    if (this.matchPunct(';')) return true;
    if (this.eof()) return true;
    return this.peek().line > endLine;
  }

  parseProgram() {
    while (!this.eof()) {
      if (this.matchPunct(';')) continue;
      let ok = false;
      if (this.matchIdent('import')) {
        ok = this.parseImportType();
      } else if (this.matchIdent('export')) {
        ok = this.parseExportTypeOrInterface();
      } else if (this.matchIdent('type')) {
        ok = this.parseTypeAliasTail(0);
      } else if (this.matchIdent('interface')) {
        ok = this.parseInterfaceTail(0);
      } else {
        return false;
      }
      if (!ok || !this.consumeStatementBoundary()) return false;
    }
    return true;
  }

  parseSpecifierList() {
    if (!this.matchPunct('{')) return false;
    let count = 0;
    while (!this.eof() && !this.matchPunct('}')) {
      const name = this.expectIdent();
      if (!name) return false;
      count += 1;
      if (this.matchIdent('as')) {
        if (!this.expectIdent()) return false;
      }
      if (!this.matchPunct(',')) {
        return count > 0 && this.matchPunct('}');
      }
    }
    return count > 0 && this.tokens[this.pos - 1]?.value === '}';
  }

  parseImportType() {
    if (!this.hasSameLineNext() || !this.matchIdent('type')) return false;
    if (!this.hasSameLineNext()) return false;
    if (this.peek()?.type === 'punct' && this.peek().value === '{') {
      if (!this.parseSpecifierList()) return false;
    } else if (this.matchPunct('*')) {
      if (!this.matchIdent('as') || !this.expectIdent()) return false;
    } else {
      const def = this.expectIdent();
      if (!def || FORBIDDEN_DECL_NAMES.has(def.value)) return false;
    }
    if (!this.matchIdent('from') || !this.expectString()) return false;
    return true;
  }

  parseExportTypeOrInterface() {
    if (!this.hasSameLineNext()) return false;
    if (this.matchIdent('interface')) {
      return this.parseInterfaceTail(0);
    }
    if (!this.matchIdent('type')) return false;
    if (!this.hasSameLineNext()) return false;
    if (this.peek()?.type === 'punct' && this.peek().value === '{') {
      if (!this.parseSpecifierList()) return false;
      if (this.matchIdent('from')) {
        if (!this.expectString()) return false;
      }
      return true;
    }
    if (this.matchPunct('*')) {
      if (this.matchIdent('as') && !this.expectIdent()) return false;
      if (!this.matchIdent('from') || !this.expectString()) return false;
      return true;
    }
    return this.parseTypeAliasTail(0);
  }

  parseTypeParams(depth) {
    if (depth > MAX_PARSE_DEPTH) return false;
    if (this.peek()?.type !== 'punct' || this.peek().value !== '<') return true;
    if (!this.hasSameLineNext()) return false;
    this.consume();
    if (this.matchPunct('>')) return false;
    while (!this.eof()) {
      if (!this.expectIdent()) return false;
      if (this.matchIdent('extends')) {
        if (!this.parseTypeExpr(depth + 1)) return false;
      }
      if (this.matchPunct('=')) {
        if (!this.parseTypeExpr(depth + 1)) return false;
      }
      if (this.matchPunct(',')) {
        if (this.matchPunct('>')) return true;
        continue;
      }
      return this.matchPunct('>');
    }
    return false;
  }

  parseTypeArgs(depth) {
    if (depth > MAX_PARSE_DEPTH) return false;
    if (this.peek()?.type !== 'punct' || this.peek().value !== '<') return true;
    if (!this.hasSameLineNext()) return true;
    this.consume();
    if (this.matchPunct('>')) return false;
    while (!this.eof()) {
      if (!this.parseTypeExpr(depth + 1)) return false;
      if (this.matchPunct(',')) {
        if (this.matchPunct('>')) return true;
        continue;
      }
      return this.matchPunct('>');
    }
    return false;
  }

  parseTypeAliasTail(depth) {
    // Enforce TypeScript `[no LineTerminator here]` between `type` and its identifier
    // so ASI forms like `type\nFoo = 1` (runtime JS assignment) always fail closed.
    if (!this.hasSameLineNext()) return false;
    const name = this.expectIdent();
    if (!name || FORBIDDEN_DECL_NAMES.has(name.value)) return false;
    if (!this.parseTypeParams(depth + 1)) return false;
    if (!this.matchPunct('=')) return false;
    if (!this.parseTypeExpr(depth + 1)) return false;
    return true;
  }

  parseInterfaceTail(depth) {
    // Enforce TypeScript `[no LineTerminator here]` between `interface` and its identifier.
    if (!this.hasSameLineNext()) return false;
    const name = this.expectIdent();
    if (!name || FORBIDDEN_DECL_NAMES.has(name.value)) return false;
    if (!this.parseTypeParams(depth + 1)) return false;
    if (this.matchIdent('extends')) {
      while (true) {
        if (!this.parseTypeRef(depth + 1)) return false;
        if (!this.matchPunct(',')) break;
      }
    }
    if (!this.parseObjectType(depth + 1)) return false;
    return true;
  }

  parseTypeExpr(depth) {
    if (depth > MAX_PARSE_DEPTH) return false;
    if (this.peek()?.type === 'punct' && (this.peek().value === '|' || this.peek().value === '&')) {
      this.consume();
    }
    if (!this.parsePrimaryType(depth + 1)) return false;
    while (this.peek()?.type === 'punct' && (this.peek().value === '|' || this.peek().value === '&')) {
      this.consume();
      if (!this.parsePrimaryType(depth + 1)) return false;
    }
    return true;
  }

  parsePrimaryType(depth) {
    if (depth > MAX_PARSE_DEPTH) return false;
    if (this.matchIdent('keyof')) {
      this.matchIdent('readonly');
    } else if (this.matchIdent('readonly')) {
      this.matchIdent('keyof');
    }
    const tok = this.peek();
    if (!tok) return false;

    if (tok.type === 'string' || tok.type === 'number') {
      this.consume();
    } else if (tok.type === 'punct' && (tok.value === '-' || tok.value === '+')) {
      this.consume();
      if (this.peek()?.type !== 'number') return false;
      this.consume();
    } else if (tok.type === 'punct' && tok.value === '{') {
      if (!this.parseObjectType(depth + 1)) return false;
    } else if (tok.type === 'punct' && tok.value === '[') {
      if (!this.parseTupleType(depth + 1)) return false;
    } else if (tok.type === 'punct' && tok.value === '(') {
      if (!this.parseFunctionOrParenType(depth + 1)) return false;
    } else if (tok.type === 'ident' && tok.value === 'import') {
      if (!this.parseInlineImportType(depth + 1)) return false;
    } else if (tok.type === 'ident' && PRIMITIVE_TYPE_KEYWORDS.has(tok.value)) {
      this.consume();
    } else if (tok.type === 'ident') {
      if (!this.parseTypeRef(depth + 1)) return false;
    } else {
      return false;
    }

    // Postfix array T[] and indexed access T[K] must stay on the same line as T so
    // TypeScript ASI on `type A = Foo\n[0]` (runtime array expression) fails closed.
    while (this.peek()?.type === 'punct' && this.peek().value === '[' && this.hasSameLineNext()) {
      this.consume();
      if (this.matchPunct(']')) continue;
      if (!this.parseTypeExpr(depth + 1)) return false;
      if (!this.matchPunct(']')) return false;
    }
    return true;
  }

  parseInlineImportType(depth) {
    if (!this.matchIdent('import')) return false;
    if (!this.matchPunct('(') || !this.expectString() || !this.matchPunct(')')) return false;
    if (!this.matchPunct('.') || !this.expectIdent()) return false;
    while (this.matchPunct('.')) {
      if (!this.expectIdent()) return false;
    }
    return this.parseTypeArgs(depth + 1);
  }

  parseTypeRef(depth) {
    const first = this.expectIdent();
    if (!first || FORBIDDEN_TYPE_REF_KEYWORDS.has(first.value)) return false;
    while (this.matchPunct('.')) {
      if (!this.expectIdent()) return false;
    }
    return this.parseTypeArgs(depth + 1);
  }

  parseParamList(depth) {
    if (!this.matchPunct('(')) return false;
    if (this.matchPunct(')')) return true;
    while (!this.eof()) {
      this.matchPunct('...');
      if (!this.expectIdent()) return false;
      this.matchPunct('?');
      if (!this.matchPunct(':')) return false;
      if (!this.parseTypeExpr(depth + 1)) return false;
      if (this.matchPunct(',')) {
        if (this.matchPunct(')')) return true;
        continue;
      }
      return this.matchPunct(')');
    }
    return false;
  }

  parseFunctionOrParenType(depth) {
    const saved = this.pos;
    if (this.parseParamList(depth + 1) && this.hasSameLineNext() && this.matchPunct('=>')) {
      return this.parseTypeExpr(depth + 1);
    }
    this.pos = saved;
    if (!this.matchPunct('(')) return false;
    if (!this.parseTypeExpr(depth + 1)) return false;
    return this.matchPunct(')');
  }

  parseTupleType(depth) {
    if (!this.matchPunct('[')) return false;
    if (this.matchPunct(']')) return true;
    while (!this.eof()) {
      this.matchPunct('...');
      // Optional labeled tuple element: label?: Type or label: Type
      const saved = this.pos;
      if (this.peek()?.type === 'ident') {
        const after = this.peek(1);
        const after2 = this.peek(2);
        if (after?.type === 'punct' && after.value === ':') {
          this.pos += 2;
        } else if (after?.type === 'punct' && after.value === '?' && after2?.type === 'punct' && after2.value === ':') {
          this.pos += 3;
        }
      }
      if (!this.parseTypeExpr(depth + 1)) {
        this.pos = saved;
        return false;
      }
      this.matchPunct('?');
      if (this.matchPunct(',')) {
        if (this.matchPunct(']')) return true;
        continue;
      }
      return this.matchPunct(']');
    }
    return false;
  }

  parseObjectType(depth) {
    if (depth > MAX_PARSE_DEPTH) return false;
    if (!this.matchPunct('{')) return false;
    while (!this.eof()) {
      if (this.matchPunct('}')) return true;
      if (this.matchPunct(';') || this.matchPunct(',')) continue;

      const memberStartLine = this.peek().line;
      // Optional readonly modifier unless 'readonly' itself is the property name
      if (
        this.peek()?.type === 'ident'
        && this.peek().value === 'readonly'
        && this.peek(1)?.value !== ':'
        && this.peek(1)?.value !== '?'
      ) {
        this.consume();
      }

      if (this.matchPunct('[')) {
        // Index signature `[key: string]: Value` or mapped type `[key in Type]?: Value`
        if (!this.expectIdent()) return false;
        if (!this.matchPunct(':') && !this.matchIdent('in')) return false;
        if (!this.parseTypeExpr(depth + 1) || !this.matchPunct(']')) return false;
        if (this.peek()?.type === 'punct' && (this.peek().value === '-' || this.peek().value === '+')) {
          this.consume();
        }
        this.matchPunct('?');
        if (!this.matchPunct(':')) return false;
        if (!this.parseTypeExpr(depth + 1)) return false;
      } else {
        const keyTok = this.peek();
        if (!keyTok || (keyTok.type !== 'ident' && keyTok.type !== 'string' && keyTok.type !== 'number')) {
          return false;
        }
        this.consume();
        this.matchPunct('?');
        if (this.peek()?.type === 'punct' && (this.peek().value === '<' || this.peek().value === '(')) {
          if (!this.parseTypeParams(depth + 1)) return false;
          if (!this.parseParamList(depth + 1)) return false;
          if (!this.matchPunct(':')) return false;
          if (!this.parseTypeExpr(depth + 1)) return false;
        } else {
          if (!this.matchPunct(':')) return false;
          if (!this.parseTypeExpr(depth + 1)) return false;
        }
      }

      const endLine = this.tokens[this.pos - 1]?.line ?? memberStartLine;
      if (this.matchPunct(',') || this.matchPunct(';')) continue;
      if (this.peek()?.type === 'punct' && this.peek().value === '}') continue;
      // Require an explicit separator (',' or ';') or a newline before the next member
      if (!this.peek() || this.peek().line === endLine) return false;
    }
    return false;
  }
}

export function isStrictTypeOnlyTsSource(source) {
  if (typeof source !== 'string') return false;
  const tokens = tokenizeTs(source);
  if (!tokens) return false;
  const parser = new StrictTypeParser(tokens);
  return parser.parseProgram();
}
