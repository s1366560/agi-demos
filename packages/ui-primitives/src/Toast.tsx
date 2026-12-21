import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react';

export type ToastTone = 'info' | 'success' | 'warning' | 'danger';

export interface ToastItem {
  id: string;
  message: string;
  title?: string;
  tone?: ToastTone;
  durationMs?: number;
}

export interface ToastProps {
  message: string;
  title?: string;
  tone?: ToastTone;
  onDismiss?: () => void;
  dismissLabel?: string;
  className?: string;
}

export function Toast({
  message,
  title,
  tone = 'info',
  onDismiss,
  dismissLabel = 'Dismiss',
  className,
}: ToastProps) {
  return (
    <div
      className={['ui-toast', `ui-toast-${tone}`, className].filter(Boolean).join(' ')}
      role={tone === 'danger' ? 'alert' : 'status'}
    >
      <div className="ui-toast-copy">
        {title ? <div className="ui-toast-title">{title}</div> : null}
        <div className="ui-toast-message">{message}</div>
      </div>
      {onDismiss ? (
        <button
          type="button"
          className="btn ghost sm ui-toast-dismiss"
          onClick={onDismiss}
          aria-label={dismissLabel}
        >
          ×
        </button>
      ) : null}
    </div>
  );
}

export interface ToastContextValue {
  toasts: readonly ToastItem[];
  pushToast: (toast: Omit<ToastItem, 'id'> & { id?: string }) => string;
  dismissToast: (id: string) => void;
  clearToasts: () => void;
}

const ToastContext = createContext<ToastContextValue | null>(null);

export interface ToastProviderProps {
  children: ReactNode;
  defaultDurationMs?: number;
}

export function ToastProvider({ children, defaultDurationMs = 4500 }: ToastProviderProps) {
  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const timersRef = useRef<Map<string, ReturnType<typeof setTimeout>>>(new Map());
  const seqRef = useRef(1);

  const dismissToast = useCallback((id: string) => {
    const existing = timersRef.current.get(id);
    if (existing) {
      clearTimeout(existing);
      timersRef.current.delete(id);
    }
    setToasts((prev) => prev.filter((item) => item.id !== id));
  }, []);

  const clearToasts = useCallback(() => {
    for (const timer of timersRef.current.values()) {
      clearTimeout(timer);
    }
    timersRef.current.clear();
    setToasts([]);
  }, []);

  const pushToast = useCallback(
    (input: Omit<ToastItem, 'id'> & { id?: string }) => {
      const id = input.id ?? `toast-${seqRef.current++}`;
      const durationMs = input.durationMs ?? defaultDurationMs;
      const item: ToastItem = {
        id,
        message: input.message,
        title: input.title,
        tone: input.tone ?? 'info',
        durationMs,
      };
      setToasts((prev) => [...prev.filter((entry) => entry.id !== id), item]);
      const prevTimer = timersRef.current.get(id);
      if (prevTimer) clearTimeout(prevTimer);
      if (durationMs > 0) {
        const timer = setTimeout(() => {
          timersRef.current.delete(id);
          setToasts((prev) => prev.filter((entry) => entry.id !== id));
        }, durationMs);
        timersRef.current.set(id, timer);
      }
      return id;
    },
    [defaultDurationMs],
  );

  useEffect(() => {
    return () => {
      for (const timer of timersRef.current.values()) {
        clearTimeout(timer);
      }
      timersRef.current.clear();
    };
  }, []);

  const value = useMemo<ToastContextValue>(
    () => ({ toasts, pushToast, dismissToast, clearToasts }),
    [toasts, pushToast, dismissToast, clearToasts],
  );

  return (
    <ToastContext.Provider value={value}>
      {children}
      {toasts.length > 0 ? (
        <div className="ui-toast-viewport" aria-live="polite" aria-atomic="false">
          {toasts.map((item) => (
            <Toast
              key={item.id}
              title={item.title}
              message={item.message}
              tone={item.tone}
              onDismiss={() => dismissToast(item.id)}
            />
          ))}
        </div>
      ) : null}
    </ToastContext.Provider>
  );
}

export function useToast(): ToastContextValue {
  const ctx = useContext(ToastContext);
  if (!ctx) {
    throw new Error('useToast must be used within a ToastProvider');
  }
  return ctx;
}
