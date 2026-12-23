# AGI Stack Architecture RFCs

This directory holds architecture RFCs for AGI Stack. RFCs use a four-digit, zero-padded monotonic sequence (`0001-...`, `0002-...`).

## Index

| RFC | Title | Status | Implementation Gate |
| :--- | :--- | :--- | :--- |
| [0001](./0001-cloud-multi-replica-plugin-persistence-and-sync.md) | Cloud / Kubernetes Multi-Replica Plugin Persistence & State Sync | **Accepted** (Revised per 6 user decisions) | Phase 1A (`storage-s3` immutable artifact store) unlocked; Phase 1B (`storage-pg` schema) gated on migration slot allocation with SaaS Admin Portal; Phases 2–5 gated on `#253`/`#254`/`#256` merge order |
| [0002](./0002-cloud-multi-replica-agent-workspace-sync.md) | Cloud / Kubernetes Multi-Replica Agent Workspace Continuity & Failover Recovery | **Draft (Pending Review)** | No product implementation until RFC 0002 is reviewed and approved |

## PostgreSQL Migration Slot Coordination

All `crates/storage-pg/migrations/` entries are allocated **serially** by coordinator assignment to avoid colliding migration prefixes across parallel streams:

| Migration Slot | Owner / Stream | Status | Notes |
| :--- | :--- | :--- | :--- |
| `0001` .. `0013` | Merged on `origin/main` (`7a118201`) | **Committed** | Latest merged migration: `0013_cloud_multi_replica_state.sql` |
| `0014` | SaaS Admin Portal (`feature/saas-admin-portal`, unpushed local commit `7770bb7`) | **Occupied (Local Cloud Session)** | `0014_saas_admin_governance.sql` — MUST NOT be reused or preempted |
| `0015` | SaaS Admin Portal (`feature/saas-admin-portal`, unpushed local commit `7770bb7`) | **Occupied (Local Cloud Session)** | `0015_external_resources.sql` (further uncommitted SaaS work in progress) — MUST NOT be reused or preempted |
| `0016` (Tentative) | RFC 0001 Phase 1B (`cloud_plugin_registry`) | **Advisory Reservation Only** | Reserved only as a tentative suggestion; Phase 1B will NOT start until SaaS source, final migration sequence, and latest schema are visible and confirmed |
| `0017+` (Future) | RFC 0002 (`cloud_agent_workspaces`, post-review) | **Unassigned** | RFC 0002 workspace tables stay separate from plugin registry tables and will receive their own migration slot after RFC 0002 approval |

## Cross-Stream Delivery Sequencing

```mermaid
flowchart LR
    M257["origin/main @ 7a118201 (#257 merged)"] --> P253["In-flight PR #253 (Bot v0.4.0)"]
    P253 --> P254["In-flight PR #254 (OpenSky)"]
    P254 --> P256["In-flight PR #256 (Schema 2.2 Process Worker)"]

    M257 --> R0["PR-RFC: docs/rfcs/ 0001 + 0002"]
    M257 --> R1A["PR-Phase 1A: storage-s3 Immutable Plugin Artifacts + Retry"]
    R0 -.->|"Wait for SaaS 0014/0015 + confirm PG slot (tentative 0016+)"| R1B["PR-Phase 1B: storage-pg Plugin Registry Migration + Store"]
    R1A --> R2["PR-Phase 2: PluginManager PG+S3 Control Plane"]
    R1B --> R2
    P256 --> R2
    R2 --> R3["PR-Phase 3: ReplicaSyncWorker + Catch-up + Strict /ready"]
    R3 --> R4["PR-Phase 4: API DTO + Web Sync UI"]
    R4 --> R5["PR-Phase 5: Operator DeclarativeOnly + Restore Cleanup + Kind E2E"]

    R0 -.->|"User/Coordinator approves RFC 0002"| W1["RFC 0002 W-Phase 1..5: Cloud Agent Workspace Sync"]
```
