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

## Opt-in PostgreSQL reference adapter

`PgAgentInbox` explicitly binds a host-authorized run. Its table is only an
opt-in installation artifact; the default hosts do not provision it, write
it, or consume it. The row key is the exact five-part scope. Mutations lock
that row, apply the same portable transition model, and persist a bounded
versioned snapshot in the transaction. Bytes preserve all accepted input,
including embedded NUL; decoding rejects unknown versions, invalid ordering,
duplicate IDs and inconsistent claims rather than reinitializing the inbox.

The trusted host authorizes successor allocation before the adapter's
expected-epoch compare-and-set. Exactly one successor can obtain each
generation. A reconnect with an unfinished current claim can recover that
same claim, while settlement through a superseded generation fails closed.
A persisted disposition can be read without returning input bytes if a
settlement acknowledgment was lost. The storage adapter does **not** make
execution/checkpoint writes fenced, nor implement the ownership and response
recovery protocol for a lost successor-allocation receipt. A runtime cutover
must still pass those gates and retain the existing Agent permissions.

## Atomic steering checkpoint slice

For an explicitly initialized inbox, applying a Steer claim becomes one
transaction under the same run row lock used by owner replacement. The adapter
checks the current execution fence, exact claim, checkpoint revision and
round, then commits the human transcript, applied ID, revision and settlement
together. An ordinary inbox settlement cannot bypass that transaction for
a checkpoint-backed steering application. An unchanged request can recover its
receipt; a replacement owner reads the committed checkpoint and does not
claim an already settled input. Checkpoint scope, applied IDs and receipts
are validated before they are used. FollowUp and Inject are not promoted to
steering or given any new capability.

The fixture orders the commits in both directions without timing races, and
uses a database trigger to reject the inbox write after checkpoint update; a
failed transaction cannot leave half of the result visible. This is a
steering-only, opt-in adapter. It neither controls the existing ReAct loop nor
authorizes other checkpoint writes or model/tool side effects, and it does
not provision or migrate a live database.

## Recoverable execution allocation

A trusted host can use `take_execution_with_receipt` with its stable admitted
request ID, verified worker ID and expected predecessor. A new request
atomically advances the inbox fence and persists a receipt. The original
request recovers precisely that allocation while it is still current, even
if the original connection disappeared. If the fence was replaced, the
historical receipt returns `Superseded` without a writable token. Changing
the worker or predecessor never recovers nor changes the allocation.

The receipts are scoped to one run and bounded without silent eviction.
Receipt-write failure rolls back the fence update. A current receipt is not
authorization; the host must verify the existing identity/permissions and all
subsequent operations still check the fence. No runtime is switched to this
API in this stage.

## Fenced ReAct checkpoint port (alternate opt-in)

`open_fenced_checkpoint` adapts the existing ReAct `CheckpointStore` port
for one admitted run and current epoch. Both read and write check that fence
while the inbox row is locked. Independent handles also compare the observed
checkpoint revision; they cannot silently replace a checkpoint written by a
different handle. A lost save response requires reopening under verified
current authority, then reading the durable checkpoint before continuing.
The port does not permit deletion.

This is an alternative to the steering-only checkpoint projection, not a
way to mix two sources of truth in one run. The real PostgreSQL fixture
drives the unchanged ReAct engine with a deterministic in-memory model and
no callable tools: one owner pauses, a successor resumes, and in a separate
run a late simulated model result from the previous owner cannot replace
the successor's checkpoint. It does not fence external tool effects or
cancel the model itself. Neither host selects this adapter by default.

## Durable steering on the opt-in ReAct driver

The same bound checkpoint handle may also supply the existing `ReActControl`
port. It claims only the Steer lane. Adding a steering ID to an engine
checkpoint is legal only if that execution already claimed the first pending
steering input and the new checkpoint is precisely the existing Human
transcript projection for that input. The checkpoint and durable settlement
commit together under the inbox lock. The acknowledgement callback verifies
the committed receipt and never writes it a second time; raw Applied
settlement cannot bypass the engine checkpoint.

The PostgreSQL fixture runs the existing engine with two connections, a
deterministic stub model and no callable tools. It covers succession after
claim, failure between checkpoint and settlement writes with one-time
application after reconnect, mismatched text, and isolation from FollowUp
and Inject. The default runtime and authorization remain unchanged.
