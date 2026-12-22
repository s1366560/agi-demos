import '@testing-library/jest-dom/vitest';
import { StrictMode } from 'react';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import type {
  PluginNotice, RightbarEntry, RightbarLayoutProps, RightbarNavigation, RightbarPresentation,
} from '@agistack/plugin-ui-sdk';
import { Rightbar } from './Workspace';
import { defaults, loadLayout, loadPreferences } from './storage';

const notes: RightbarEntry = {
  id: 'third.party:notes', title: 'Notes', icon: 'files', description: 'Take notes', order: 1,
  multiple: false, keep_mounted: true, locations: ['right', 'bottom', 'float'], default_location: 'right',
  hasTitle: true, hasGuide: true,
};
const files: RightbarEntry = {
  ...notes, id: 'other:files', title: 'Files', hasTitle: false, hasGuide: false,
  locations: ['right'], multiple: true, order: 2,
};
const shell: RightbarEntry = {
  ...notes, id: 'other:shell', title: 'Shell', hasTitle: false, hasGuide: false, order: 3,
  default_location: 'bottom', multiple: true,
};
const entries = [notes, files, shell];
const { sdk } = createTestUiSdk('agistack.rightbar');
const width = window.innerWidth;

afterEach(() => {
  cleanup();
  document.body.replaceChildren();
  localStorage.clear();
  window.innerWidth = width;
});

function setup(persisted?:RightbarLayoutProps['persisted'], framed=false) {
  const focusById = new Map<string,() => void>();
  const current = new Map<string,PluginNotice>();
  const publication = {publishNotice:(entry:PluginNotice)=>current.set(entry.id,entry),
    withdrawNotice:vi.fn((id:string)=>current.delete(id))};
  const scoped = {...sdk,ui:{ ...sdk.ui, ...publication }};
  let nav!: RightbarNavigation;
  const present = vi.fn<(snap: RightbarPresentation) => void>();
  const release = vi.fn();
  const onTabClosed = vi.fn();
  const usePublishedLayout = vi.fn(async () => {});
  const container = () => document.body.appendChild(document.createElement('div'));
  const props = {
    storageKey: 'account', sessionId: 'A', entries, persisted,
    right: container(), bottom: container(), overlay: container(),
    bind: (value: RightbarNavigation) => { nav = value; return release; },
    present, onTabClosed, usePublishedLayout,
    renderTab: (id, props, surface) => {
      if (surface) return <span data-testid={surface + '-' + id}>{surface}</span>;
      if (props.focus) focusById.set(props.id, props.focus);
      if (framed && id === notes.id) return <iframe data-plugin-frame="third.party" title="Notes frame" />;
      return <input aria-label={id} data-visible={props.visible} />;
    },
  } satisfies RightbarLayoutProps;
  const view = (items: RightbarEntry[], compact = false) => <StrictMode>
    <Rightbar props={{ ...props, entries: items, compact }} sdk={scoped} config={{}} scope="root"
      sessionId={null} outlet={() => null} inject={() => () => {}} />
  </StrictMode>;
  const ui = render(view(entries));
  act(() => nav.toggleRightbar());
  return {
    focusById, current, withdraw:scoped.ui.withdrawNotice, nav, present, release, ui, onTabClosed, usePublishedLayout, change: (items: RightbarEntry[]) => ui.rerender(view(items)),
    compact: (value: boolean) => ui.rerender(view(entries, value)),
    right: within(props.right), bottom: within(props.bottom), overlay: within(props.overlay),
  };
}

