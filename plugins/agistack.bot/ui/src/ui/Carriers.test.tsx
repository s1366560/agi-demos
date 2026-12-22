import '@testing-library/jest-dom/vitest';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { useRef, useState } from 'react';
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

function dispatchKey(target: EventTarget, key: string, opts: { isComposing?: boolean; keyCode?: number; shiftKey?: boolean } = {}) {
  const event = new KeyboardEvent('keydown', { key, shiftKey: opts.shiftKey ?? false, bubbles: true, cancelable: true });
  if (opts.isComposing !== undefined) Object.defineProperty(event, 'isComposing', { value: opts.isComposing });
  if (opts.keyCode !== undefined) Object.defineProperty(event, 'keyCode', { value: opts.keyCode });
  act(() => { target.dispatchEvent(event); });
  return event;
}

afterEach(() => { vi.restoreAllMocks(); });

describe('Canonical UI carriers', () => {
  it('assigns deterministic semantic ink and renders main/admin stars, status badges, and RoomAvatar clusters', () => {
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

    for (const st of ['working', 'waiting', 'failed'] as const) {
      rerender(<BotAvatar bot={mainBot} state={st} />);
      expect(container.querySelector(`[data-badge="${st}"]`)).toBeInTheDocument();
    }
    rerender(<BotAvatar bot={makeBot({ id: 'lead', name: 'Lead' })} admin />);
    expect(container.querySelector('[data-badge="admin"]')).toBeInTheDocument();
    rerender(<BotAvatar bot={mainBot} showBadge={false} />);
    expect(container.querySelector('[data-badge]')).toBeNull();

    const members = [
      makeBot({ id: 'a', name: 'Alice', color: 'blue' }), makeBot({ id: 'b', name: 'Bob', color: 'green' }),
      makeBot({ id: 'c', name: 'Cara', color: 'violet' }), makeBot({ id: 'd', name: 'Dan', color: 'orange' }),
    ];
    rerender(<RoomAvatar members={members} size={36} />);
    expect(container.querySelectorAll('.bt-avatar')).toHaveLength(3);
    expect(container.querySelector('.bt-room-avatar-more')).toHaveTextContent('+1');
    rerender(<RoomAvatar members={[]} room={{ id: 'room-1', name: 'Empty Room' }} />);
    expect(container.querySelector('[aria-label="Empty Room"]')).toBeInTheDocument();
  });

  it('portals Dialog to body, traps Tab/Shift+Tab, honors inner Escape claims, ignores IME Escape, and restores focus', () => {
    function Harness() {
      const [open, setOpen] = useState(false);
      const [emptyOpen, setEmptyOpen] = useState(false);
      const [query, setQuery] = useState('draft');
      return (
        <div className="bt-island">
          <button type="button" onClick={() => setOpen(true)}>Open Dialog</button>
          <button type="button" onClick={() => setEmptyOpen(true)}>Open Empty</button>
          <Dialog open={open} onClose={() => setOpen(false)} title="Inspect Bot">
            <SearchInput value={query} onChange={setQuery} placeholder="Filter" onKeyDown={(e) => { if (e.key === 'Escape' && query) { e.preventDefault(); e.stopPropagation(); setQuery(''); } }} />
            <button type="button">Last</button>
          </Dialog>
          <Dialog open={emptyOpen} onClose={() => setEmptyOpen(false)} label="Empty Modal"><span>Static notice</span></Dialog>
        </div>
      );
    }

    const { container } = render(<Harness />);
    const opener = screen.getByRole('button', { name: 'Open Dialog' });
    opener.focus();
    fireEvent.click(opener);
    const dialog = screen.getByRole('dialog');
    expect(dialog.closest('.bt-dialog-mask')?.parentElement).toBe(document.body);
    expect(container.querySelector('[role="dialog"]')).toBeNull();

    const closeBtn = screen.getByRole('button', { name: 'Close' });
    const lastBtn = screen.getByRole('button', { name: 'Last' });
    expect(document.activeElement).toBe(closeBtn);
    expect(dispatchKey(closeBtn, 'Tab', { shiftKey: true }).defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(lastBtn);
    expect(dispatchKey(lastBtn, 'Tab').defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(closeBtn);
    dialog.focus();
    dispatchKey(dialog, 'Tab', { shiftKey: true });
    expect(document.activeElement).toBe(lastBtn);
    dialog.focus();
    dispatchKey(dialog, 'Tab');
    expect(document.activeElement).toBe(closeBtn);

    const search = screen.getByRole('searchbox', { name: 'Filter' });
    search.focus();
    dispatchKey(search, 'Escape');
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    expect(search).toHaveValue('');
    dispatchKey(search, 'Escape', { isComposing: true });
    dispatchKey(search, 'Escape', { keyCode: 229 });
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    dispatchKey(search, 'Escape');
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(document.activeElement).toBe(opener);

    fireEvent.click(screen.getByRole('button', { name: 'Open Empty' }));
    const emptyDialog = screen.getByRole('dialog', { name: 'Empty Modal' });
    expect(document.activeElement).toBe(emptyDialog);
    expect(dispatchKey(emptyDialog, 'Tab').defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(emptyDialog);
  });

  it('isolates Tab/Shift+Tab in JSX-nested portaled Dialogs and closes only top-most layer on Escape', () => {
    const [closeIsland, closeOuter, closeInner] = [vi.fn(), vi.fn(), vi.fn()];

    function NestedHarness() {
      const [islandOpen, setIslandOpen] = useState(true);
      const [outerOpen, setOuterOpen] = useState(true);
      const [innerOpen, setInnerOpen] = useState(false);
      return (
        <div>
          <DynamicIsland
            pill={<span>Chief</span>} expanded={islandOpen} onClose={() => { closeIsland(); setIslandOpen(false); }}
            pods={[{ id: 'approvals', open: islandOpen, node: <IslandPod label="Pending approvals" count={2} open={islandOpen} onClick={() => setIslandOpen((v) => !v)} panel={<IslandPanel label="Approval deck">Approve bash</IslandPanel>} /> }]}
          />
          <Dialog open={outerOpen} onClose={() => { closeOuter(); setOuterOpen(false); }} title="Outer">
            <button type="button" onClick={() => setInnerOpen(true)}>Open Inner</button>
            <Dialog open={innerOpen} onClose={() => { closeInner(); setInnerOpen(false); }} title="Inner">
              <button type="button">Inner First</button>
              <button type="button">Inner Last</button>
            </Dialog>
          </Dialog>
        </div>
      );
    }

    render(<NestedHarness />);
    const outerDialog = screen.getByRole('dialog', { name: 'Outer' });
    const openInnerBtn = screen.getByRole('button', { name: 'Open Inner' });
    openInnerBtn.focus();
    fireEvent.click(openInnerBtn);

    const innerDialog = screen.getByRole('dialog', { name: 'Inner' });
    const innerClose = innerDialog.querySelector<HTMLButtonElement>('.bt-dialog-close')!;
    const innerFirst = screen.getByRole('button', { name: 'Inner First' });
    const innerLast = screen.getByRole('button', { name: 'Inner Last' });

    innerFirst.focus();
    const midTab = dispatchKey(innerFirst, 'Tab');
    expect(midTab.defaultPrevented).toBe(false);
    expect(outerDialog.contains(document.activeElement)).toBe(false);
    expect(document.activeElement).toBe(innerFirst);

    innerLast.focus();
    expect(dispatchKey(innerLast, 'Tab').defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(innerClose);
    expect(dispatchKey(innerClose, 'Tab', { shiftKey: true }).defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(innerLast);

    dispatchKey(innerLast, 'Escape');
    expect(closeInner).toHaveBeenCalledTimes(1);
    expect(closeOuter).not.toHaveBeenCalled();
    expect(closeIsland).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(openInnerBtn);

    dispatchKey(document, 'Escape');
    expect(closeOuter).toHaveBeenCalledTimes(1);
    expect(closeIsland).not.toHaveBeenCalled();
    dispatchKey(document, 'Escape');
    expect(closeIsland).toHaveBeenCalledTimes(1);
  });

  it('tracks data-has-pods on DynamicIsland, expands pod, ignores IME Escape, and restores focus', () => {
    function IslandHarness() {
      const [open, setOpen] = useState(false);
      return (
        <div>
          <DynamicIsland pill={<span>Solo</span>} label="Solo island" />
          <DynamicIsland pill={<span>Hover</span>} label="Compact island" hoverReveal pods={[{ id: 'p', node: <IslandPod label="Hidden" /> }]} />
          <DynamicIsland
            pill={<span>Chief<IslandNotice shown label="Memory updated" /></span>} expanded={open} onClose={() => setOpen(false)}
            pods={[{
              id: 'goal', open,
              node: <IslandPod dotTone="green" label="Group goal" meta="2/4" open={open} onClick={() => setOpen((v) => !v)} panel={<IslandPanel label="Goal details" footer={<span>Stage 2</span>}><button type="button">Pause goal</button></IslandPanel>} />,
            }]}
          />
        </div>
      );
    }

    render(<IslandHarness />);
    expect(screen.getByRole('region', { name: 'Solo island' })).toHaveAttribute('data-has-pods', 'false');
    expect(screen.getByRole('region', { name: 'Compact island' })).toHaveAttribute('data-has-pods', 'false');
    const mainIsland = screen.getByRole('region', { name: 'Conversation status' });
    expect(mainIsland).toHaveAttribute('data-has-pods', 'true');
    expect(mainIsland).not.toHaveAttribute('data-open');
    expect(screen.getByText('Memory updated')).toBeInTheDocument();

    const podBtn = screen.getByRole('button', { name: /Group goal/i });
    podBtn.focus();
    fireEvent.click(podBtn);
    expect(screen.getByRole('region', { name: 'Goal details' })).toBeInTheDocument();

    const pauseBtn = screen.getByRole('button', { name: 'Pause goal' });
    pauseBtn.focus();
    dispatchKey(pauseBtn, 'Escape', { isComposing: true });
    dispatchKey(pauseBtn, 'Escape', { keyCode: 229 });
    expect(screen.getByRole('region', { name: 'Goal details' })).toBeInTheDocument();
    dispatchKey(pauseBtn, 'Escape');
    expect(screen.queryByRole('region', { name: 'Goal details' })).toBeNull();
    expect(document.activeElement).toBe(podBtn);
  });

  it('cycles IslandPager with buttons and ArrowLeft/ArrowRight while skipping inputs, selects, and contentEditable', () => {
    const onStep = vi.fn();
    render(
      <div>
        <IslandPager count={3} index={1} onStep={onStep} onSelect={vi.fn()} label="Approvals" />
        <input aria-label="Text input" /><textarea aria-label="Text area" />
        <select aria-label="Picker"><option value="a">A</option></select>
        <div role="textbox" contentEditable suppressContentEditableWarning aria-label="Editable">Draft</div>
      </div>,
    );

    expect(screen.getByText('2/3')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Previous' }));
    fireEvent.click(screen.getByRole('button', { name: 'Next' }));
    dispatchKey(window, 'ArrowRight');
    dispatchKey(window, 'ArrowLeft');
    expect(onStep.mock.calls).toEqual([[-1], [1], [1], [-1]]);

    dispatchKey(window, 'ArrowRight', { isComposing: true });
    dispatchKey(window, 'ArrowLeft', { keyCode: 229 });
    for (const label of ['Text input', 'Text area', 'Picker', 'Editable']) {
      const el = screen.getByLabelText(label);
      el.focus();
      dispatchKey(el, 'ArrowRight');
      dispatchKey(el, 'ArrowLeft');
    }
    expect(onStep).toHaveBeenCalledTimes(4);
  });

  it('auto-focuses SelectMenu/PopoverMenu on open, wraps ArrowUp from idx -1, preserves onSelect focus, and operates Controls', () => {
    const [onSwitch, onSeg, onSelect, onPin, onSearch] = [vi.fn(), vi.fn(), vi.fn(), vi.fn(), vi.fn()];
    Object.defineProperty(window, 'matchMedia', {
      writable: true, configurable: true,
      value: vi.fn().mockImplementation((q: string) => ({
        matches: q === '(prefers-reduced-motion: reduce)', media: q, addEventListener: vi.fn(), removeEventListener: vi.fn(),
      })),
    });

    function ControlsHarness() {
      const renameRef = useRef<HTMLInputElement>(null);
      return (
        <div>
          <span data-testid="reduced">{String(usePrefersReducedMotion())}</span>
          <input ref={renameRef} aria-label="Rename target" />
          <Switch checked={false} onChange={onSwitch} label="Autonomous mode" />
          <Segmented label="Inbox filter" value="needs" onChange={onSeg} options={[{ value: 'needs', label: 'Needs you' }, { value: 'unread', label: 'Unread' }]} />
          <SelectMenu label="Room mode" value="mentions" onChange={onSelect} options={[{ value: 'admin', label: 'Admin first' }, { value: 'mentions', label: 'Mentions only' }, { value: 'all', label: 'Everyone' }]} />
          <PopoverMenu
            label="More actions"
            trigger={({ toggle, ref, open }) => <button type="button" ref={ref} aria-expanded={open} onClick={toggle}>Menu Trigger</button>}
            items={[
              { id: 'pin', label: 'Pin chat', onSelect: onPin },
              { id: 'rename', label: 'Rename', onSelect: () => renameRef.current?.focus() },
              { id: 'mute', label: 'Mute', danger: true, separatorBefore: true, onSelect: vi.fn() },
            ]}
          />
          <HoverTip content="Quick hint" delayMs={0}><button type="button">Tip Target</button></HoverTip>
          <MiddleEllipsis text="/workspace/packages/deeply/nested/config.schema.json" />
          <EmptyState title="Nothing pending" description="All clear" />
          <SearchInput value="hello" onChange={onSearch} placeholder="Search bots" />
        </div>
      );
    }

    render(<ControlsHarness />);
    expect(screen.getByTestId('reduced')).toHaveTextContent('true');
    fireEvent.click(screen.getByRole('switch', { name: 'Autonomous mode' }));
    expect(onSwitch).toHaveBeenCalledWith(true);
    fireEvent.keyDown(screen.getByRole('group', { name: 'Inbox filter' }), { key: 'ArrowRight' });
    expect(onSeg).toHaveBeenCalledWith('unread');

    const selectTrigger = screen.getByRole('button', { name: 'Room mode' });
    fireEvent.keyDown(selectTrigger, { key: 'ArrowDown' });
    const listbox = screen.getByRole('listbox');
    expect(document.activeElement).toBe(screen.getByRole('option', { name: 'Mentions only' }));
    fireEvent.keyDown(listbox, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(screen.getByRole('option', { name: 'Everyone' }));
    selectTrigger.focus();
    fireEvent.keyDown(listbox, { key: 'ArrowUp' });
    expect(document.activeElement).toBe(screen.getByRole('option', { name: 'Everyone' }));
    dispatchKey(listbox, 'Escape');
    expect(screen.queryByRole('listbox')).toBeNull();
    expect(document.activeElement).toBe(selectTrigger);
    fireEvent.click(selectTrigger);
    fireEvent.click(screen.getByRole('option', { name: 'Everyone' }));
    expect(onSelect).toHaveBeenCalledWith('all');

    const menuTrigger = screen.getByRole('button', { name: 'Menu Trigger' });
    fireEvent.click(menuTrigger);
    expect(document.activeElement).toBe(screen.getByRole('menuitem', { name: 'Pin chat' }));
    fireEvent.keyDown(screen.getByRole('menu'), { key: 'ArrowDown' });
    expect(document.activeElement).toBe(screen.getByRole('menuitem', { name: 'Rename' }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Rename' }));
    expect(document.activeElement).toBe(screen.getByLabelText('Rename target'));

    fireEvent.click(menuTrigger);
    fireEvent.click(screen.getByRole('menuitem', { name: 'Pin chat' }));
    expect(onPin).toHaveBeenCalledTimes(1);
    expect(document.activeElement).toBe(menuTrigger);

    const tipBtn = screen.getByRole('button', { name: 'Tip Target' });
    fireEvent.focus(tipBtn);
    expect(screen.getByRole('tooltip')).toHaveTextContent('Quick hint');
    fireEvent.blur(tipBtn);
    expect(screen.queryByRole('tooltip')).toBeNull();
    expect(splitMiddleEllipsis('/workspace/packages/deeply/nested/config.schema.json').tail).toContain('config.schema.json');
    expect(screen.getByText('Nothing pending')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Clear search' }));
    expect(onSearch).toHaveBeenCalledWith('');
  });

  it('portals Dialog inside open dialog.standalone-view when present and falls back to document.body otherwise', () => {
    const standalone = document.createElement('dialog');
    standalone.className = 'standalone-view';
    standalone.setAttribute('open', '');
    document.body.appendChild(standalone);

    try {
      const onClose = vi.fn();
      const { rerender, unmount } = render(
        <Dialog open onClose={onClose} title="Standalone Modal">
          <button type="button">First</button>
          <button type="button">Second</button>
        </Dialog>,
      );

      const dialog = screen.getByRole('dialog', { name: 'Standalone Modal' });
      const mask = dialog.closest('.bt-dialog-mask');
      expect(mask?.parentElement).toBe(standalone);
      expect(mask?.getAttribute('data-plugin')).toBe('agistack.bot');
      expect(mask?.parentElement).not.toBe(document.body);

      // Tab trap, Escape, and backdrop click all work inside dialog.standalone-view[open].
      const closeBtn = screen.getByRole('button', { name: 'Close' });
      const secondBtn = screen.getByRole('button', { name: 'Second' });
      expect(document.activeElement).toBe(closeBtn);
      expect(dispatchKey(closeBtn, 'Tab', { shiftKey: true }).defaultPrevented).toBe(true);
      expect(document.activeElement).toBe(secondBtn);
      expect(dispatchKey(secondBtn, 'Tab').defaultPrevented).toBe(true);
      expect(document.activeElement).toBe(closeBtn);

      fireEvent.mouseDown(mask!);
      expect(onClose).toHaveBeenCalledTimes(1);
      dispatchKey(dialog, 'Escape');
      expect(onClose).toHaveBeenCalledTimes(2);

      // When HostCanvasRenderer wraps the plugin in [data-plugin="agistack.bot"],
      // Dialog portals directly inside that @scope root.
      const pluginRoot = document.createElement('div');
      pluginRoot.setAttribute('data-plugin', 'agistack.bot');
      standalone.appendChild(pluginRoot);
      rerender(
        <Dialog open onClose={onClose} title="Scoped Standalone Modal">
          <button type="button">First</button>
        </Dialog>,
      );
      expect(
        screen.getByRole('dialog', { name: 'Scoped Standalone Modal' }).closest('.bt-dialog-mask')?.parentElement,
      ).toBe(pluginRoot);

      // Removing standalone-view falls back cleanly to document.body.
      standalone.remove();
      rerender(
        <Dialog open onClose={onClose} title="Standalone Modal">
          <button type="button">First</button>
        </Dialog>,
      );
      expect(screen.getByRole('dialog', { name: 'Standalone Modal' }).closest('.bt-dialog-mask')?.parentElement).toBe(
        document.body,
      );
      unmount();
    } finally {
      standalone.remove();
    }
  });

  it('keeps DynamicIsland, IslandPager, SelectMenu, and PopoverMenu idle while a native bot-modal dialog is open', () => {
    const onIslandClose = vi.fn();
    const onStep = vi.fn();
    const onMenuOpenChange = vi.fn();

    function ModalGuardHarness({ nativeOpen }: { nativeOpen: boolean }) {
      return (
        <div>
          <DynamicIsland
            pill={<span>Chief</span>}
            expanded
            onClose={onIslandClose}
            pods={[{
              id: 'approvals',
              open: true,
              node: (
                <IslandPod
                  label="Approvals"
                  count={2}
                  open
                  onClick={() => {}}
                  panel={
                    <IslandPanel label="Approval deck">
                      <IslandPager count={2} index={0} onStep={onStep} label="Pager" />
                    </IslandPanel>
                  }
                />
              ),
            }]}
          />
          <SelectMenu
            label="Mode"
            value="a"
            onChange={() => {}}
            options={[{ value: 'a', label: 'Alpha' }, { value: 'b', label: 'Beta' }]}
          />
          <PopoverMenu
            open
            onOpenChange={onMenuOpenChange}
            label="Quick menu"
            trigger={({ ref }) => <button type="button" ref={ref}>Trigger</button>}
            items={[{ id: 'one', label: 'Action one', onSelect: () => {} }]}
          />
          {nativeOpen ? (
            <dialog className="bot-modal" open aria-label="Bot settings">
              <button type="button">Inside native modal</button>
            </dialog>
          ) : null}
        </div>
      );
    }

    const { rerender } = render(<ModalGuardHarness nativeOpen />);
    fireEvent.click(screen.getByRole('button', { name: 'Mode' }));
    expect(screen.getByRole('listbox', { name: 'Mode' })).toBeInTheDocument();

    const insideBtn = screen.getByRole('button', { name: 'Inside native modal' });
    insideBtn.focus();

    // Escape must NOT be intercepted by DynamicIsland, SelectMenu, or PopoverMenu while native <dialog open> is shown.
    const esc = dispatchKey(insideBtn, 'Escape');
    expect(esc.defaultPrevented).toBe(false);
    expect(onIslandClose).not.toHaveBeenCalled();
    expect(onMenuOpenChange).not.toHaveBeenCalled();
    expect(screen.getByRole('listbox', { name: 'Mode' })).toBeInTheDocument();

    // Arrow keys must NOT step IslandPager while native <dialog open> is shown.
    dispatchKey(window, 'ArrowRight');
    dispatchKey(window, 'ArrowLeft');
    expect(onStep).not.toHaveBeenCalled();

    // Outside pointerDown inside the native <dialog> must NOT close DynamicIsland.
    fireEvent.pointerDown(insideBtn);
    expect(onIslandClose).not.toHaveBeenCalled();

    // Once native <dialog> closes, pager arrows and Escape layering resume normally.
    rerender(<ModalGuardHarness nativeOpen={false} />);
    dispatchKey(window, 'ArrowRight');
    expect(onStep).toHaveBeenCalledWith(1);
    dispatchKey(document, 'Escape');
    expect(screen.queryByRole('listbox', { name: 'Mode' })).toBeNull();
  });
});
