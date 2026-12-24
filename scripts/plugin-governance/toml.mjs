// Zero-dependency TOML and Cargo.lock parser covering all agistack-plugin.toml,
// Cargo.toml, rust-toolchain.toml, and Cargo.lock constructs used in this repo.

function isWs(ch) {
  return ch === ' ' || ch === '\t' || ch === '\r' || ch === '\n';
}

function isBareKeyChar(ch) {
  return /[A-Za-z0-9_-]/.test(ch);
}

class TomlScanner {
  constructor(src) {
    this.src = src;
    this.pos = 0;
    this.len = src.length;
  }

  peek(offset = 0) {
    return this.src[this.pos + offset] ?? '';
  }

  skipInlineWs() {
    while (this.pos < this.len && (this.src[this.pos] === ' ' || this.src[this.pos] === '\t')) {
      this.pos += 1;
    }
  }

  skipWsAndComments() {
    while (this.pos < this.len) {
      const ch = this.src[this.pos];
      if (isWs(ch)) {
        this.pos += 1;
      } else if (ch === '#') {
        while (this.pos < this.len && this.src[this.pos] !== '\n') this.pos += 1;
      } else {
        break;
      }
    }
  }

  skipLineTail() {
    this.skipInlineWs();
    if (this.peek() === '#') {
      while (this.pos < this.len && this.src[this.pos] !== '\n') this.pos += 1;
    }
    if (this.peek() === '\r') this.pos += 1;
    if (this.peek() === '\n') this.pos += 1;
  }

  readBasicString() {
    if (this.src.startsWith('"""', this.pos)) {
      this.pos += 3;
      if (this.peek() === '\r') this.pos += 1;
      if (this.peek() === '\n') this.pos += 1;
      let out = '';
      while (this.pos < this.len && !this.src.startsWith('"""', this.pos)) {
        out += this.readEscapedOrChar(true);
      }
      if (!this.src.startsWith('"""', this.pos)) throw new Error('Unterminated multiline TOML string');
      this.pos += 3;
      return out;
    }
    this.pos += 1; // opening "
    let out = '';
    while (this.pos < this.len && this.src[this.pos] !== '"') {
      out += this.readEscapedOrChar(false);
    }
    if (this.peek() !== '"') throw new Error('Unterminated TOML string');
    this.pos += 1;
    return out;
  }

  readEscapedOrChar(multiline) {
    const ch = this.src[this.pos];
    if (ch !== '\\') {
      this.pos += 1;
      return ch;
    }
    this.pos += 1;
    const esc = this.src[this.pos];
    if (multiline && (esc === '\n' || esc === '\r' || esc === ' ' || esc === '\t')) {
      while (this.pos < this.len && isWs(this.src[this.pos])) this.pos += 1;
      return '';
    }
    this.pos += 1;
    switch (esc) {
      case 'n': return '\n';
      case 'r': return '\r';
      case 't': return '\t';
      case '\\': return '\\';
      case '"': return '"';
      case 'b': return '\b';
      case 'f': return '\f';
      case 'u': {
        const hex = this.src.slice(this.pos, this.pos + 4);
        this.pos += 4;
        return String.fromCodePoint(Number.parseInt(hex, 16));
      }
      case 'U': {
        const hex = this.src.slice(this.pos, this.pos + 8);
        this.pos += 8;
        return String.fromCodePoint(Number.parseInt(hex, 16));
      }
      default:
        throw new Error(`Invalid TOML escape \\${esc}`);
    }
  }

  readLiteralString() {
    if (this.src.startsWith("'''", this.pos)) {
      this.pos += 3;
      if (this.peek() === '\r') this.pos += 1;
      if (this.peek() === '\n') this.pos += 1;
      const end = this.src.indexOf("'''", this.pos);
      if (end < 0) throw new Error('Unterminated multiline literal TOML string');
      const out = this.src.slice(this.pos, end);
      this.pos = end + 3;
      return out;
    }
    this.pos += 1;
    const start = this.pos;
    while (this.pos < this.len && this.src[this.pos] !== "'") this.pos += 1;
    if (this.peek() !== "'") throw new Error('Unterminated literal TOML string');
    const out = this.src.slice(start, this.pos);
    this.pos += 1;
    return out;
  }

  readKeyPart() {
    this.skipInlineWs();
    const ch = this.peek();
    if (ch === '"') return this.readBasicString();
    if (ch === "'") return this.readLiteralString();
    const start = this.pos;
    while (this.pos < this.len && isBareKeyChar(this.src[this.pos])) this.pos += 1;
    if (this.pos === start) throw new Error(`Expected TOML key at offset ${this.pos}`);
    return this.src.slice(start, this.pos);
  }

  readKeyPath() {
    const parts = [this.readKeyPart()];
    while (true) {
      this.skipInlineWs();
      if (this.peek() !== '.') break;
      this.pos += 1;
      parts.push(this.readKeyPart());
    }
    return parts;
  }

