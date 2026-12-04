# External tool-result spill reservations (v1)

Optional PostgreSQL accounting for a future object-backed spill adapter. This
stage does not wire it into Agent, install tables on startup, or change the
existing PostgreSQL/SQLite spill stores. Provision the tables explicitly from
`crates/adapters-postgres/sql/spill_reservations_v1.sql` in a test database.

The host binds the already authorized tenant, project and account, the stable
object namespace, and a byte budget. The namespace is a host configuration
identity for one immutable bucket/prefix, not a credential or endpoint. Never
map the same identity to a different bucket. The ledger's quota is shared
across sessions of the scope; it is not coordinated with the older
database-backed body store. A live scope must select one backend and needs a
separate migration plan before switching.

| Step | Durable effect | Readability |
| --- | --- | --- |
| Reserve (scope, session, spill, byte count, SHA-256) | Atomically charges one entry and its UTF-8 bytes, including pending reservations | Pending object is invisible |
| Prepare immutable object | Write only if absent; accept retry only on matching bytes | Still invisible, even if upload succeeded and response was lost |
| Confirm | Trusted host supplies bytes verified for the exact key; a mismatched namespace, scope, size or hash cannot confirm it | Object may be opened only through a confirmed receipt and after readback verifies its size and hash |
| Append the session reference | Existing session journal append remains the authority for an active reference | No model or tool access until its existing session and active-reference gates also pass |

Retry the same identity with the same content after losing the upload or SQL
response. Never substitute content or resume with a different namespace or
budget. No timeout releases a pending reservation, because the object may
exist. If the body is no longer available, or journal append never succeeds,
capacity remains charged. An operator reconciliation and deletion protocol
would be a separate design; this version provides neither automatic cleanup
nor an administrative permission bypass.

The real PostgreSQL fixture verifies two independent connections racing for
the last bytes, pending visibility on reconnect, quota accounting for both
states and empty bodies, mismatched content of equal length, and scope and
namespace isolation. The fixture does not upload to an object store; a
composed host adapter still needs cross-system fault-injection tests.

## Opt-in composition

`agistack-adapters-external-spill` implements `SpillStorePort` for a single
host-authorized session. It constructs the ledger and object path from the
same scope. It does **not** create a bucket or credentials, select a namespace,
register Agent tools, or replace any default implementation. The host
must still provide the existing journal, active-reference and authorization
checks. A confirmed receipt is not itself a grant to retrieve the object.

Pending objects cannot be read through the port. If SQL confirmation fails,
reserve/PUT/confirm can retry deterministically. If journal append fails, the
confirmed object stays charged and unreferenced; the active surface is unchanged.
Missing or modified confirmed bytes fail closed rather than being recreated or
overwritten. The real combined fixture covers those transitions without
using an application database, bucket, or user account.
