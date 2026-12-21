import { useCallback, useEffect, useRef } from 'react';

// The initial connection is handled by each provider's startup read.
export function useReconnect(connected: boolean | null) {
  const listeners = useRef(new Set<() => void>());
  const wasOffline = useRef(false);
  useEffect(() => {
    if (connected && wasOffline.current) {
      for (const listener of listeners.current) {
        try {
          listener();
        } catch {
          /* An unavailable plugin cannot block its peers. */
        }
      }
    }
    wasOffline.current = connected === false;
  }, [connected]);
  return useCallback((listener: () => void) => {
    const subscribers = listeners.current;
    subscribers.add(listener);
    return () => {
      subscribers.delete(listener);
    };
  }, []);
}
