export function denied(error: unknown) {
  return !!error && typeof error === 'object' && 'status' in error && [401,403].includes(Number(error.status));
}
