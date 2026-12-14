import type React from 'react';
import { Activity, Box, Braces, Brain, CalendarClock, FileDiff, FileText, GitBranch, MessageSquare, Plug, Terminal } from 'lucide-react';

const ICON_MAP: Record<string, React.ComponentType<{ size?: number }>> = {
  'message-square': MessageSquare,
  'file-diff': FileDiff,
  terminal: Terminal,
  'git-branch': GitBranch,
  brain: Brain,
  'calendar-clock': CalendarClock,
  plug: Plug,
  activity: Activity,
  braces: Braces,
  'file-text': FileText,
};

export function ViewIcon({ name }: { name: string }): React.JSX.Element {
  const Icon = ICON_MAP[name] ?? Box;
  return <Icon size={15} />;
}
