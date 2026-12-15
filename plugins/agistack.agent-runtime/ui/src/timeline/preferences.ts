import { create } from 'zustand';

export type TimelineDensity = 'compact' | 'standard' | 'detailed' | 'verbose';
export type CollapseTiming = 'on_completion' | 'on_next_input';
export type FoldedRepliesMode = 'all' | 'final';

interface Preferences {
  timelineDensity: TimelineDensity;
  collapseTiming: CollapseTiming;
  autoCollapseTurns: boolean;
  foldedReplies: FoldedRepliesMode;
}

// These existing preferences contain no session or identity data.
const storage = {
  density: 'agistack.timeline.density',
  collapseTiming: 'agistack.timeline.collapseTiming',
  autoCollapse: 'agistack.timeline.autoCollapse',
  foldedReplies: 'agistack.timeline.foldedReplies',
} as const;

function read(key: keyof typeof storage): string | null {
  try {
    return localStorage.getItem(storage[key]);
  } catch {
    return null;
  }
}

function parseDensity(raw: string | null): TimelineDensity {
  if (raw === 'compact' || raw === 'standard' || raw === 'detailed' || raw === 'verbose') {
    return raw;
  }
  return 'standard';
}

function parseCollapseTiming(raw: string | null): CollapseTiming {
  if (raw === 'on_completion' || raw === 'on_next_input') return raw;
  return 'on_completion';
}

function parseFoldedReplies(raw: string | null): FoldedRepliesMode {
  if (raw === 'all' || raw === 'final') return raw;
  return 'all';
}

export function createTimelinePreferences() {
  const usePreferences = create<Preferences>(() => ({
    timelineDensity: parseDensity(read('density')),
    collapseTiming: parseCollapseTiming(read('collapseTiming')),
    autoCollapseTurns: read('autoCollapse') !== 'false',
    foldedReplies: parseFoldedReplies(read('foldedReplies')),
  }));
  function update(key: keyof typeof storage, value: string, patch: Partial<Preferences>) {
    try {
      localStorage.setItem(storage[key], value);
    } catch {
      // Keep live preferences working in private windows.
    }
    usePreferences.setState(patch);
  }
  const actions = {
    setTimelineDensity: (timelineDensity: TimelineDensity) => update('density', timelineDensity, { timelineDensity }),
    setCollapseTiming: (collapseTiming: CollapseTiming) => update('collapseTiming', collapseTiming, { collapseTiming }),
    setAutoCollapseTurns: (autoCollapseTurns: boolean) => update('autoCollapse', String(autoCollapseTurns), { autoCollapseTurns }),
    setFoldedReplies: (foldedReplies: FoldedRepliesMode) => update('foldedReplies', foldedReplies, { foldedReplies }),
    resetDefaults() {
      actions.setTimelineDensity('standard');
      actions.setCollapseTiming('on_completion');
      actions.setAutoCollapseTurns(true);
      actions.setFoldedReplies('all');
    },
  };
  return { usePreferences, actions };
}

export const { usePreferences: useTimelinePreferences, actions: timelinePreferences } = createTimelinePreferences();