it('keeps an isolated tab connected while hidden, and releases parked frames on close', () => {
  const previous = Object.getOwnPropertyDescriptor(Element.prototype,'moveBefore');
  const move = vi.fn(function(this: Element, child: Node, next: Node|null) {
    expect(this.isConnected && child.isConnected).toBe(true);
    this.insertBefore(child,next);
  });
  Object.defineProperty(Element.prototype,'moveBefore',{configurable:true,value:move});
  try {
    const {right,overlay,nav,ui} = setup(undefined,true);
    let tab = '';
    act(()=>{ tab = nav.openTab({entryId:notes.id})!; });
    const frame = right.getByTitle('Notes frame');
    fireEvent.click(right.getByTestId('rightbar-add-btn'));
    expect(frame.isConnected).toBe(true);
    expect(frame.closest('[hidden][inert]')).toBeTruthy();
    expect(right.queryByTitle('Notes frame')).toBeNull();
    act(()=>nav.moveTab(tab,'float'));
    expect(overlay.getByTitle('Notes frame')).toBe(frame);
    expect(move).toHaveBeenCalled();
    act(()=>nav.moveTab(tab,'right'));
    fireEvent.click(right.getByTestId('rightbar-add-btn'));
    act(()=>nav.closeTab(tab));
    expect(frame.isConnected).toBe(false);
    expect(document.querySelector('[data-rb-parking] .rb-content')).toBeNull();
    ui.unmount();
    expect(document.querySelector('[data-rb-parking]')).toBeNull();
  } finally {
    if (previous) Object.defineProperty(Element.prototype,'moveBefore',previous);
    else Reflect.deleteProperty(Element.prototype,'moveBefore');
  }
});

it('mounts contributions with their own title and guide and retains the live node while docking', () => {
  const { right, bottom, overlay, change, ui, release } = setup();
  expect(right.getByRole('heading', { name: 'Open a tool (3 / 3)' })).toBeVisible();
  expect(right.getByTestId('guide-' + notes.id)).toBeVisible();
  fireEvent.click(right.getByTestId('rightbar-guide-notes'));
  expect(right.getByTestId('title-' + notes.id)).toBeVisible();
  const draft = right.getByLabelText(notes.id);
  fireEvent.change(draft, { target: { value: 'draft' } });
  fireEvent.click(right.getByTestId('rightbar-add-btn'));
  expect(draft).not.toBeInTheDocument();
  expect(draft).toHaveAttribute('data-visible', 'false');
  fireEvent.click(right.getByTestId('rightbar-tab-notes').querySelector('button')!);
  fireEvent.contextMenu(right.getByTestId('rightbar-tab-notes'));
  fireEvent.click(overlay.getByTestId('rightbar-move-float'));
  expect(overlay.getByLabelText(notes.id)).toBe(draft);
  fireEvent.click(overlay.getByTitle('Keep on top'));
  fireEvent.click(overlay.getByTitle('Maximize'));
  expect(overlay.getByTestId('rightbar-window')).toHaveAttribute('data-full', 'true');
  fireEvent.click(overlay.getByTestId('rightbar-dock-bottom'));
  expect(bottom.getByLabelText(notes.id)).toBe(draft);
  expect(draft).toHaveValue('draft');
  draft.focus();
  change([files]);
  expect(document.activeElement).toBe(bottom.getByRole('tab'));
  expect(screen.queryByLabelText(notes.id)).toBeNull();
  expect(bottom.getByTestId('rightbar-unavailable')).toBeVisible();
  change(entries);
  expect(bottom.getByLabelText(notes.id)).toHaveValue('');
  ui.unmount();
  expect(release).toHaveBeenCalled();
  expect(screen.queryByTestId('rightbar-bottom')).toBeNull();
});

it('honors default locations, merges on narrow screens and restores split panes', () => {
  const { right, bottom, overlay, present, nav } = setup();
  fireEvent.click(right.getByTestId('rightbar-guide-shell'));
  expect(bottom.getByLabelText(shell.id)).toBeVisible();
  fireEvent.click(right.getByTestId('rightbar-guide-notes'));
  fireEvent.click(right.getByTestId('rightbar-split-btn'));
  const second = within(right.getByTestId('rightbar-secondary-pane'));
  fireEvent.click(second.getByTestId('rightbar-guide-files'));
  expect(right.getByLabelText(files.id)).toBeVisible();
  expect(right.getByLabelText(notes.id)).toBeVisible();
  fireEvent.click(right.getByTestId('rightbar-fullscreen-btn'));
  expect(present).toHaveBeenLastCalledWith(expect.objectContaining({ fullscreen: true, bottomHeight: 0 }));
  expect(bottom.queryByLabelText(shell.id)).toBeNull();
  fireEvent.click(right.getByTestId('rightbar-fullscreen-btn'));
  window.innerWidth = 420;
  fireEvent(window, new Event('resize'));
  expect(overlay.getByLabelText(notes.id)).toBeVisible();
  expect(screen.queryByTestId('rightbar-secondary-pane')).toBeNull();
  act(() => nav.toggleRightbar());
  expect(overlay.getByLabelText(shell.id)).toBeVisible();
  window.innerWidth = 1280;
  fireEvent(window, new Event('resize'));
  act(() => nav.toggleRightbar());
  expect(right.getByTestId('rightbar-secondary-pane')).toBeVisible();
  fireEvent.click(bottom.getByTestId('rightbar-add-btn'));
  expect(bottom.queryByTestId('rightbar-guide-files')).toBeNull();
});

