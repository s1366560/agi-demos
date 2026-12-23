// RFC 2253 Distinguished Name parser and publisher matcher aligned 1:1 with
// builder-util-runtime@9.7.1 (rfc2253Parser.js) and
// electron-updater@6.8.12 (windowsExecutableCodeSignatureVerifier.js).
// Zero npm imports: uses Node.js built-in globals only.

const strictUtf8Decoder = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });

function utf8SequenceLength(leadByte) {
  if (leadByte < 0x80) return 1;
  if (leadByte >= 0xc2 && leadByte <= 0xdf) return 2;
  if (leadByte >= 0xe0 && leadByte <= 0xef) return 3;
  if (leadByte >= 0xf0 && leadByte <= 0xf4) return 4;
  return 0;
}

function tryDecodeUtf8(bytes) {
  try {
    return strictUtf8Decoder.decode(bytes);
  } catch {
    return null;
  }
}

// Decode each valid UTF-8 sequence as UTF-8, and any other byte (e.g. \FC) as Latin-1.
function decodeEscapedBytes(bytes) {
  let result = '';
  let i = 0;
  while (i < bytes.length) {
    const length = utf8SequenceLength(bytes[i]);
    const decoded =
      length === 0 || i + length > bytes.length ? null : tryDecodeUtf8(bytes.subarray(i, i + length));
    if (decoded === null) {
      result += String.fromCharCode(bytes[i]);
      i += 1;
    } else {
      result += decoded;
      i += length;
    }
  }
  return result;
}

export function parseDn(seq) {
  const result = new Map();
  if (typeof seq !== 'string') return result;

  let quoted = false;
  let key = null;
  let token = '';
  let nextNonSpace = 0;
  const trimmed = seq.trim();

  for (let i = 0; i <= trimmed.length; i += 1) {
    if (i === trimmed.length) {
      if (key !== null) {
        result.set(key, token);
      }
      break;
    }
    const ch = trimmed[i];
    if (quoted) {
      if (ch === '"') {
        quoted = false;
        continue;
      }
    } else {
      if (ch === '"') {
        quoted = true;
        continue;
      }
      if (ch === '\\') {
        // A run of \XX hex pairs is the UTF-8 encoding of the escaped characters.
        const hexPairs = /^(?:\\[0-9a-fA-F]{2})+/.exec(trimmed.slice(i));
        if (hexPairs === null) {
          if (i + 1 < trimmed.length) {
            i += 1;
            token += trimmed[i];
          }
        } else {
          i += hexPairs[0].length - 1;
          token += decodeEscapedBytes(Buffer.from(hexPairs[0].replace(/\\/g, ''), 'hex'));
        }
        continue;
      }
      if (key === null && ch === '=') {
        key = token;
        token = '';
        continue;
      }
      if (ch === ',' || ch === ';' || ch === '+') {
        if (key !== null) {
          result.set(key, token);
        }
        key = null;
        token = '';
        continue;
      }
    }
    if (ch === ' ' && !quoted) {
      if (token.length === 0) {
        continue;
      }
      if (i > nextNonSpace) {
        let j = i;
        while (trimmed[j] === ' ') {
          j += 1;
        }
        nextNonSpace = j;
      }
      if (
        nextNonSpace >= trimmed.length ||
        trimmed[nextNonSpace] === ',' ||
        trimmed[nextNonSpace] === ';' ||
        (key === null && trimmed[nextNonSpace] === '=') ||
        (key !== null && trimmed[nextNonSpace] === '+')
      ) {
        i = nextNonSpace - 1;
        continue;
      }
    }
    token += ch;
  }

  return result;
}

export function matchesWindowsPublisherNames(subject, publisherNames) {
  const subjectDn = parseDn(subject);
  const subjectCn = subjectDn.get('CN') ?? null;
  if (typeof subject !== 'string' || !subject.trim() || !Array.isArray(publisherNames)) {
    return { matched: false, matchedEntry: null, subjectCn };
  }

  for (const entry of publisherNames) {
    if (typeof entry !== 'string' || !entry) continue;
    const dn = parseDn(entry);
    let matched = false;
    if (dn.size > 0) {
      matched = Array.from(dn.keys()).every((key) => dn.get(key) === subjectDn.get(key));
    } else {
      matched = entry === subjectDn.get('CN');
    }
    if (matched) {
      return { matched: true, matchedEntry: entry, subjectCn };
    }
  }

  return { matched: false, matchedEntry: null, subjectCn };
}
