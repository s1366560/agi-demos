import '@testing-library/jest-dom/vitest';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { useState } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { BOT_INK_KEYS, BotAvatar, RoomAvatar, resolveBotInk } from './Avatar';
import {
  Dialog, EmptyState, HoverTip, MiddleEllipsis, PopoverMenu,
  SearchInput, Segmented, SelectMenu, Switch, splitMiddleEllipsis,
} from './Controls';
import { DynamicIsland, IslandNotice, IslandPager, IslandPanel, IslandPod } from './DynamicIsland';
import { usePrefersReducedMotion } from './motion';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';

type PartialBot = Pick<BotDefinition, 'id' | 'name' | 'avatar' | 'color' | 'is_main'>;

function makeBot(overrides: Partial<PartialBot> = {}): PartialBot {
  return { id: 'bot-coder', name: 'Code Reviewer', avatar: '', color: undefined, is_main: false, ...overrides };
}

function dispatchKey(target: EventTarget, key: string, opts: { isComposing?: boolean; keyCode?: number } = {}) {
  const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });
  if (opts.isComposing !== undefined) Object.defineProperty(event, 'isComposing', { value: opts.isComposing });
  if (opts.keyCode !== undefined) Object.defineProperty(event, 'keyCode', { value: opts.keyCode });
  act(() => { target.dispatchEvent(event); });
  return event;
}

afterEach(() => { vi.restoreAllMocks(); });