it('offers an explicit layout switch only after all tasks have closed', async () => {
  const { right, nav, usePublishedLayout } = setup();
  let tab: string | undefined;
  act(() => { tab = nav.openTab({entryId:notes.id, location:'float'}); });
  fireEvent.click(right.getByTestId('rightbar-settings-btn'));
  expect(right.getByTestId('rightbar-use-published')).toBeDisabled();
  expect(usePublishedLayout).not.toHaveBeenCalled();
  act(() => nav.closeTab(tab!));
  await act(async () => { fireEvent.click(right.getByTestId('rightbar-use-published')); });
  expect(usePublishedLayout).toHaveBeenCalledOnce();
});

it('orders, hides and resets guide cards including the overflow', async () => {
  const { right } = setup();
  fireEvent.click(right.getByTestId('rightbar-settings-btn'));
  const source = right.getByTestId('rightbar-preference-shell');
  fireEvent.dragStart(source, { dataTransfer: { setData: vi.fn() } });
  fireEvent.drop(right.getByTestId('rightbar-preference-files'));
  fireEvent.click(right.getByLabelText('Move up Files'));
  fireEvent.click(right.getByLabelText('Move up Files'));
  fireEvent.click(right.getByLabelText('Hide Shell'));
  fireEvent.change(right.getByLabelText('Rows'), { target: { value: '1' } });
  fireEvent.click(right.getByText('Done'));
  expect(right.getByTestId('rightbar-guide-files')).toBeVisible();
  expect(right.queryByTestId('rightbar-guide-notes')).toBeNull();
  fireEvent.click(right.getByText('More (1)'));
  expect(right.getByTestId('rightbar-guide-notes')).toBeVisible();
  expect(right.queryByTestId('rightbar-guide-shell')).toBeNull();
  fireEvent.click(right.getByTestId('rightbar-settings-btn'));
  await act(async () => { fireEvent.click(right.getByText('Reset to defaults')); });
  expect(loadPreferences('account')).toEqual(defaults);
  fireEvent.click(right.getByText('Done'));
  expect(right.getByTestId('rightbar-guide-shell')).toBeVisible();
});

it('supports keyboard navigation, close others, and reopening a recent tab', async () => {
  const { right, overlay, nav } = setup();
  act(() => {
    nav.openTab({ entryId: notes.id });
    nav.openTab({ entryId: files.id });
  });
  const tab = right.getByTestId('rightbar-tab-files');
  fireEvent.keyDown(tab.querySelector('button')!, { key: 'ArrowLeft' });
  expect(right.getByLabelText(notes.id)).toBeVisible();
  fireEvent.contextMenu(right.getByTestId('rightbar-tab-notes'));
  fireEvent.click(overlay.getByTestId('rightbar-close-others'));
  expect(right.queryByTestId('rightbar-tab-files')).toBeNull();
  await act(async () => {
    fireEvent.keyDown(right.getByTestId('rightbar-tab-notes'), { key: 'T', ctrlKey: true, shiftKey: true });
  });
  expect(loadLayout('account','A').tabs.some(tab => tab.entryId === files.id)).toBe(true);
  expect(right.getByLabelText(files.id)).toBeVisible();
});

