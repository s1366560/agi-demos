/** Host failures preserve their human-readable message and may carry an HTTP response status. */
export interface PageHostError extends Error {
  readonly code: string;
  readonly status?: number;
}

export function isPageHostError(error: unknown): error is PageHostError {
  return error instanceof Error && 'code' in error && typeof error.code === 'string';
}

/** Make errors from older page runtimes readable by the same client. Native aborts pass through. */
export function normalizePageError(value: unknown): Error {
  if (isPageHostError(value) || (value instanceof Error && value.name === 'AbortError')) return value;
  const error = value instanceof Error ? value : new Error(typeof value === 'string' ? value : 'page_request_failed');
  const status = 'status' in error && typeof error.status === 'number' && Number.isInteger(error.status) &&
    error.status >= 400 && error.status <= 599 ? error.status : undefined;
  const code = error.message.length <= 128 && /^[a-z][a-z0-9]*(?:_[a-z0-9]+)+$/.test(error.message)
    ? error.message : status ? 'page_http_error' : 'page_request_failed';
  return Object.assign(new Error(error.message, { cause: error }), { code, ...(status ? { status } : {}) });
}
