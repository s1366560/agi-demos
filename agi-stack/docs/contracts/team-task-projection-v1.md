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