it('restores a fresh instance with the same navigation and no body text', async () => {
  const first = setup();
  fireEvent.click(first.right.getByTestId('rightbar-guide-notes'));
  fireEvent.change(first.right.getByLabelText(notes.id), { target: { value: 'session draft' } });
  await act(async () => { fireEvent.click(first.right.getByTestId('rightbar-split-btn')); });
  first.ui.unmount();
  const next = setup();
  await act(async () => next.nav.toggleRightbar());
  expect(next.right.getByLabelText(notes.id)).toHaveValue('');
  expect(next.right.getByTestId('rightbar-secondary-pane')).toBeVisible();
});

it('handles the physical Option shortcut on macOS and leaves text inputs untouched', () => {
  const { right } = setup();
  fireEvent.click(right.getByTestId('rightbar-guide-notes'));
  const shortcut = { code: 'KeyT', key: '†', altKey: true, metaKey: true };
  fireEvent.keyDown(right.getByLabelText(notes.id), shortcut);
  expect(right.queryByTestId('rightbar-guide')).toBeNull();
  fireEvent.keyDown(right.getByTestId('rightbar-tab-notes'), shortcut);
  expect(right.getByTestId('rightbar-guide')).toBeVisible();
});

it('switches to a visible bottom tool and back when host space forces a compact layout', () => {
  window.innerWidth = 900;
  const { right, bottom, overlay, compact, present } = setup();
  expect(right.getByTestId('rightbar-guide')).toBeVisible();
  compact(true);
  fireEvent.click(overlay.getByTestId('rightbar-guide-shell'));
  expect(overlay.getByLabelText(shell.id)).toBeVisible();
  expect(overlay.getByLabelText(shell.id)).toHaveAttribute('data-visible', 'true');
  expect(screen.queryByTestId('right-sidebar-host')).toBeNull();
  expect(bottom.queryByLabelText(shell.id)).toBeNull();
  expect(present).toHaveBeenLastCalledWith(expect.objectContaining({ expanded: false, bottomHeight: 0 }));
  fireEvent.click(overlay.getByTestId('rightbar-collapse-btn'));
  expect(overlay.getByTestId('rightbar-guide')).toBeVisible();
  expect(overlay.queryByLabelText(shell.id)).toBeNull();
  compact(false);
  expect(right.getByTestId('rightbar-guide')).toBeVisible();
});

it('reveals the latest resource on compact screens even with an open floating window', () => {
  const { nav, compact, right, overlay } = setup();
  let floating!: string;
  act(() => { floating = nav.openTab({ entryId: notes.id, location: 'float' })!; });
  compact(true);
  const draft = overlay.getByLabelText(notes.id);
  expect(draft).toBeVisible();
  let preview!: string;
  act(() => { preview = nav.openResource({ entryId: files.id, contentId: 'example.ts' })!; });
  expect(overlay.getByLabelText(files.id)).toBeVisible();
  expect(overlay.queryByTestId('rightbar-window')).toBeNull();
  expect(draft).toHaveAttribute('data-visible', 'false');
  act(() => nav.focusTab(floating));
  expect(overlay.getByLabelText(notes.id)).toBe(draft);
  act(() => { nav.openTab({ entryId: shell.id }); });
  expect(overlay.getByLabelText(shell.id)).toBeVisible();
  expect(overlay.queryByTestId('rightbar-window')).toBeNull();
  act(() => nav.focusTab(preview));
  expect(overlay.getByLabelText(files.id)).toBeVisible();
  compact(false);
  expect(right.getByLabelText(files.id)).toBeVisible();
  expect(overlay.getByLabelText(notes.id)).toBe(draft);
});

it('offers help instead of empty start page controls until a provider is installed', () => {
  const { right, change } = setup();
  change([]);
  expect(right.getByText(/install or enable/i)).toBeVisible();
  expect(right.queryByTestId('rightbar-settings-btn')).toBeNull();
  expect(right.queryByTestId('rightbar-add-btn')).toBeNull();
  expect(right.queryByTestId('rightbar-split-btn')).toBeNull();
  change([files]);
  expect(right.getByTestId('rightbar-guide-files')).toBeVisible();
  expect(right.getByTestId('rightbar-settings-btn')).toBeVisible();
  expect(right.queryByTestId('rightbar-bottom-btn')).toBeNull();
  change(entries);
  expect(right.getByTestId('rightbar-bottom-btn')).toBeVisible();
});

