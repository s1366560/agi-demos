import React, { useEffect, useMemo, useRef, useState } from 'react';
import { Command, CornerDownLeft, Search } from 'lucide-react';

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
  const [query, setQuery] = useState('');
  const [selectedIndex, setSelectedIndex] = useState(0);
  const opener = useRef<HTMLElement | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return actions;
    return actions.filter((a) =>
      `${a.label} ${a.group} ${a.keywords ?? ''}`.toLowerCase().includes(q),
    );
  }, [actions, query]);

  useEffect(() => {
    if (open) {
      opener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      setQuery('');
      setSelectedIndex(0);
      const focus = setTimeout(() => inputRef.current?.focus(), 0);
      return () => clearTimeout(focus);
    }
  }, [open]);

  useEffect(() => {
    setSelectedIndex((idx) => (filtered.length === 0 ? 0 : Math.min(idx, filtered.length - 1)));
  }, [filtered.length]);

  if (!open) return null;

  const execute = (action: CommandAction | undefined): void => {
    if (!action) return;
    opener.current?.focus({ preventScroll: true });
    onClose();
    action.run();
  };

  return (
    <div
      className="cmdk-backdrop"
      role="dialog"
      aria-label="Command palette"
      data-testid="command-palette"
      onClick={onClose}
    >
      <div className="cmdk-dialog" onClick={(e) => e.stopPropagation()}>
        <div className="cmdk-search-row">
          <Search size={15} style={{ color: 'var(--text-muted)' }} />
          <input
            ref={inputRef}
            aria-label="Filter commands"
            className="cmdk-input"
            placeholder="Type a command, tab, or session..."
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
            <Command size={10} />K
          </span>
        </div>

        <div className="cmdk-list">
          {filtered.length === 0 ? (
            <div style={{ padding: 16, textAlign: 'center', color: 'var(--text-muted)' }}>
              No matching commands
            </div>
          ) : (
            filtered.map((action, idx) => (
              <button
                key={action.id}
                type="button"
                className={`cmdk-item ${idx === selectedIndex ? 'active' : ''}`}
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
                  {action.shortcut ?? (idx === selectedIndex ? <CornerDownLeft size={12} /> : '')}
                </span>
              </button>
            ))
          )}
        </div>
      </div>
    </div>
  );
}
