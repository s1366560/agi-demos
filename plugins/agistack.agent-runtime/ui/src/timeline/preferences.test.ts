import { afterEach, expect, it } from 'vitest';
import { createTimelinePreferences } from './preferences';

afterEach(() => localStorage.clear());

it('persists timeline choices across remounts using the original preference keys', () => {
  const { actions, usePreferences } = createTimelinePreferences();
  actions.setTimelineDensity('detailed');
  actions.setAutoCollapseTurns(false);
  actions.setCollapseTiming('on_next_input');
  expect(usePreferences.getState().timelineDensity).toBe('detailed');
  expect(usePreferences.getState().autoCollapseTurns).toBe(false);
  expect(usePreferences.getState().collapseTiming).toBe('on_next_input');
  actions.setFoldedReplies('final');
  expect(localStorage.getItem('agistack.timeline.foldedReplies')).toBe('final');
  expect(createTimelinePreferences().usePreferences.getState()).toEqual(usePreferences.getState());
  actions.resetDefaults();
  expect(createTimelinePreferences().usePreferences.getState()).toMatchObject({
    timelineDensity: 'standard', autoCollapseTurns: true, collapseTiming: 'on_completion', foldedReplies: 'all',
  });
});
