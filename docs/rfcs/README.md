# AGI Stack Architecture RFCs

This directory holds architecture RFCs for AGI Stack. RFCs use a four-digit, zero-padded monotonic sequence (`0001-...`, `0002-...`).

## Index

| RFC | Title | Status | Implementation Gate |
| :--- | :--- | :--- | :--- |
| [0001](./0001-cloud-multi-replica-plugin-persistence-and-sync.md) | Cloud / Kubernetes Multi-Replica Plugin Persistence & State Sync | **Accepted** (Phase 1A merged in `#259`) | Phase 1A (`storage-s3` immutable plugin artifact store) merged (`afe40ffb5`); Phase 1B (`storage-pg` schema, advisory `0016`) gated on SaaS Admin Portal source & final migration sequence; Phases 2–5 continue independently per existing plan |
| [0002](./0002-cloud-multi-replica-agent-workspace-sync.md) | Cloud / Kubernetes Multi-Replica Agent Workspace Continuity & Failover Recovery (CubeSandbox Provider-Native) | **Accepted (`v1.0`, supersedes W2)** | Stage 1 (Docs RFC PR) in progress; Stage 2 (`sandbox-provider` & `agistack.cloud-sandbox` capability adaptation, zero PG migrations) starts after Stage 1 merge; Stage 3 (`storage-pg` workspace authority, unassigned `0017+`) gated on Stage 2 + SaaS/Phase 1B migration sequence |

## PostgreSQL Migration Slot Coordination

All `crates/storage-pg/migrations/` entries are allocated **serially** by coordinator assignment to avoid colliding migration prefixes across parallel streams:

| Migration Slot | Owner / Stream | Status | Notes |
| :--- | :--- | :--- | :--- |
| `0001` .. `0013` | Merged on `origin/main` (`53cf498ea`) | **Committed** | Latest merged migration: `0013_cloud_multi_replica_state.sql` |
| `0014` | SaaS Admin Portal (`feature/saas-admin-portal`, unpushed local commit `7770bb7`) | **Occupied (Local Cloud Session)** | `0014_saas_admin_governance.sql` — MUST NOT be reused or preempted |
| `0015` | SaaS Admin Portal (`feature/saas-admin-portal`, unpushed local commit `7770bb7`) | **Occupied (Local Cloud Session)** | `0015_external_resources.sql` (further uncommitted SaaS work in progress) — MUST NOT be reused or preempted |
| `0016` (Tentative) | RFC 0001 Phase 1B (`cloud_plugin_registry`) | **Advisory Reservation Only** | Reserved only as a tentative suggestion; Phase 1B will NOT start until SaaS source, final migration sequence, and latest schema are visible and confirmed |
| `0017+` (Future) | RFC 0002 Stage 3 (`cloud_agent_workspaces`, CubeSandbox-native metadata & leases) | **Unassigned** | Independent of RFC 0001 plugin tables; assigned only after SaaS `0014`/`0015` and RFC 0001 Phase 1B (`0016`) slots are confirmed and Stage 2 is merged |

## Cross-Stream Delivery Sequencing

```mermaid
flowchart LR
    M0["origin/main @ 53cf498ea (#258, #259, #256 merged)"] --> P253["In-flight PR #253 (Bot v0.4.0)"]
    M0 --> P254["In-flight PR #254 (OpenSky)"]
    M0 --> P260["In-flight PR #260 (Desktop Signing)"]

    M0 -.->|"Wait for SaaS 0014/0015 + confirm PG slot (tentative 0016+)"| R1B["RFC 0001 Phase 1B: storage-pg Plugin Registry"]
    R1B --> R2["RFC 0001 Phase 2: PluginManager PG+S3 Control Plane"]
    R2 --> R3["RFC 0001 Phase 3: ReplicaSyncWorker + Strict /ready"]
    R3 --> R4["RFC 0001 Phase 4: API DTO + Web Sync UI"]
    R4 --> R5["RFC 0001 Phase 5: Operator DeclarativeOnly + E2E"]

    M0 --> W1["RFC 0002 Stage 1: Docs RFC PR (CubeSandbox-Native)"]
    W1 -->|"Wait for Stage 1 merge"| W2["RFC 0002 Stage 2: sandbox-provider + cloud-sandbox Adaptation (No PG Migration)"]
    W2 -.->|"Wait for Stage 2 + SaaS/0016 slots (0017+)"| W3["RFC 0002 Stage 3: PG Workspace Authority + Single-Writer Leases"]
    W3 --> W4["RFC 0002 Stage 4: Host Handoff + Tool Convergence"]
    P254 -.-> W4
    W4 --> W5["RFC 0002 Stage 5: SaaS/API Visibility + Operator Defaults + Verification"]
```