it('keeps unavailable tools in their previous order while customizing a partial installation', () => {
  const { right, change, bottom, nav } = setup();
  fireEvent.click(right.getByTestId('rightbar-settings-btn'));
  fireEvent.click(right.getByLabelText('Move up Shell'));
  change([notes, files]);
  fireEvent.click(right.getByLabelText('Move up Files'));
  change(entries);
  fireEvent.click(right.getByText('Done'));
  const cards = right.getAllByTestId(/^rightbar-guide-/);
  expect(cards.map(node => node.dataset.testid)).toEqual([
    'rightbar-guide-files', 'rightbar-guide-shell', 'rightbar-guide-notes',
  ]);
  act(() => nav.toggleBottom());
  fireEvent.click(bottom.getByTestId('rightbar-settings-btn'));
  expect(bottom.queryByTestId('rightbar-preference-files')).toBeNull();
  expect(bottom.getByTestId('rightbar-preference-shell')).toBeVisible();
});

it('only marks visible tabs as selected and blocks creating hidden splits in compact mode', () => {
  const { nav, compact, right, overlay } = setup();
  act(() => {
    nav.openTab({ entryId: notes.id });
    nav.openTab({ entryId: files.id });
  });
  fireEvent.click(right.getByTestId('rightbar-split-btn'));
  compact(true);
  expect(overlay.getAllByRole('tab', { selected: true })).toHaveLength(1);
  fireEvent.contextMenu(overlay.getByTestId('rightbar-tab-files'));
  expect(overlay.queryByTestId('rightbar-split-tab')).toBeNull();
  fireEvent.keyDown(overlay.getByRole('menu'), { key: 'Escape' });
  fireEvent.keyDown(overlay.getByTestId('rightbar-tab-files'), { key: 's', ctrlKey: true, altKey: true });
  compact(false);
  expect(right.getByTestId('rightbar-secondary-pane')).toBeVisible();
});

it('ignores drag previews for a tool that does not support the target panel', () => {
  const { right, bottom, nav } = setup();
  act(() => {
    nav.openTab({ entryId: files.id });
    nav.toggleBottom();
  });
  const tab = right.getByTestId('rightbar-tab-files');
  const target = bottom.getByTestId('rightbar-primary-pane').parentElement!;
  fireEvent.dragStart(tab, { dataTransfer: { setData: vi.fn() } });
  fireEvent.dragOver(target);
  expect(target).not.toHaveAttribute('data-zone');
  fireEvent.dragEnd(tab);
});

it('can switch to a hidden file tab from the start page without horizontal scrolling', () => {
  const { nav, right, overlay } = setup();
  act(() => {
    nav.openTab({ entryId: files.id, title: 'a/first-long-file-name.ts' });
    nav.openTab({ entryId: files.id, title: 'b/second-long-file-name.ts' });
  });
  fireEvent.click(right.getByTestId('rightbar-add-btn'));
  fireEvent.click(right.getByTestId('rightbar-options'));
  fireEvent.click(overlay.getByTestId('rightbar-switch'));
  fireEvent.click(overlay.getByText('a/first-long-file-name.ts'));
  expect(right.getByRole('tab', { selected: true })).toHaveTextContent('a/first-long-file-name.ts');
  expect(overlay.queryByTestId('rightbar-menu')).toBeNull();
});

it('reports only a real close, not hiding, moving, temporarily losing the entry or unmounting', () => {
  const {nav, change, ui, onTabClosed} = setup();
  let first!: string;
  act(() => { first = nav.openTab({entryId: notes.id})!; });
  act(() => nav.toggleRightbar());
  act(() => nav.moveTab(first, 'float'));
  change([files]);
  change(entries);
  expect(onTabClosed).not.toHaveBeenCalled();
  act(() => nav.closeTab(first));
  expect(onTabClosed).toHaveBeenCalledExactlyOnceWith(notes.id, first);
  act(() => { nav.openTab({entryId: files.id}); });
  ui.unmount();
  expect(onTabClosed).toHaveBeenCalledTimes(1);
});

