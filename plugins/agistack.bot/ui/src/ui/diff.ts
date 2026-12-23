export const MAX_DIFF_LINES = 2000;
const MAX_LCS_CELLS = 2_000_000;

export type DiffLineKind = 'context' | 'add' | 'del';

export interface DiffLine {
  kind: DiffLineKind;
  text: string;
  oldLine?: number;
  newLine?: number;
}

export interface DiffHunk {
  kind: 'changes' | 'collapsed';
  oldStart: number;
  oldCount: number;
  newStart: number;
  newCount: number;
  lines: DiffLine[];
  hiddenCount?: number;
  truncated?: boolean;
}

export interface SplitDiffRow {
  left: DiffLine | null;
  right: DiffLine | null;
}

export interface DiffStats {
  additions: number;
  deletions: number;
  truncated: boolean;
}

export function splitDiffLines(text: string): string[] {
  if (text === '') return [];
  return text.replace(/\r\n/g, '\n').split('\n');
}

function lcsDiffMiddle(
  a: readonly string[],
  b: readonly string[],
  oldBase: number,
  newBase: number,
): DiffLine[] {
  const m = a.length;
  const n = b.length;
  if (m === 0 && n === 0) return [];
  if (m === 0) {
    return b.map((text, j) => ({ kind: 'add', text, newLine: newBase + j }));
  }
  if (n === 0) {
    return a.map((text, i) => ({ kind: 'del', text, oldLine: oldBase + i }));
  }
  if (m * n > MAX_LCS_CELLS) {
    const out: DiffLine[] = [];
    for (let i = 0; i < m; i += 1) {
      out.push({ kind: 'del', text: a[i], oldLine: oldBase + i });
    }
    for (let j = 0; j < n; j += 1) {
      out.push({ kind: 'add', text: b[j], newLine: newBase + j });
    }
    return out;
  }

  const stride = n + 1;
  const dp = new Int32Array((m + 1) * stride);
  for (let i = m - 1; i >= 0; i -= 1) {
    const rowOffset = i * stride;
    const nextRowOffset = (i + 1) * stride;
    const ai = a[i];
    for (let j = n - 1; j >= 0; j -= 1) {
      if (ai === b[j]) {
        dp[rowOffset + j] = dp[nextRowOffset + j + 1] + 1;
      } else {
        const down = dp[nextRowOffset + j];
        const right = dp[rowOffset + j + 1];
        dp[rowOffset + j] = down >= right ? down : right;
      }
    }
  }

  const out: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < m && j < n) {
    if (a[i] === b[j]) {
      out.push({ kind: 'context', text: a[i], oldLine: oldBase + i, newLine: newBase + j });
      i += 1;
      j += 1;
    } else if (dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)]) {
      out.push({ kind: 'del', text: a[i], oldLine: oldBase + i });
      i += 1;
    } else {
      out.push({ kind: 'add', text: b[j], newLine: newBase + j });
      j += 1;
    }
  }
  while (i < m) {
    out.push({ kind: 'del', text: a[i], oldLine: oldBase + i });
    i += 1;
  }
  while (j < n) {
    out.push({ kind: 'add', text: b[j], newLine: newBase + j });
    j += 1;
  }
  return out;
}

function buildHunk(kind: 'changes' | 'collapsed', lines: DiffLine[]): DiffHunk {
  let oldStart = 0;
  let oldCount = 0;
  let newStart = 0;
  let newCount = 0;
  for (const line of lines) {
    if (line.oldLine != null) {
      if (oldStart === 0) oldStart = line.oldLine;
      oldCount += 1;
    }
    if (line.newLine != null) {
      if (newStart === 0) newStart = line.newLine;
      newCount += 1;
    }
  }
  return kind === 'collapsed'
    ? { kind, oldStart, oldCount, newStart, newCount, lines, hiddenCount: lines.length }
    : { kind, oldStart, oldCount, newStart, newCount, lines };
}

/**
 * Computes bounded line-level LCS diff hunks with collapsible unchanged context runs.
 * Falls back cleanly to a whole-file replacement summary for files > 2,000 lines.
 */
