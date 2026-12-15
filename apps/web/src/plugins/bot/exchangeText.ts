// Display defense for legacy exchanges. Never alter the canonical records or
// use display text as evidence, a message key or input to an operation.
const privatePath = /(?:file:\/\/\/|\b[A-Za-z]:[\\/]|\\\\|~\/|(?<![\w./:])\/(?=[\w.-]+\/)|\/(?:Users|home|var|root|private|tmp|Volumes|mnt)\/)[^\n\r\t"'`<>，。；、)\]}]+/gu;
const reference = /\b(?:[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}|[0-9a-f]{32,}|(?:msg|req|dlg|task|sess|delegation)[_-][\w-]{8,})\b/gi;
const credentials = /(?:\bBearer\s+[^\s,;"']+|\b(?:password|token|secret|api[_-]?key|authorization)\b["']?\s*[:=]\s*["']?(?:(?:basic|bearer)\s+)?[^\s,;"']+|\bsk-[a-z0-9_-]{12,})/gi;

export function exchangeText(text: string) {
  return text.replace(privatePath, '[…]').replace(credentials, '[…]').replace(reference, '[…]');
}
