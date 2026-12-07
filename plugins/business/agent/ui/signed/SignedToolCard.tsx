import type { ReactElement } from "react";

import { normalizeToolCardView, presentToolCard } from "./toolCardPresentation";
import type { ToolCardProjection } from "./sessionProjections";

export interface SignedToolCardProps {
  projection: ToolCardProjection;
}

const TONE_BORDER: Record<"neutral" | "success" | "warning" | "error", string> = {
  neutral: "border-slate-200 dark:border-slate-700",
  success: "border-emerald-300 dark:border-emerald-700",
  warning: "border-amber-300 dark:border-amber-700",
  error: "border-rose-300 dark:border-rose-700",
};

/**
 * Pure declarative tool-card renderer bound directly to `ToolCardProjection` /
 * `ToolCardView`. Live streaming and historical replay use this single view.
 */
export function SignedToolCard({ projection }: SignedToolCardProps): ReactElement {
  const view = normalizeToolCardView(projection.view, projection.name);
  const model = presentToolCard(view, projection.is_error);
  const dispatches = projection.ptc_dispatches ?? [];

  return (
    <div
      data-tool-card-kind={model.kind}
      data-tool-status={projection.status}
      className={`rounded-md border px-3 py-2 text-xs ${TONE_BORDER[model.tone]}`}
    >
      <div className="flex items-center justify-between gap-2 font-medium">
        <span className="truncate">{model.headline}</span>
        {model.badgeText ? (
          <span className="shrink-0 rounded bg-slate-100 px-1.5 py-0.5 text-[11px] dark:bg-slate-800">
            {model.badgeText}
          </span>
        ) : null}
      </div>
      {model.bodyText ? (
        <pre className="mt-1.5 max-h-40 overflow-auto whitespace-pre-wrap text-[11px] opacity-85">
          {model.bodyText}
        </pre>
      ) : null}
      {dispatches.length > 0 ? (
        <div className="mt-2 border-t border-slate-200 pt-1.5 text-[11px] dark:border-slate-700">
          {dispatches.map((sub) => (
            <div key={sub.sub_call_id} className="flex items-center justify-between gap-2">
              <span className="font-mono">{sub.name}</span>
              <span className={sub.is_error ? "text-rose-500" : "opacity-75"}>
                {sub.preview}
              </span>
            </div>
          ))}
        </div>
      ) : null}
    </div>
  );
}