describe('Canonical UI carriers', () => {
  it('assigns deterministic semantic ink and renders main star, admin star, working/waiting/failed badges, and RoomAvatar clusters', () => {
    expect(BOT_INK_KEYS).toEqual([
      'blue', 'cyan', 'green', 'orange', 'red', 'violet',
      'magenta', 'yellow', 'brown', 'gray', 'black', 'aurora',
    ]);
    expect(resolveBotInk({ id: 'chief', is_main: true })).toBe('blue');
    expect(resolveBotInk({ id: 'chief' })).toBe('blue');
    expect(resolveBotInk({ id: 'bot-1', color: 'aurora' })).toBe('aurora');
    const autoInk = resolveBotInk({ id: 'worker-alpha' });
    expect(autoInk).toBe(resolveBotInk({ id: 'worker-alpha' }));
    expect(['black', 'gray', 'brown', 'aurora']).not.toContain(autoInk);

    const mainBot = makeBot({ id: 'chief', name: 'Chief', is_main: true });
    const { rerender, container } = render(<BotAvatar bot={mainBot} size={40} />);
    expect(container.querySelector('.bt-avatar')).toHaveAttribute('data-ink', 'blue');
    expect(container.querySelector('[data-badge="main"]')).toBeInTheDocument();

    rerender(<BotAvatar bot={mainBot} state="working" />);
    expect(container.querySelector('[data-badge="working"]')).toBeInTheDocument();

    rerender(<BotAvatar bot={mainBot} state="waiting" />);
    expect(container.querySelector('[data-badge="waiting"]')).toBeInTheDocument();

    rerender(<BotAvatar bot={mainBot} state="failed" />);
    expect(container.querySelector('[data-badge="failed"]')).toBeInTheDocument();

    rerender(<BotAvatar bot={makeBot({ id: 'lead', name: 'Lead' })} admin />);
    expect(container.querySelector('[data-badge="admin"]')).toBeInTheDocument();

    rerender(<BotAvatar bot={mainBot} showBadge={false} />);
    expect(container.querySelector('[data-badge]')).toBeNull();

    const members = [
      makeBot({ id: 'a', name: 'Alice', color: 'blue' }),
      makeBot({ id: 'b', name: 'Bob', color: 'green' }),
      makeBot({ id: 'c', name: 'Cara', color: 'violet' }),
      makeBot({ id: 'd', name: 'Dan', color: 'orange' }),
    ];
    rerender(<RoomAvatar members={members} size={36} />);
    expect(container.querySelectorAll('.bt-avatar')).toHaveLength(3);
    expect(container.querySelector('.bt-room-avatar-more')).toHaveTextContent('+1');

    rerender(<RoomAvatar members={[]} room={{ id: 'room-1', name: 'Empty Room' }} />);
    expect(container.querySelector('[aria-label="Empty Room"]')).toBeInTheDocument();
  });

  it('ignores Escape during IME composition in Dialog, traps Tab focus, and restores focus on close', () => {
    function Harness() {
      const [open, setOpen] = useState(false);
      return (
        <div>
          <button type="button" onClick={() => setOpen(true)}>Open Dialog</button>
          <Dialog open={open} onClose={() => setOpen(false)} title="Inspect Bot">
            <button type="button">First</button>
            <button type="button">Last</button>
          </Dialog>
        </div>
      );
    }

    render(<Harness />);
    const opener = screen.getByRole('button', { name: 'Open Dialog' });
    opener.focus();
    fireEvent.click(opener);
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    expect(document.activeElement).not.toBe(opener);

    dispatchKey(document, 'Escape', { isComposing: true });
    dispatchKey(document, 'Escape', { keyCode: 229 });
    expect(screen.getByRole('dialog')).toBeInTheDocument();

    dispatchKey(document, 'Escape');
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(document.activeElement).toBe(opener);
  });

  it('closes only the top-most layer on Escape across nested DynamicIsland and Dialogs', () => {
    const closeIsland = vi.fn();
    const closeOuter = vi.fn();
    const closeInner = vi.fn();

    function NestedHarness() {
      const [islandOpen, setIslandOpen] = useState(true);
      const [outerOpen, setOuterOpen] = useState(true);
      const [innerOpen, setInnerOpen] = useState(true);
      return (
        <div>
          <DynamicIsland
            pill={<span>Chief</span>}
            expanded={islandOpen}
            onClose={() => { closeIsland(); setIslandOpen(false); }}
            pods={[{
              id: 'approvals',
              open: islandOpen,
              node: (
                <IslandPod
                  label="Pending approvals" count={2} open={islandOpen}
                  onClick={() => setIslandOpen((v) => !v)}
                  panel={<IslandPanel label="Approval deck">Approve bash</IslandPanel>}
                />
              ),
            }]}
          />
          <Dialog open={outerOpen} onClose={() => { closeOuter(); setOuterOpen(false); }} title="Outer">Outer</Dialog>
          <Dialog open={innerOpen} onClose={() => { closeInner(); setInnerOpen(false); }} title="Inner">Inner</Dialog>
        </div>
      );
    }

    render(<NestedHarness />);
    expect(screen.getAllByRole('dialog')).toHaveLength(2);

    dispatchKey(document, 'Escape');
    expect(closeInner).toHaveBeenCalledTimes(1);
    expect(closeOuter).not.toHaveBeenCalled();
    expect(closeIsland).not.toHaveBeenCalled();

    dispatchKey(document, 'Escape');
    expect(closeOuter).toHaveBeenCalledTimes(1);
    expect(closeIsland).not.toHaveBeenCalled();

    dispatchKey(document, 'Escape');
    expect(closeIsland).toHaveBeenCalledTimes(1);
  });

  it('expands DynamicIsland pod, shows IslandNotice, ignores IME Escape, and restores focus on close', () => {
    function IslandHarness() {
      const [open, setOpen] = useState(false);
      return (
        <DynamicIsland
          pill={<span>Chief<IslandNotice shown label="Memory updated" /></span>}
          expanded={open}
          onClose={() => setOpen(false)}
          pods={[{
            id: 'goal',
            open,
            node: (
              <IslandPod
                dotTone="green" label="Group goal" meta="2/4" open={open}
                onClick={() => setOpen((v) => !v)}
                panel={
                  <IslandPanel label="Goal details" footer={<span>Stage 2</span>}>
                    <button type="button">Pause goal</button>
                  </IslandPanel>
                }
              />
            ),
          }]}
        />
      );
    }

    render(<IslandHarness />);
    expect(screen.getByText('Memory updated')).toBeInTheDocument();

    const podBtn = screen.getByRole('button', { name: /Group goal/i });
    podBtn.focus();
    fireEvent.click(podBtn);
    expect(screen.getByRole('region', { name: 'Goal details' })).toBeInTheDocument();

    const pauseBtn = screen.getByRole('button', { name: 'Pause goal' });
    pauseBtn.focus();

    dispatchKey(document, 'Escape', { isComposing: true });
    dispatchKey(document, 'Escape', { keyCode: 229 });
    expect(screen.getByRole('region', { name: 'Goal details' })).toBeInTheDocument();

    dispatchKey(document, 'Escape');
    expect(screen.queryByRole('region', { name: 'Goal details' })).toBeNull();
    expect(document.activeElement).toBe(podBtn);
  });

  it('cycles IslandPager with buttons and ArrowLeft/ArrowRight while skipping inputs, selects, and contentEditable', () => {
    const onStep = vi.fn();
    render(
      <div>
        <IslandPager count={3} index={1} onStep={onStep} onSelect={vi.fn()} label="Approvals" />
        <input aria-label="Text input" />
        <textarea aria-label="Text area" />
        <select aria-label="Picker"><option value="a">A</option></select>
        <div role="textbox" contentEditable suppressContentEditableWarning aria-label="Editable">Draft</div>
      </div>,
    );

    expect(screen.getByText('2/3')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Previous' }));
    fireEvent.click(screen.getByRole('button', { name: 'Next' }));
    dispatchKey(window, 'ArrowRight');
    dispatchKey(window, 'ArrowLeft');
    expect(onStep).toHaveBeenCalledTimes(4);
    expect(onStep).toHaveBeenNthCalledWith(1, -1);
    expect(onStep).toHaveBeenNthCalledWith(2, 1);
    expect(onStep).toHaveBeenNthCalledWith(3, 1);
    expect(onStep).toHaveBeenNthCalledWith(4, -1);

    dispatchKey(window, 'ArrowRight', { isComposing: true });
    dispatchKey(window, 'ArrowLeft', { keyCode: 229 });
    for (const el of [
      screen.getByLabelText('Text input'),
      screen.getByLabelText('Text area'),
      screen.getByLabelText('Picker'),
      screen.getByLabelText('Editable'),
    ]) {
      el.focus();
      dispatchKey(el, 'ArrowRight');
      dispatchKey(el, 'ArrowLeft');
    }
    expect(onStep).toHaveBeenCalledTimes(4);
  });

  it('operates Switch, Segmented, SelectMenu, PopoverMenu, HoverTip, MiddleEllipsis, EmptyState, SearchInput, and reduced-motion hook', () => {
    const onSwitch = vi.fn();
    const onSeg = vi.fn();
    const onSelect = vi.fn();
    const onMenuAction = vi.fn();
    const onSearch = vi.fn();

    Object.defineProperty(window, 'matchMedia', {
      writable: true,
      configurable: true,
      value: vi.fn().mockImplementation((query: string) => ({
        matches: query === '(prefers-reduced-motion: reduce)',
        media: query,
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
      })),
    });

    function ReducedProbe() {
      return <span data-testid="reduced">{String(usePrefersReducedMotion())}</span>;
    }

    render(
      <div>
        <ReducedProbe />
        <Switch checked={false} onChange={onSwitch} label="Autonomous mode" />
        <Segmented
          label="Inbox filter" value="needs" onChange={onSeg}
          options={[{ value: 'needs', label: 'Needs you' }, { value: 'unread', label: 'Unread' }]}
        />
        <SelectMenu
          label="Room mode" value="admin" onChange={onSelect}
          options={[{ value: 'admin', label: 'Admin first' }, { value: 'all', label: 'Everyone' }]}
        />
        <PopoverMenu
          label="More actions"
          trigger={({ toggle, ref, open }) => (
            <button type="button" ref={ref} aria-expanded={open} onClick={toggle}>Menu Trigger</button>
          )}
          items={[
            { id: 'pin', label: 'Pin chat', onSelect: onMenuAction },
            { id: 'mute', label: 'Mute', danger: true, separatorBefore: true, onSelect: vi.fn() },
          ]}
        />
        <HoverTip content="Quick hint" delayMs={0}><button type="button">Tip Target</button></HoverTip>
        <MiddleEllipsis text="/workspace/packages/deeply/nested/config.schema.json" />
        <EmptyState title="Nothing pending" description="All clear" action={<button type="button">Refresh</button>} />
        <SearchInput value="hello" onChange={onSearch} placeholder="Search bots" />
      </div>,
    );

    expect(screen.getByTestId('reduced')).toHaveTextContent('true');

    fireEvent.click(screen.getByRole('switch', { name: 'Autonomous mode' }));
    expect(onSwitch).toHaveBeenCalledWith(true);

    const segGroup = screen.getByRole('group', { name: 'Inbox filter' });
    fireEvent.keyDown(segGroup, { key: 'ArrowRight' });
    expect(onSeg).toHaveBeenCalledWith('unread');

    const selectTrigger = screen.getByRole('button', { name: 'Room mode' });
    fireEvent.click(selectTrigger);
    dispatchKey(document, 'Escape', { isComposing: true });
    expect(screen.getByRole('listbox')).toBeInTheDocument();
    dispatchKey(document, 'Escape');
    expect(screen.queryByRole('listbox')).toBeNull();
    expect(document.activeElement).toBe(selectTrigger);
    fireEvent.click(selectTrigger);
    fireEvent.click(screen.getByRole('option', { name: 'Everyone' }));
    expect(onSelect).toHaveBeenCalledWith('all');

    const menuTrigger = screen.getByRole('button', { name: 'Menu Trigger' });
    fireEvent.click(menuTrigger);
    expect(screen.getByRole('menu', { name: 'More actions' })).toBeInTheDocument();
    dispatchKey(document, 'Escape', { isComposing: true });
    expect(screen.getByRole('menu')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('menuitem', { name: 'Pin chat' }));
    expect(onMenuAction).toHaveBeenCalledTimes(1);
    expect(document.activeElement).toBe(menuTrigger);

    const tipBtn = screen.getByRole('button', { name: 'Tip Target' });
    fireEvent.focus(tipBtn);
    expect(screen.getByRole('tooltip')).toHaveTextContent('Quick hint');
    fireEvent.blur(tipBtn);
    expect(screen.queryByRole('tooltip')).toBeNull();

    expect(splitMiddleEllipsis('/workspace/packages/deeply/nested/config.schema.json').tail).toContain('config.schema.json');
    expect(screen.getByTitle('/workspace/packages/deeply/nested/config.schema.json')).toBeInTheDocument();
    expect(screen.getByText('Nothing pending')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Clear search' }));
    expect(onSearch).toHaveBeenCalledWith('');
  });
});
