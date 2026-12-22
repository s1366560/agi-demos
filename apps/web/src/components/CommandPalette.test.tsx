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

  it('releases modal focus before running a command that opens another dialog', () => {
    const run = vi.fn(() => ({
      open: screen.getByTestId('command-palette').hasAttribute('open'),
      focused: document.activeElement === screen.getByText('Launcher'),
    }));
    render(<button type="button">Launcher</button>);
    screen.getByText('Launcher').focus();
    render(<CommandPalette open onClose={vi.fn()} actions={[
      { id: 'settings', group: 'Host', label: 'Settings', run },
    ]} />);
    const input = screen.getByLabelText('Filter commands');
    input.focus();
    fireEvent.keyDown(input, { key: 'Enter' });
    expect(run).toHaveBeenCalledTimes(1);
    expect(run).toHaveReturnedWith({ open: false, focused: true });
  });

  it('uses native dialog semantics, scrolls active item into view, localizes copy, and executes on Enter', () => {
    const scrollSpy = vi.fn();
    Element.prototype.scrollIntoView = scrollSpy;
    const runFirst = vi.fn();
    const runSecond = vi.fn(() => document.activeElement === launcher &&
      !screen.getByTestId('command-palette').hasAttribute('open'));
    const onClose = vi.fn();
    const actions: CommandAction[] = [
      { id: 'a', group: 'Views', label: 'Agent Chat', run: runFirst },
      { id: 'b', group: 'Settings', label: 'Workspace Settings', run: runSecond },
    ];

    render(<button>Open commands</button>);
    const launcher = screen.getByRole('button', { name: 'Open commands' });
    launcher.focus();
    render(<CommandPalette open onClose={onClose} actions={actions} />);

    const dialog = screen.getByTestId('command-palette');
    expect(dialog.tagName).toBe('DIALOG');

    const input = screen.getByPlaceholderText(/Type a command/i);
    input.focus();
    fireEvent.keyDown(input, { key: 'ArrowDown' });
    expect(scrollSpy).toHaveBeenCalledWith({ block: 'nearest' });

    fireEvent.keyDown(input, { key: 'Enter' });
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(runSecond).toHaveBeenCalledTimes(1);
    expect(runSecond).toHaveReturnedWith(true);
    expect(runFirst).not.toHaveBeenCalled();

    act(() => localeRuntime.setLocale('zh-CN'));
    fireEvent.change(input, { target: { value: 'does-not-exist-xyz' } });
    expect(screen.getByText('没有匹配的命令')).toBeInTheDocument();
  });
});
