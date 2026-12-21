// Keep diagnostics out of the shell and history. This filter only checks the
// shape of display strings. It never determines severity or whether to retry.
const pathOrKey = /(?:^|[\s"'(:：=])(?:[a-z]:[\\/]|[~.]?\/\S|\\\\)|^[\w-]+(?:\.[\w-]+){2,}$/i;
const diagnostic = /[\r\n{}]|\b\w*(?:error|exception)\b\s*[:：]|:\/\/|bearer\s|(?:authorization|token|api[_-]?key|password|secret)\s*[:=]|\bsk-[\w-]{8,}/i;

export function displayText(value: unknown, limit = 500): string {
  const text = typeof value === 'string' ? value.trim() : '';
  return text.length > limit || pathOrKey.test(text) || diagnostic.test(text) ? '' : text;
}
