/**
 * Zero-dependency streaming partial JSON scanner aligned with
 * deepseek-harness `PartialArguments` semantics.
 *
 * Extracts top-level string fields and byte-size estimates from incomplete
 * streamed tool argument JSON without throwing or allocating full ASTs.
 */

export const PARTIAL_FIELD_KEYS = [
  'title',
  'description',
  'objective',
  'task',
  'command',
  'cmd',
  'query',
  'pattern',
  'regex',
  'url',
  'href',
  'file_path',
  'filepath',
  'path',
  'target',
  'filename',
  'file',
  'prompt',
  'message',
  'symbol',
  'name',
  'summary',
] as const;

export const PARTIAL_BYTE_SIZE_KEYS = [
  'content',
  'new_string',
  'new_str',
  'patch',
  'diff',
  'text',
  'code',
] as const;

function decodeJsonStringFragment(raw: string, startQuoteIdx: number): { value: string; endIdx: number } {
  let out = '';
  let i = startQuoteIdx + 1;
  while (i < raw.length) {
    const ch = raw[i];
    if (ch === '"') {
      return { value: out, endIdx: i + 1 };
    }
    if (ch === '\\') {
      if (i + 1 >= raw.length) {
        return { value: out, endIdx: raw.length };
      }
      const esc = raw[i + 1];
      switch (esc) {
        case '"':
          out += '"';
          i += 2;
          break;
        case '\\':
          out += '\\';
          i += 2;
          break;
        case '/':
          out += '/';
          i += 2;
          break;
        case 'b':
          out += '\b';
          i += 2;
          break;
        case 'f':
          out += '\f';
          i += 2;
          break;
        case 'n':
          out += '\n';
          i += 2;
          break;
        case 'r':
          out += '\r';
          i += 2;
          break;
        case 't':
          out += '\t';
          i += 2;
          break;
        case 'u': {
          const hex = raw.slice(i + 2, i + 6);
          if (hex.length === 4 && /^[0-9a-fA-F]{4}$/.test(hex)) {
            out += String.fromCharCode(parseInt(hex, 16));
            i += 6;
          } else {
            return { value: out, endIdx: raw.length };
          }
          break;
        }
        default:
          out += esc;
          i += 2;
          break;
      }
      continue;
    }
    out += ch;
    i += 1;
  }
  return { value: out, endIdx: raw.length };
}

function skipWhitespace(raw: string, idx: number): number {
  let i = idx;
  while (i < raw.length && /\s/.test(raw[i])) i += 1;
  return i;
}

function skipNonStringValue(raw: string, idx: number): number {
  let i = idx;
  let depth = 0;
  let inString = false;
  while (i < raw.length) {
    const ch = raw[i];
    if (inString) {
      if (ch === '\\') {
        i += 2;
        continue;
      }
      if (ch === '"') inString = false;
      i += 1;
      continue;
    }
    if (ch === '"') {
      inString = true;
    } else if (ch === '{' || ch === '[') {
      depth += 1;
    } else if (ch === '}' || ch === ']') {
      if (depth === 0) return i;
      depth -= 1;
    } else if (ch === ',' && depth === 0) {
      return i;
    }
    i += 1;
  }
  return i;
}

/**
 * Scan top-level string fields from complete or partially-streamed JSON object text.
 */
export function scanTopLevelPartialStrings(rawJson: string): Record<string, string> {
  const result: Record<string, string> = {};
  const trimmed = rawJson.trim();
  if (!trimmed.startsWith('{')) return result;

  // Fast path when complete valid JSON
  if (trimmed.endsWith('}')) {
    try {
      const parsed = JSON.parse(trimmed) as unknown;
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
          if (typeof v === 'string') {
            result[k] = v;
          } else if (typeof v === 'number' || typeof v === 'boolean') {
            result[k] = String(v);
          }
        }
        return result;
      }
    } catch {
      // Fall through to streaming scanner
    }
  }

  let i = skipWhitespace(trimmed, 1);
  while (i < trimmed.length) {
    if (trimmed[i] === '}') break;
    if (trimmed[i] === ',') {
      i = skipWhitespace(trimmed, i + 1);
      continue;
    }
    if (trimmed[i] !== '"') break;
    const keyRes = decodeJsonStringFragment(trimmed, i);
    const key = keyRes.value;
    i = skipWhitespace(trimmed, keyRes.endIdx);
    if (i >= trimmed.length || trimmed[i] !== ':') break;
    i = skipWhitespace(trimmed, i + 1);
    if (i >= trimmed.length) break;

    if (trimmed[i] === '"') {
      const valRes = decodeJsonStringFragment(trimmed, i);
      result[key] = valRes.value;
      i = skipWhitespace(trimmed, valRes.endIdx);
    } else {
      const start = i;
      const end = skipNonStringValue(trimmed, i);
      const token = trimmed.slice(start, end).trim();
      if (token && !token.startsWith('{') && !token.startsWith('[')) {
        result[key] = token;
      }
      i = skipWhitespace(trimmed, end);
    }
  }

  return result;
}

export function extractPartialString(rawJson: string | undefined, key: string): string | null {
  if (!rawJson) return null;
  const fields = scanTopLevelPartialStrings(rawJson);
  const val = fields[key];
  return typeof val === 'string' && val.length > 0 ? val : null;
}

/**
 * Extract the highest-priority human-readable preview field from streamed tool arguments,
 * collapsing whitespace and capping length to `maxLen` (default 160 chars).
 */
export function extractPartialField(
  rawJson: string | undefined,
  preferredKeys: readonly string[] = PARTIAL_FIELD_KEYS,
  maxLen = 160,
): string | null {
  if (!rawJson) return null;
  const fields = scanTopLevelPartialStrings(rawJson);

  for (const key of preferredKeys) {
    const val = fields[key];
    if (typeof val === 'string') {
      const clean = val.replace(/\s+/g, ' ').trim();
      if (clean) {
        return clean.length > maxLen ? `${clean.slice(0, maxLen - 1)}…` : clean;
      }
    }
  }

  // Fallback to first non-empty scalar field
  for (const val of Object.values(fields)) {
    const clean = val.replace(/\s+/g, ' ').trim();
    if (clean) {
      return clean.length > maxLen ? `${clean.slice(0, maxLen - 1)}…` : clean;
    }
  }

  return null;
}

/**
 * Estimate streamed payload UTF-8 byte size for file write/edit tools.
 */
export function extractPartialByteSize(
  rawJson: string | undefined,
  keys: readonly string[] = PARTIAL_BYTE_SIZE_KEYS,
): number | null {
  if (!rawJson) return null;
  const fields = scanTopLevelPartialStrings(rawJson);
  let total = 0;
  for (const key of keys) {
    const val = fields[key];
    if (typeof val === 'string' && val.length > 0) {
      total += new TextEncoder().encode(val).length;
    }
  }
  return total > 0 ? total : null;
}

export function formatByteSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}
