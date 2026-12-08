import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const signedDir = fileURLToPath(new URL("..", import.meta.url));
const require = createRequire(join(signedDir, "package.json"));
const esbuild = require("esbuild");

const outFile = "/tmp/signed_projections_and_cards_bundle.mjs";
await esbuild.build({
  stdin: {
    contents: `
      export * from ${JSON.stringify(join(signedDir, "toolCardPresentation.ts"))};
      export * from ${JSON.stringify(join(signedDir, "sessionProjections.ts"))};
    `,
    resolveDir: signedDir,
    loader: "ts",
  },
  bundle: true,
  format: "esm",
  platform: "node",
  outfile: outFile,
});

const mod = await import(outFile);

test("declarative ToolCardView normalization & presentation renders diff/terminal/search/generic consistently", () => {
  const diffView = mod.normalizeToolCardView(
    { kind: "diff", path: "src/session.rs", added_lines: 12, removed_lines: 3, unified_diff: "@@ -1 +1 @@" },
    "edit",
  );
  const diffCard = mod.presentToolCard(diffView, false);
  assert.equal(diffCard.kind, "diff");
  assert.equal(diffCard.headline, "src/session.rs");
  assert.equal(diffCard.badgeText, "+12 / -3");
  assert.equal(diffCard.tone, "success");

  const termView = mod.normalizeToolCardView(
    { kind: "terminal", command: "cargo test", exit_code: 101, output_tail: "failed" },
    "bash",
  );
  const termCard = mod.presentToolCard(termView, false);
  assert.equal(termCard.badgeText, "exit 101");
  assert.equal(termCard.tone, "warning");

  const fallback = mod.normalizeToolCardView(null, "custom_tool");
  assert.equal(fallback.kind, "generic");
  assert.equal(mod.presentToolCard(fallback, true).tone, "error");

  // Rust agistack-core ToolCardView wire format (`card` tag + `hit_count`).
  const rustSearch = mod.normalizeToolCardView(
    { card: "search", title: "spill_grep", query: "sidecar_v2_gate", hit_count: 2 },
    "spill_grep",
  );
  assert.equal(rustSearch.kind, "search");
  assert.equal(rustSearch.match_count, 2);
  assert.equal(mod.presentToolCard(rustSearch, false).badgeText, "2 matches");

  const rustTerm = mod.normalizeToolCardView(
    { card: "terminal", title: "bash", command: "cargo test", exit_code: 0 },
    "bash",
  );
  assert.equal(rustTerm.kind, "terminal");
  assert.equal(mod.presentToolCard(rustTerm, false).badgeText, "exit 0");
});

test("SessionProjectionState consumes snapshots and transient AssistantStreamFrame deltas deterministically", () => {
  let state = mod.INITIAL_SIGNED_PROJECTION_STATE;
  state = mod.applyAssistantStreamFrame(state, { frame: "start", turn: 1, step: 1 });
  state = mod.applyAssistantStreamFrame(state, {
    frame: "chunk",
    turn: 1,
    step: 1,
    delta: { kind: "thinking_delta", text: "plan " },
  });
  state = mod.applyAssistantStreamFrame(state, {
    frame: "chunk",
    turn: 1,
    step: 1,
    delta: { kind: "text_delta", text: "hello " },
  });
  state = mod.applyAssistantStreamFrame(state, {
    frame: "chunk",
    turn: 1,
    step: 1,
    delta: { kind: "text_delta", text: "world" },
  });
  state = mod.applyAssistantStreamFrame(state, {
    frame: "end",
    turn: 1,
    step: 1,
    interrupted: false,
  });
  assert.equal(state.streaming, false);
  assert.equal(state.draftThinking, "plan ");
  assert.equal(state.draftText, "hello world");

  // Incremental live tool card upsert (running -> succeeded) without polling.
  state = mod.upsertLiveToolCard(state, "s1", {
    call_id: "c-live",
    name: "bash",
    turn: 1,
    step: 1,
    status: "running",
    is_error: false,
    view: { card: "terminal", title: "bash", command: "cargo check" },
  });
  assert.equal(state.snapshot.tool_cards.length, 1);
  assert.equal(state.snapshot.tool_cards[0].status, "running");
  state = mod.upsertLiveToolCard(state, "s1", {
    call_id: "c-live",
    name: "bash",
    turn: 1,
    step: 1,
    status: "succeeded",
    is_error: false,
    view: { card: "terminal", title: "bash", command: "cargo check", exit_code: 0 },
  });
  assert.equal(state.snapshot.tool_cards.length, 1);
  assert.equal(state.snapshot.tool_cards[0].status, "succeeded");
  assert.equal(state.snapshot.tool_cards[0].view.exit_code, 0);

  state = mod.applySessionSnapshot(state, {
    session_id: "s1",
    event_count: 8,
    active_surface_count: 4,
    current_turn: 1,
    total_usage: { prompt_tokens: 10, completion_tokens: 5, cached_tokens: 1 },
    team_tasks: [],
    subagent_catalog: [],
    tool_cards: [
      {
        call_id: "c1",
        name: "search",
        turn: 1,
        step: 1,
        status: "succeeded",
        is_error: false,
        view: { kind: "search", query: "SessionSurface", match_count: 3, highlights: ["session.rs:15"] },
        ptc_dispatches: [{ sub_call_id: "c1-1", name: "read", is_error: false, preview: "ok" }],
      },
    ],
    pending_inbox_next_turn: 0,
    pending_inbox_next_step: 0,
    interrupted_compaction: null,
  });
  assert.equal(state.snapshot.tool_cards[0].view.kind, "search");
  assert.equal(state.snapshot.tool_cards[0].ptc_dispatches.length, 1);
});