it('uses an explicit layout save after a failed desktop write and preserves the live panel', async () => {
  const saveLayout = vi.fn().mockResolvedValueOnce(false).mockResolvedValue(true);
  const {right,current,withdraw} = setup({layout:null,preferences:null,saveLayout,savePreferences:vi.fn()});
  await waitFor(()=>expect(current.size).toBe(1));
  const item = [...current.values()][0];
  expect(item.inline).toBe(false);
  expect(item.sessionId).toBe('A');
  expect(saveLayout).toHaveBeenCalledOnce();
  await act(async()=>{ await item.action?.run(); });
  expect(right.getByRole('alert')).toHaveTextContent('layout');
  expect(saveLayout).toHaveBeenCalledOnce();
  expect([...current.values()][0].inline).toBe(true);
  fireEvent.click(right.getByRole('button',{name:'Save again'}));
  await waitFor(()=>expect(current.size).toBe(0));
  expect(withdraw).toHaveBeenCalledWith(item.id,'resolved');
  expect(saveLayout).toHaveBeenCalledTimes(2);
});

it('keeps a failed layout switch actionable after leaving settings without switching again', async () => {
  const {right,current,ui,usePublishedLayout} = setup();
  usePublishedLayout.mockRejectedValueOnce(Error('sensitive diagnostic'));
  fireEvent.click(right.getByTestId('rightbar-settings-btn'));
  fireEvent.click(right.getByTestId('rightbar-use-published'));
  expect(await right.findByRole('alert')).not.toHaveTextContent('sensitive diagnostic');
  expect([...current.values()][0].inline).toBe(true);
  fireEvent.click(right.getByRole('button',{name:'Done'}));
  const hidden = [...current.values()][0];
  expect(hidden.inline).toBe(false);
  await act(async()=>{ await hidden.action?.run(); });
  expect(right.getByTestId('rightbar-settings')).toBeVisible();
  expect(usePublishedLayout).toHaveBeenCalledOnce();
  ui.unmount();
  expect(current.size).toBe(0);
});

it('lets parked tools return to their own panel without focusing a replacement after close', async () => {
  const {nav,right,focusById} = setup();
  let first!: string;
  act(() => { first = nav.openTab({entryId:notes.id})!; });
  const resume = focusById.get(first)!;
  act(() => { nav.openTab({entryId:files.id}); });
  expect(right.getByLabelText(files.id)).toHaveAttribute('data-visible','true');
  act(resume);
  expect(right.getByLabelText(notes.id)).toHaveAttribute('data-visible','true');
  await act(async () => nav.closeTab(first));
  act(resume);
  expect(loadLayout('account','A').tabs.map(tab => tab.entryId)).toEqual([files.id]);
  expect(right.getByLabelText(files.id)).toHaveAttribute('data-visible','true');
  expect(right.queryByLabelText(notes.id)).toBeNull();
});

it('keeps preference errors independent of layout saves and ignores a late failure', async () => {
  let first!: (ok:boolean) => void;
  const savePreferences = vi.fn().mockImplementationOnce(() => new Promise<boolean>(resolve => { first = resolve; }))
    .mockResolvedValueOnce(true).mockRejectedValueOnce(Error('private message')).mockResolvedValue(true);
  const {right,current,nav} = setup({layout:null,preferences:null,saveLayout:vi.fn(),savePreferences});
  fireEvent.click(right.getByTestId('rightbar-settings-btn'));
  fireEvent.click(right.getByLabelText('Hide Shell'));
  fireEvent.click(right.getByLabelText('Show Shell'));
  await act(async () => { first(false); });
  expect(current.size).toBe(0);
  fireEvent.click(right.getByLabelText('Hide Shell'));
  expect(await right.findByRole('alert')).not.toHaveTextContent('private message');
  expect([...current.values()][0].inline).toBe(true);
  await act(async () => { nav.toggleRightbar(); });
  expect([...current.values()][0].inline).toBe(false);
  expect(savePreferences).toHaveBeenCalledTimes(3);
  await act(async () => { await [...current.values()][0].action?.run(); });
  expect(savePreferences).toHaveBeenCalledTimes(3);
  fireEvent.click(right.getByLabelText('Show Shell'));
  await waitFor(()=>expect(current.size).toBe(0));
});
