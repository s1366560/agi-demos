type LogMethod = (...args: unknown[]) => void;

export interface Logger {
  debug: LogMethod;
  info: LogMethod;
  warn: LogMethod;
  error: LogMethod;
}

function verbose(): boolean {
  try {
    return globalThis.localStorage?.getItem('memstack.page.debug') === '1';
  } catch {
    return false;
  }
}

/** Page log. Verbose lines stay off unless the page opts in. */
export const logger: Logger = {
  debug: (...args) => {
    if (verbose()) console.debug(...args);
  },
  info: (...args) => {
    if (verbose()) console.info(...args);
  },
  warn: (...args) => console.warn(...args),
  error: (...args) => console.error(...args),
};