export function computeLineDiff(before: string, after: string, contextLines = 3): DiffHunk[] {
  const oldLines = splitDiffLines(before);
  const newLines = splitDiffLines(after);
  if (oldLines.length === 0 && newLines.length === 0) return [];

  if (oldLines.length > MAX_DIFF_LINES || newLines.length > MAX_DIFF_LINES) {
    return [
      {
        kind: 'changes',
        oldStart: oldLines.length > 0 ? 1 : 0,
        oldCount: oldLines.length,
        newStart: newLines.length > 0 ? 1 : 0,
        newCount: newLines.length,
        lines: [],
        truncated: true,
      },
    ];
  }

  let prefix = 0;
  const minLen = Math.min(oldLines.length, newLines.length);
  while (prefix < minLen && oldLines[prefix] === newLines[prefix]) {
    prefix += 1;
  }

  let suffix = 0;
  while (
    suffix < oldLines.length - prefix &&
    suffix < newLines.length - prefix &&
    oldLines[oldLines.length - 1 - suffix] === newLines[newLines.length - 1 - suffix]
  ) {
    suffix += 1;
  }

  const allLines: DiffLine[] = [];
  for (let i = 0; i < prefix; i += 1) {
    allLines.push({ kind: 'context', text: oldLines[i], oldLine: i + 1, newLine: i + 1 });
  }

  const aMid = oldLines.slice(prefix, oldLines.length - suffix);
  const bMid = newLines.slice(prefix, newLines.length - suffix);
  const midDiff = lcsDiffMiddle(aMid, bMid, prefix + 1, prefix + 1);
  for (const item of midDiff) allLines.push(item);

  const oldTailStart = oldLines.length - suffix;
  const newTailStart = newLines.length - suffix;
  for (let k = 0; k < suffix; k += 1) {
    allLines.push({
      kind: 'context',
      text: oldLines[oldTailStart + k],
      oldLine: oldTailStart + k + 1,
      newLine: newTailStart + k + 1,
    });
  }

  const ctx = Math.max(0, Math.floor(contextLines));
  const keep = new Uint8Array(allLines.length);
  let hasChange = false;
  for (let i = 0; i < allLines.length; i += 1) {
    if (allLines[i].kind !== 'context') {
      hasChange = true;
      const from = Math.max(0, i - ctx);
      const to = Math.min(allLines.length - 1, i + ctx);
      for (let k = from; k <= to; k += 1) keep[k] = 1;
    }
  }

  if (!hasChange) {
    const collapseAll = allLines.length > Math.max(ctx * 2, 6);
    return [buildHunk(collapseAll ? 'collapsed' : 'changes', allLines)];
  }

  const hunks: DiffHunk[] = [];
  let runStart = 0;
  while (runStart < allLines.length) {
    const flag = keep[runStart];
    let runEnd = runStart + 1;
    while (runEnd < allLines.length && keep[runEnd] === flag) {
      runEnd += 1;
    }
    const slice = allLines.slice(runStart, runEnd);
    hunks.push(buildHunk(flag === 1 ? 'changes' : 'collapsed', slice));
    runStart = runEnd;
  }
  return hunks;
}

export function toSplitRows(lines: readonly DiffLine[]): SplitDiffRow[] {
  const rows: SplitDiffRow[] = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (line.kind === 'context') {
      rows.push({ left: line, right: line });
      i += 1;
      continue;
    }
    const dels: DiffLine[] = [];
    const adds: DiffLine[] = [];
    while (i < lines.length && lines[i].kind === 'del') {
      dels.push(lines[i]);
      i += 1;
    }
    while (i < lines.length && lines[i].kind === 'add') {
      adds.push(lines[i]);
      i += 1;
    }
    const count = Math.max(dels.length, adds.length);
    for (let k = 0; k < count; k += 1) {
      rows.push({ left: dels[k] ?? null, right: adds[k] ?? null });
    }
  }
  return rows;
}

export function summarizeDiff(hunks: readonly DiffHunk[]): DiffStats {
  let additions = 0;
  let deletions = 0;
  let truncated = false;
  for (const hunk of hunks) {
    if (hunk.truncated) {
      truncated = true;
      additions += hunk.newCount;
      deletions += hunk.oldCount;
      continue;
    }
    for (const line of hunk.lines) {
      if (line.kind === 'add') additions += 1;
      else if (line.kind === 'del') deletions += 1;
    }
  }
  return { additions, deletions, truncated };
}

/**
 * Extracts synthetic before/after text from a standard unified diff (`@@` hunks)
 * so local `patch` tool requests preview cleanly inside `DeepViewDiff`.
 */
export function parseUnifiedDiffToBeforeAfter(
  unifiedDiff: string,
): { before: string; after: string } | null {
  const rawLines = splitDiffLines(unifiedDiff);
  const before: string[] = [];
  const after: string[] = [];
  let inHunk = false;
  let sawHunk = false;

  for (const raw of rawLines) {
    if (raw.startsWith('@@')) {
      inHunk = true;
      sawHunk = true;
      continue;
    }
    if (!inHunk) {
      if (raw.startsWith('---') || raw.startsWith('+++')) continue;
      continue;
    }
    if (raw.startsWith('\\ No newline')) continue;
    if (raw.startsWith('-')) {
      before.push(raw.slice(1));
    } else if (raw.startsWith('+')) {
      after.push(raw.slice(1));
    } else if (raw.startsWith(' ')) {
      const text = raw.slice(1);
      before.push(text);
      after.push(text);
    } else if (raw === '') {
      // Trailing newline after the final hunk line.
      continue;
    } else {
      before.push(raw);
      after.push(raw);
    }
  }

  if (!sawHunk) return null;
  return { before: before.join('\n'), after: after.join('\n') };
}
