import '@testing-library/jest-dom/vitest';
import { StrictMode } from 'react';
import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import type {
  RightbarEntry, RightbarLayoutProps, RightbarNavigation, RightbarPresentation,
} from '@agistack/plugin-ui-sdk';
import { Rightbar } from './Workspace';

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

function setup() {
  let nav!: RightbarNavigation;
  const present = vi.fn<(snap: RightbarPresentation) => void>();
  const release = vi.fn();
  const container = () => document.body.appendChild(document.createElement('div'));
  const props = {
    storageKey: 'account', sessionId: 'A', entries,
    right: container(), bottom: container(), overlay: container(),
    bind: (value: RightbarNavigation) => { nav = value; return release; },
    present,
    renderTab: (id, props, surface) => surface
      ? <span data-testid={surface + '-' + id}>{surface}</span>
      : <input aria-label={id} data-visible={props.visible} />,
  } satisfies RightbarLayoutProps;
  const view = (items: RightbarEntry[], compact = false) => <StrictMode>
    <Rightbar props={{ ...props, entries: items, compact }} sdk={sdk} config={{}} scope="root"
      sessionId={null} outlet={() => null} inject={() => () => {}} />
  </StrictMode>;
  const ui = render(view(entries));
  act(() => nav.toggleRightbar());
  return {
    nav, present, release, ui, change: (items: RightbarEntry[]) => ui.rerender(view(items)),
    compact: (value: boolean) => ui.rerender(view(entries, value)),
    right: within(props.right), bottom: within(props.bottom), overlay: within(props.overlay),
  };
}

it('mounts contributions with their own title and guide and retains the live node while docking', () => {
  const { right, bottom, overlay, change, ui, release } = setup();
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

it('orders, hides and resets guide cards including the overflow', () => {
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
  fireEvent.click(right.getByText('Reset to defaults'));
  fireEvent.click(right.getByText('Done'));
  expect(right.getByTestId('rightbar-guide-shell')).toBeVisible();
});

it('supports keyboard navigation, close others, and reopening a recent tab', () => {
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
  fireEvent.keyDown(right.getByTestId('rightbar-tab-notes'), { key: 'T', ctrlKey: true, shiftKey: true });
  expect(right.getByLabelText(files.id)).toBeVisible();
});

it('restores a fresh instance with the same navigation and no body text', () => {
  const first = setup();
  fireEvent.click(first.right.getByTestId('rightbar-guide-notes'));
  fireEvent.change(first.right.getByLabelText(notes.id), { target: { value: 'session draft' } });
  fireEvent.click(first.right.getByTestId('rightbar-split-btn'));
  first.ui.unmount();
  const next = setup();
  act(() => next.nav.toggleRightbar());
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
