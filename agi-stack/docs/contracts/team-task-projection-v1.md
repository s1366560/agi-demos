# Session-owned TeamTask projection (v1)

The existing `team_task_updated` Session event wire format is unchanged. This
stage gives trusted readers a deterministic, portable reference projection
of an already authorized session's own task events. It does not register an
Agent tool, route, write API, signed page, or grant.

- A task starts Pending at revision 1. A compare-and-set names the last
  observed revision and accepts exactly its successor. A stale or malformed
  update leaves the projection unchanged.
- Prerequisites must already exist, be distinct and live, and form an acyclic
  graph. Only Pending tasks with completed predecessors are ready. InProgress
  and Completed states require those predecessors to be complete. Requeue is
  explicit from InProgress to Pending, and a Completed task is not reopened.
- Deleted is terminal. Live dependents prevent deletion of a prerequisite.
  Tombstones are hidden from the live list but retained in the bounded board
  to prevent task ID and revision reuse. Any write scope string is descriptive
  metadata, not permission to access or modify a resource.
- A fork's inherited journal prefix is excluded. The inherited count must
  match the last fork seed marker; a restore without matching metadata fails
  closed rather than displaying a parent's tasks as owned by its child.
- A malformed task history invalidates this optional projection only. It
  does not erase audit events, modify backward-compatible event loading, or
  insert tasks into the model-visible SessionSurface.

A real writer must use the existing host task authorization and atomically
pair the check with a durable journal append to prevent competing writers;
the in-memory compare-and-set is not a cross-process reservation. A future
signed UI must obtain its view through the same session/project ACL. This
stage does not launch children, infer a tenant-wide board, or verify UI
mounting.

## Durable compare-and-append

The host may explicitly use `commit_team_task` with an already authorized
session journal that provides atomic tail compare-and-append. The helper
replays the owned task board from the same journal prefix, checks the exact
task revision and dependencies, then appends the next immutable event. Both
writes based on the same stale tail cannot commit; a writer that arrived
later must reread/validate separately. No task-side table becomes another
authority.

If the append response is ambiguous, the helper only reads back. It returns
the original sequence only for the same session-owned task ID, revision,
exact snapshot and generation. A different update or generation conflicts;
an unverified failure stays a failure. Retrying a historical revision never
applies it again or restores a deleted task. The retry timestamp does not
replace the original event time. The helper expects host-verified fork
metadata, no new grants, and does not register a route or publish to a UI.

## Opt-in native read view

`PgSessionSurfaceStore::read_team_task_view` reads the authoritative head
and its complete bounded journal in one read-only PostgreSQL snapshot.
It returns a separately identified `session-journal-v1` view with revision,
subject, status, dependencies and readiness, without raw event payloads,
internal owner IDs or descriptive write scopes. Missing journals, forks
requiring proof, and over-limit journals are distinct from an empty board.
An incomplete or inconsistent journal fails closed; ordinary paged replay
is not a valid input. Current read limits are 10,000 events and 4 MiB per
journal/prefix.

The caller must authorize the scope and exact session independently before
using this view. A child also needs an authorized parent and a verified
durable fork descriptor; the adapter checks that the inherited prefix
actually matches the parent's journal in the same snapshot and ends at a
closed boundary. Deriving the child board still excludes that prefix. The
adapter does not establish ownership, reveal a parent board, or infer
authorization from matching bytes. This does not mount a signed route, or
route any legacy plan or default Agent to the opt-in journal schema.
