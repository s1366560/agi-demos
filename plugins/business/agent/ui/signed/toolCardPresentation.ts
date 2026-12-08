/**
 * Declarative ToolCardView presentation models matching `agistack-core::agent::ToolCardView`
 * (ADR-0018). Pure formatting logic so live SSE/WS streams and cold replay produce identical cards.
 */

export type ToolCardView =
  | { kind: "generic"; title: string; summary?: string | null }
  | { kind: "diff"; path: string; added_lines: number; removed_lines: number; unified_diff: string }
  | { kind: "terminal"; command: string; exit_code?: number | null; output_tail: string }
  | { kind: "search"; query: string; match_count: number; highlights: string[] }
  | { kind: "mcp_app"; app_id: string; surface_id: string };

export interface ToolCardModel {
  kind: ToolCardView["kind"];
  headline: string;
  badgeText?: string;
  bodyText: string;
  tone: "neutral" | "success" | "warning" | "error";
}

export function normalizeToolCardView(raw: unknown, fallbackTitle: string): ToolCardView {
  if (raw && typeof raw === "object") {
    const record = raw as Record<string, unknown>;
    const discriminant = record.kind ?? record.card;
    switch (discriminant) {
      case "diff":
        return {
          kind: "diff",
          path: String(record.path ?? fallbackTitle),
          added_lines: Number(record.added_lines ?? 0),
          removed_lines: Number(record.removed_lines ?? 0),
          unified_diff: String(record.unified_diff ?? ""),
        };
      case "terminal":
        return {
          kind: "terminal",
          command: String(record.command ?? fallbackTitle),
          exit_code:
            typeof record.exit_code === "number" ? record.exit_code : null,
          output_tail: String(record.output_tail ?? ""),
        };
      case "search":
        return {
          kind: "search",
          query: String(record.query ?? ""),
          match_count: Number(record.match_count ?? record.hit_count ?? 0),
          highlights: Array.isArray(record.highlights)
            ? record.highlights.map(String)
            : [],
        };
      case "mcp_app":
        return {
          kind: "mcp_app",
          app_id: String(record.app_id ?? fallbackTitle),
          surface_id: String(record.surface_id ?? ""),
        };
      case "generic":
        return {
          kind: "generic",
          title: String(record.title ?? fallbackTitle),
          summary:
            record.summary == null ? null : String(record.summary),
        };
    }
  }
  return { kind: "generic", title: fallbackTitle, summary: null };
}

export function presentToolCard(
  view: ToolCardView,
  isError: boolean,
): ToolCardModel {
  if (isError) {
    return {
      kind: view.kind,
      headline: cardHeadline(view),
      badgeText: "error",
      bodyText: cardBody(view),
      tone: "error",
    };
  }
  switch (view.kind) {
    case "diff":
      return {
        kind: "diff",
        headline: view.path,
        badgeText: `+${view.added_lines} / -${view.removed_lines}`,
        bodyText: view.unified_diff,
        tone: "success",
      };
    case "terminal": {
      const exit = view.exit_code;
      return {
        kind: "terminal",
        headline: view.command,
        badgeText: exit === null || exit === undefined ? "running" : `exit ${exit}`,
        bodyText: view.output_tail,
        tone: exit && exit !== 0 ? "warning" : "neutral",
      };
    }
    case "search":
      return {
        kind: "search",
        headline: view.query,
        badgeText: `${view.match_count} matches`,
        bodyText: view.highlights.join("\n"),
        tone: "neutral",
      };
    case "mcp_app":
      return {
        kind: "mcp_app",
        headline: view.app_id,
        badgeText: view.surface_id || undefined,
        bodyText: view.surface_id,
        tone: "neutral",
      };
    case "generic":
      return {
        kind: "generic",
        headline: view.title,
        bodyText: view.summary ?? "",
        tone: "neutral",
      };
  }
}

function cardHeadline(view: ToolCardView): string {
  switch (view.kind) {
    case "generic":
      return view.title;
    case "diff":
      return view.path;
    case "terminal":
      return view.command;
    case "search":
      return view.query;
    case "mcp_app":
      return view.app_id;
  }
}

function cardBody(view: ToolCardView): string {
  switch (view.kind) {
    case "generic":
      return view.summary ?? "";
    case "diff":
      return view.unified_diff;
    case "terminal":
      return view.output_tail;
    case "search":
      return view.highlights.join("\n");
    case "mcp_app":
      return view.surface_id;
  }
}
