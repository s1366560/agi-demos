import { focusSurface } from '@/host/frame/focus';
import React, { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Command, CornerDownLeft, Search } from 'lucide-react';
import { useI18n } from '@/i18n/localeRuntime';

export interface CommandAction {
  id: string;
  label: string;
  group: string;
  shortcut?: string;
  keywords?: string;
  run: () => void;
}

export interface CommandPaletteProps {
  open: boolean;
  onClose: () => void;
  actions: CommandAction[];
}

export function CommandPalette({
  open,
  onClose,
  actions,
}: CommandPaletteProps): React.JSX.Element | null {
  const { t } = useI18n();
  const [query, setQuery] = useState('');
  const [selectedIndex, setSelectedIndex] = useState(0);
  const dialogRef = useRef<HTMLDialogElement | null>(null);
  const opener = useRef<HTMLElement | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const activeItemRef = useRef<HTMLButtonElement | null>(null);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return actions;
    return actions.filter((a) =>
      `${a.label} ${a.group} ${a.keywords ?? ''}`.toLowerCase().includes(q),
    );
  }, [actions, query]);

  useLayoutEffect(() => {
    if (!open) return;
    opener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    setQuery('');
    setSelectedIndex(0);
    const dialog = dialogRef.current;
    if (dialog) {
      if (typeof dialog.showModal === 'function') {
        try {
          if (!dialog.open) dialog.showModal();
        } catch {
          dialog.setAttribute('open', '');
        }
      } else {
        dialog.setAttribute('open', '');
      }
    }
    const focusTimer = setTimeout(() => inputRef.current?.focus(), 0);
    return () => {
      clearTimeout(focusTimer);
      if (dialog) {
        if (typeof dialog.close === 'function' && dialog.open) {
          try {
            dialog.close();
          } catch {
            dialog.removeAttribute('open');
          }
        } else {
          dialog.removeAttribute('open');
        }
      }
      const prev = opener.current;
      opener.current = null;
      if (prev && prev.isConnected) {
        queueMicrotask(() => focusSurface(prev));
      }
    };
  }, [open]);

  useEffect(() => {
    setSelectedIndex((idx) => (filtered.length === 0 ? 0 : Math.min(idx, filtered.length - 1)));
  }, [filtered.length]);

  useEffect(() => {
    if (!open) return;
    const item = activeItemRef.current;
    if (item && typeof item.scrollIntoView === 'function') {
      item.scrollIntoView({ block: 'nearest' });
    }
  }, [open, selectedIndex, filtered.length]);

  if (!open) return null;

  const execute = (action: CommandAction | undefined): void => {
    if (!action) return;
    // A native modal makes its opener inert. Restore it before a command
    // such as Settings captures the element to focus when that dialog closes.
    dialogRef.current?.close?.();
    focusSurface(opener.current);
    onClose();
    action.run();
  };

  return (
    <dialog
      ref={dialogRef}
      className="cmdk-layer"
      aria-label={t('shell.commandPalette')}
      aria-modal="true"
      data-testid="command-palette"
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
      onClick={(e) => {
        if (e.target === dialogRef.current) onClose();
      }}
    >
      <div className="cmdk-dialog" onClick={(e) => e.stopPropagation()}>
        <div className="cmdk-search-row">
          <Search size={15} style={{ color: 'var(--text-muted)' }} aria-hidden="true" />
          <input
            ref={inputRef}
            aria-label={t('palette.filterLabel')}
            className="cmdk-input"
            placeholder={t('palette.placeholder')}
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setSelectedIndex(0);
            }}
            onKeyDown={(e) => {
              if (e.key === 'Escape') {
                e.preventDefault();
                onClose();
              } else if (e.key === 'ArrowDown') {
                e.preventDefault();
                setSelectedIndex((prev) =>
                  filtered.length === 0 ? 0 : (prev + 1) % filtered.length,
                );
              } else if (e.key === 'ArrowUp') {
                e.preventDefault();
                setSelectedIndex((prev) =>
                  filtered.length === 0 ? 0 : (prev - 1 + filtered.length) % filtered.length,
                );
              } else if (e.key === 'Enter') {
                e.preventDefault();
                execute(filtered[selectedIndex]);
              }
            }}
          />
          <span className="pill" style={{ fontSize: 10 }}>
            <Command size={10} aria-hidden="true" />K
          </span>
        </div>

        <div className="cmdk-list" role="listbox" aria-label={t('shell.commandPalette')}>
          {filtered.length === 0 ? (
            <div style={{ padding: 16, textAlign: 'center', color: 'var(--text-muted)' }}>
              {t('palette.empty')}
            </div>
          ) : (
            filtered.map((action, idx) => {
              const active = idx === selectedIndex;
              return (
                <button
                  key={action.id}
                  ref={active ? activeItemRef : undefined}
                  type="button"
                  role="option"
                  aria-selected={active}
                  className={`cmdk-item ${active ? 'active' : ''}`}
                  onMouseEnter={() => setSelectedIndex(idx)}
                  onClick={() => execute(action)}
                >
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
                    <span className="pill" style={{ fontSize: 10 }}>
                      {action.group}
                    </span>
                    <span>{action.label}</span>
                  </span>
                  <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                    {action.shortcut ?? (active ? <CornerDownLeft size={12} aria-hidden="true" /> : '')}
                  </span>
                </button>
              );
            })
          )}
        </div>
      </div>
    </dialog>
  );
}
