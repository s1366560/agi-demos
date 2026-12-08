/** Only the message, a protocol identifier and an HTTP status cross into a signed page. */
export function pageErrorReply(error: unknown) {
  const source = error instanceof Error ? error : undefined;
  const message = source?.message ?? 'page_request_failed';
  const status = source && 'status' in source && typeof source.status === 'number' &&
    Number.isInteger(source.status) && source.status >= 400 && source.status <= 599
    ? source.status : undefined;
  const supplied = source && 'code' in source ? source.code : undefined;
  const code = source?.name === 'AbortError' ? 'page_request_aborted'
    : typeof supplied === 'string' && /^[a-z][a-z0-9_]{0,127}$/.test(supplied) ? supplied
    : /^[a-z][a-z0-9]*(?:_[a-z0-9]+)+$/.test(message) && message.length <= 128 ? message
    : status === undefined ? 'page_request_failed' : 'page_http_error';
  return { type: 'error', error: message, code, ...(status === undefined ? {} : { status }) };
}
