/**
 * Cross-language Zero-Key E2E Snapshot Gate (P3-3).
 *
 * Reads the canonical Rust golden `SessionProjectionsSnapshot` files emitted by
 * `agi-stack/crates/core/tests/recorded_session_snapshots.rs`, feeds them into
 * TypeScript `SessionProjectionState` (`applySessionSnapshot`), renders every
 * `ToolCardProjection` through the real React `<SignedToolCard>` component via
 * `renderToStaticMarkup`, and verifies deterministic golden HTML parity as well
 * as typed RPC client dispatch (`createTypedAgentRpc`).
 */

import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const signedDir = fileURLToPath(new URL("..", import.meta.url));
const repoRoot = fileURLToPath(new URL("../../../../../../", import.meta.url));
const rustSnapshotsDir = join(repoRoot, "agi-stack/crates/core/tests/snapshots");
const uiGoldenPath = join(signedDir, "tests/snapshots/signed_tool_cards.golden.json");

const require = createRequire(join(signedDir, "package.json"));
const esbuild = require("esbuild");

const outFile = "/tmp/signed_snapshot_gate_bundle.cjs";
await esbuild.build({
  stdin: {
    contents: `
      import React from "react";
      import { renderToStaticMarkup } from "react-dom/server";
      import { SignedToolCard } from ${JSON.stringify(join(signedDir, "SignedToolCard.tsx"))};
      export * from ${JSON.stringify(join(signedDir, "sessionProjections.ts"))};
      export * from ${JSON.stringify(join(signedDir, "generatedAgentRpc.ts"))};
      export function renderSignedToolCardHtml(projection) {
        return renderToStaticMarkup(React.createElement(SignedToolCard, { projection }));
      }
    `,
    resolveDir: signedDir,
    loader: "tsx",
  },
  bundle: true,
  jsx: "automatic",
  format: "cjs",
  platform: "node",
  outfile: outFile,
});

const mod = require(outFile);

const RUST_SCENARIOS = [
  "multi_tool_spill_and_cards",
  "compaction_overflow_recovery",
  "subagent_fork_and_write_scope_warning",
];

test("Rust golden SessionProjectionsSnapshots round-trip through TS state and React <SignedToolCard> DOM snapshot", async () => {
  const renderedSummary = {};

  for (const name of RUST_SCENARIOS) {
    const raw = await readFile(join(rustSnapshotsDir, `${name}.golden.json`), "utf8");
    const rustGolden = JSON.parse(raw);
    assert.equal(rustGolden.cold_reload_matches, true, `${name} must match cold reload`);

    const state = mod.applySessionSnapshot(
      mod.INITIAL_SIGNED_PROJECTION_STATE,
      rustGolden.projection,
    );
    assert.equal(state.snapshot?.session_id, rustGolden.projection.session_id);

    const cardHtml = (state.snapshot?.tool_cards ?? []).map((card) => ({
      call_id: card.call_id,
      name: card.name,
      html: mod.renderSignedToolCardHtml(card),
    }));

    renderedSummary[name] = {
      session_id: state.snapshot?.session_id,
      current_turn: state.snapshot?.current_turn,
      write_scope_warning_count: (state.snapshot?.write_scope_warnings ?? []).length,
      subagent_count: (state.snapshot?.subagent_catalog ?? []).length,
      team_task_count: (state.snapshot?.team_tasks ?? []).length,
      cards: cardHtml,
    };
  }

  // Verify Scenario 1 renders Terminal, Search, and Diff SignedToolCard kinds.
  const s1Html = renderedSummary.multi_tool_spill_and_cards.cards.map((c) => c.html).join("\n");
  assert.match(s1Html, /data-tool-card-kind="terminal"/);
  assert.match(s1Html, /data-tool-card-kind="search"/);
  assert.match(s1Html, /data-tool-card-kind="diff"/);
  assert.equal(renderedSummary.subagent_fork_and_write_scope_warning.write_scope_warning_count, 1);

  const actualJson = `${JSON.stringify(renderedSummary, null, 2)}\n`;
  if (process.env.UPDATE_SNAPSHOTS === "1") {
    await mkdir(join(signedDir, "tests/snapshots"), { recursive: true });
    await writeFile(uiGoldenPath, actualJson, "utf8");
    return;
  }

  const expectedJson = await readFile(uiGoldenPath, "utf8");
  assert.equal(actualJson, expectedJson, `Signed UI DOM snapshot drift in ${uiGoldenPath}`);
});

test("generated createTypedAgentRpc dispatches declared commands with typed payloads", async () => {
  const calls = [];
  const fakeSdk = {
    async invoke(command, payload, options) {
      calls.push({ command, payload, options });
      return { ok: true, command };
    },
  };
  const rpc = mod.createTypedAgentRpc(fakeSdk);
  const res = await rpc.chatInteractions({ conversation_id: "conv-1", limit: 200 });
  assert.deepEqual(res, { ok: true, command: "chat-interactions" });
  await rpc.chatTurn({ conversation_id: "conv-1", prompt: "hello" });
  await rpc.eventReplay({ conversation_id: "conv-1", limit: 50 });

  assert.deepEqual(
    calls.map((c) => c.command),
    ["chat-interactions", "chat-turn", "event-replay"],
  );
  assert.equal(mod.AGENT_RPC_COMMANDS.chatInteractions, "chat-interactions");
});
