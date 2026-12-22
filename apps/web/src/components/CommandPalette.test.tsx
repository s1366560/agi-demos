import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { CommandPalette, type CommandAction } from '@/components/CommandPalette';
import { localeRuntime } from '@/i18n/localeRuntime';

describe('CommandPalette', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    act(() => localeRuntime.setLocale('en'));
  });

  it('closes the native dialog before a command opens another modal and captures focus', () => {
    const opener = document.createElement('button');
    document.body.append(opener);
    try {
      opener.focus();
      const run = vi.fn(() => document.activeElement);
      render(<CommandPalette open onClose={vi.fn()} actions={[
        { id:'settings', group:'Settings', label:'Settings', run },
      ]} />);
      const dialog = screen.getByTestId('command-palette') as HTMLDialogElement;
      const input = screen.getByPlaceholderText(/Type a command/i);
      const close = vi.fn(() => { dialog.open = false; });
      Object.defineProperty(dialog, 'close', { value: close, configurable: true });
      input.focus();
      fireEvent.keyDown(input, { key: 'Enter' });
      expect(close).toHaveBeenCalledBefore(run);
      expect(run).toHaveReturnedWith(opener);
    } finally {
      opener.remove();
    }
  });

  it('uses native dialog semantics, scrolls active item into view, localizes copy, and executes on Enter', () => {
    const scrollSpy = vi.fn();
    Element.prototype.scrollIntoView = scrollSpy;
    const runFirst = vi.fn();
    const runSecond = vi.fn();
    const onClose = vi.fn();
    const actions: CommandAction[] = [
      { id: 'a', group: 'Views', label: 'Agent Chat', run: runFirst },
      { id: 'b', group: 'Settings', label: 'Workspace Settings', run: runSecond },
    ];

    render(<CommandPalette open onClose={onClose} actions={actions} />);

    const dialog = screen.getByTestId('command-palette');
    expect(dialog.tagName).toBe('DIALOG');

    const input = screen.getByPlaceholderText(/Type a command/i);
    fireEvent.keyDown(input, { key: 'ArrowDown' });
    expect(scrollSpy).toHaveBeenCalledWith({ block: 'nearest' });

    fireEvent.keyDown(input, { key: 'Enter' });
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(runSecond).toHaveBeenCalledTimes(1);
    expect(runFirst).not.toHaveBeenCalled();

    act(() => localeRuntime.setLocale('zh-CN'));
    fireEvent.change(input, { target: { value: 'does-not-exist-xyz' } });
    expect(screen.getByText('没有匹配的命令')).toBeInTheDocument();
  });
});
