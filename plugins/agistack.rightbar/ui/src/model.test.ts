import { beforeEach, describe, expect, it } from 'vitest';
import type { RightbarEntry } from '@agistack/plugin-ui-sdk';
import { dropEdge, splitLimits } from './layout';
import { DockModel } from './model';
import { loadPreferences, savePreferences, storeLayout } from './storage';

const panels: RightbarEntry[] = ['editor', 'review', 'shell'].map((name, index) => ({
  id: 'test.tools:' + name, title: name, description: '', icon: 'files', order: index,
  locations: ['right', 'bottom', 'float'], default_location: 'right',
  keep_mounted: true, multiple: name !== 'review', hasGuide: false, hasTitle: false,
}));
const editor = { entryId: panels[0].id, contentId: 'hello' };
const review = { entryId: panels[1].id };
const model = (scope = 'alice', session = 's') => new DockModel(scope, session, panels);

beforeEach(() => localStorage.clear());

describe('workspace panels', () => {
  it('reserves room for both panes as the host shrinks', () => {
    expect(splitLimits(560, false).min).toBeGreaterThan(0.45);
    expect(splitLimits(560, false).max).toBeLessThan(0.55);
    expect(splitLimits(111, true)).toEqual({ min: 0.5, max: 0.5 });
    expect(splitLimits(1200, false)).toEqual({ min: 0.25, max: 0.75 });
  });

  it('reopens a resource at a supported location after a provider upgrade', () => {
    const dock = model();
    const id = dock.openTab({ ...editor, location: 'bottom' })!;
    dock.entries = [{ ...panels[0], locations: ['right'] }];
    expect(dock.openTab(editor)).toBe(id);
    expect(dock.snapshot().tabs[0].location).toBe('right');
    expect(dock.snapshot().bottom.active).toBe('guide:bottom');
    expect(dock.snapshot().right.active).toBe(id);
  });

  it('opens the guide first, deduplicates resources across panels and respects instance policies', () => {
    const dock = model();
    dock.toggleRightbar();
    expect(dock.snapshot().right).toMatchObject({ open: true, active: 'guide:right' });
    expect(dock.openTab({ entryId: 'unknown' })).toBeUndefined();
    const id = dock.openResource(editor)!;
    dock.moveTab(id, 'bottom');
    expect(dock.openResource({ ...editor, params: { line: 12 } })).toBe(id);
    expect(dock.snapshot().tabs[0]).toMatchObject({ location: 'bottom', params: { line: 12 } });
    expect(dock.openTab(review)).toBe(dock.openTab(review));
    const shell = { entryId: panels[2].id };
    expect(dock.openTab(shell)).not.toBe(dock.openTab(shell));
  });

  it('keeps split panes distinct across focus, reorder, relocation and closing', () => {
    const dock = model();
    const a = dock.openTab(editor)!;
    const b = dock.openTab(review)!;
    dock.split('right');
    expect(dock.snapshot().right).toMatchObject({ active: b, side: a });
    dock.focusTab(a);
    expect(dock.snapshot().right).toMatchObject({ active: a, side: b });
    dock.moveTab(b, 'right', a);
    expect(dock.snapshot().tabs.map(t => t.id)).toEqual([b, a]);
    dock.moveTab(b, 'float');
    expect(dock.snapshot().right).toMatchObject({ active: a, side: null });
    dock.closeTab(a);
    expect(dock.snapshot().right.active).toBe('guide:right');
    dock.reopen();
    expect(dock.snapshot().tabs).toHaveLength(2);
  });

  it('places a tab at four edges and never places a sole tab twice', () => {
    const dock = model();
    const a = dock.openTab(editor)!;
    const b = dock.openTab(review)!;
    dock.drop(a, 'right', 'left');
    expect(dock.snapshot().right).toMatchObject({ active: a, side: b, axis: 'columns' });
    dock.drop(a, 'right', 'bottom');
    expect(dock.snapshot().right).toMatchObject({ active: b, side: a, axis: 'rows' });
    dock.drop(a, 'right', 'right');
    expect(dock.snapshot().right).toMatchObject({ active: b, side: a, axis: 'columns' });
    dock.drop(b, 'bottom', 'top');
    expect(dock.snapshot().bottom).toMatchObject({ active: b, side: 'guide:bottom', axis: 'rows' });
    dock.drop(a, 'right', 'bottom');
    expect(dock.snapshot().right).toMatchObject({ active: 'guide:right', side: a });
    expect(dropEdge(0.95, 0.5, false)).toBe('center');
    expect(dropEdge(0.95, 0.5, true)).toBe('right');
    expect(dropEdge(0.9, 0.05, true)).toBe('top');
  });

  it('keeps resource identity local to a provider and focuses collisions on late binding', () => {
    const dock = model();
    const id = dock.openTab(editor)!;
    const other = dock.openTab({ ...editor, entryId: panels[2].id })!;
    const late = dock.openTab({ entryId: editor.entryId })!;
    dock.patch(late, { contentId: editor.contentId });
    expect(dock.snapshot().right.active).toBe(id);
    expect(dock.snapshot().tabs.map(item => item.id)).toEqual([id, other]);
    dock.patch(id, { contentId: 'guide' });
    dock.openFromGuide(panels[0], 'right');
    expect(dock.snapshot().right.active).toBe(id);
  });

  it('rejects unsupported placements and preserves dormant tabs for the original owner', () => {
    const dock = model();
    dock.entries = [{ ...panels[0], locations: ['right'] }];
    const id = dock.openTab(editor)!;
    dock.moveTab(id, 'float');
    expect(dock.snapshot().tabs[0].location).toBe('right');
    dock.entries = [];
    expect(dock.openTab(editor)).toBeUndefined();
    expect(dock.snapshot().tabs[0].id).toBe(id);
    dock.entries = panels;
    expect(dock.openTab(editor)).toBe(id);
  });

  it('imports only old geometry and persists safe navigation within one identity and session', () => {
    localStorage.setItem('agistack.layout.rightWidth', '538');
    localStorage.setItem('agistack.rightbar.v1.s', JSON.stringify({
      expanded: true, tabs: [{ id: 'legacy', kind: 'files', params: { path: 'unowned' } }],
    }));
    const dock = model();
    expect(dock.snapshot()).toMatchObject({ width: 538, tabs: [] });
    const id = dock.openTab({ ...editor, params: { path: 'main.ts', command: 'secret' }, title: 'secret' })!;
    dock.moveTab(id, 'float');
    storeLayout('alice', 's', dock.snapshot());
    expect(JSON.stringify(localStorage)).not.toContain('secret');
    const stored = model().snapshot().tabs;
    expect(stored).toHaveLength(1);
    expect(stored[0]).toMatchObject({ id, location: 'float', params: { path: 'main.ts' } });
    expect(model('bob').snapshot().tabs).toHaveLength(0);
    expect(model('alice', 'different').snapshot().tabs).toHaveLength(0);
  });

  it('recovers from invalid persisted values and isolates guide preferences', () => {
    savePreferences('alice', { hidden: [review.entryId], order: [review.entryId], rows: 2 });
    expect(loadPreferences('alice').rows).toBe(2);
    expect(loadPreferences('bob').rows).toBe(6);
    storeLayout('alice', 's', model().snapshot());
    for (const key of Object.keys(localStorage)) localStorage.setItem(key, '{');
    expect(model().snapshot().tabs).toEqual([]);
    expect(loadPreferences('alice').rows).toBe(6);
  });
});
