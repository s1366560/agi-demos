# Run-input inbox: reference transitions

This stage adds a portable reference for bounded, ordered, host-authorized
run input. It does not persist or deliver anything, add routes, or make a
legacy queue writable by plugins. The existing desktop SQLite
`desktop_run_inputs` and ReAct checkpoint remain the source of truth.

- Each inbox belongs to one exact tenant, project, account, session and run.
  The host binds that scope after authorization. Input text and references
  are data, not grants. The lane called Inject cannot create a system prompt.
- A stable request ID retries only the same original lane and exact bytes.
  Sequence numbers are assigned once. Readiness/fairness decisions across
  lanes are host policy, not accidental scheduler order. Within each lane,
  its unfinished first input remains first until applied or rejected.
- A host-owned monotonically increasing execution fence controls claiming
  and settling. A replacement owner can re-claim unfinished input. An older
  owner cannot settle an input even if it holds a previously valid receipt.
  Returning the same claim to its current owner is a retry, not another job.
- Terminal receipts count toward the bounded per-run cap; evicting them for
  queue space would allow duplication. Existing follow-up readiness after
  review and real session status are unchanged.

## Next acceptance gate (not implemented here)

Storage must enforce the same rules with CAS against the durable execution
authority across connections and process restart. Holding a claim does not
fence checkpoint writes on its own; the durable adapter must atomically
fence the result or use the existing structurally fenced checkpoint before
settlement. Recovered input must check the checkpoint's applied IDs before
publishing it again. Explicitly test losing the delivery and settlement
responses, replacing a worker while it holds a claim, and the revoked actor.
Do not switch the legacy desktop ingress or its signed plugin authorization
before those tests pass. Compose with `ReActControl`; do not replace the
existing scoped ContextV2 event contracts or map side effects to event modes.