  readArray() {
    this.pos += 1; // [
    const out = [];
    while (true) {
      this.skipWsAndComments();
      if (this.peek() === ']') {
        this.pos += 1;
        return out;
      }
      out.push(this.readValue());
      this.skipWsAndComments();
      if (this.peek() === ',') {
        this.pos += 1;
        continue;
      }
      if (this.peek() === ']') {
        this.pos += 1;
        return out;
      }
      throw new Error(`Expected ',' or ']' in TOML array at offset ${this.pos}`);
    }
  }

  readInlineTable() {
    this.pos += 1; // {
    const obj = {};
    while (true) {
      this.skipWsAndComments();
      if (this.peek() === '}') {
        this.pos += 1;
        return obj;
      }
      const keyPath = this.readKeyPath();
      this.skipInlineWs();
      if (this.peek() !== '=') throw new Error(`Expected '=' in inline table at offset ${this.pos}`);
      this.pos += 1;
      this.skipInlineWs();
      setNested(obj, keyPath, this.readValue());
      this.skipWsAndComments();
      if (this.peek() === ',') {
        this.pos += 1;
        continue;
      }
      if (this.peek() === '}') {
        this.pos += 1;
        return obj;
      }
      throw new Error(`Expected ',' or '}' in inline table at offset ${this.pos}`);
    }
  }

  readValue() {
    this.skipInlineWs();
    const ch = this.peek();
    if (ch === '"') return this.readBasicString();
    if (ch === "'") return this.readLiteralString();
    if (ch === '[') return this.readArray();
    if (ch === '{') return this.readInlineTable();
    const start = this.pos;
    while (this.pos < this.len && !/[\s,#\r\n\]}]/.test(this.src[this.pos])) this.pos += 1;
    const raw = this.src.slice(start, this.pos);
    if (raw === 'true') return true;
    if (raw === 'false') return false;
    const cleaned = raw.replaceAll('_', '');
    if (/^[+-]?(?:0|[1-9]\d*)$/.test(cleaned)) return Number.parseInt(cleaned, 10);
    if (/^[+-]?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$/.test(cleaned)) return Number.parseFloat(cleaned);
    throw new Error(`Unsupported TOML value '${raw}' at offset ${start}`);
  }
}

function setNested(target, keyPath, value) {
  let cursor = target;
  for (let i = 0; i < keyPath.length - 1; i += 1) {
    const key = keyPath[i];
    if (cursor[key] === undefined) cursor[key] = {};
    if (Array.isArray(cursor[key])) cursor = cursor[key][cursor[key].length - 1];
    else cursor = cursor[key];
  }
  cursor[keyPath[keyPath.length - 1]] = value;
}

function navigateTable(root, keyPath, isArrayOfTables) {
  let cursor = root;
  for (let i = 0; i < keyPath.length - 1; i += 1) {
    const key = keyPath[i];
    if (cursor[key] === undefined) cursor[key] = {};
    cursor = Array.isArray(cursor[key]) ? cursor[key][cursor[key].length - 1] : cursor[key];
  }
  const last = keyPath[keyPath.length - 1];
  if (isArrayOfTables) {
    if (!Array.isArray(cursor[last])) cursor[last] = [];
    const entry = {};
    cursor[last].push(entry);
    return entry;
  }
  if (cursor[last] === undefined) cursor[last] = {};
  return Array.isArray(cursor[last]) ? cursor[last][cursor[last].length - 1] : cursor[last];
}

export function parseToml(text) {
  const scanner = new TomlScanner(text);
  const root = {};
  let current = root;
  while (true) {
    scanner.skipWsAndComments();
    if (scanner.pos >= scanner.len) break;
    if (scanner.peek() === '[') {
      const isArray = scanner.peek(1) === '[';
      scanner.pos += isArray ? 2 : 1;
      const keyPath = scanner.readKeyPath();
      scanner.skipInlineWs();
      const close = isArray ? ']]' : ']';
      if (!scanner.src.startsWith(close, scanner.pos)) {
        throw new Error(`Expected '${close}' at offset ${scanner.pos}`);
      }
      scanner.pos += close.length;
      current = navigateTable(root, keyPath, isArray);
      scanner.skipLineTail();
      continue;
    }
    const keyPath = scanner.readKeyPath();
    scanner.skipInlineWs();
    if (scanner.peek() !== '=') throw new Error(`Expected '=' after key at offset ${scanner.pos}`);
    scanner.pos += 1;
    const value = scanner.readValue();
    setNested(current, keyPath, value);
    scanner.skipLineTail();
  }
  return root;
}

export function parseCargoLock(text) {
  const parsed = parseToml(text);
  const packages = Array.isArray(parsed.package)
    ? parsed.package.map((pkg) => ({
      name: pkg.name,
      version: pkg.version,
      source: pkg.source ?? null,
      checksum: pkg.checksum ?? null,
      dependencies: Array.isArray(pkg.dependencies) ? pkg.dependencies : [],
    }))
    : [];
  return { version: parsed.version ?? null, packages };
}
