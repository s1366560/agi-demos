# AGI Stack Kubernetes Operator Guide

The AGI Stack Kubernetes Operator (`agistack-operator`) provides declarative Day-1 and Day-2 lifecycle management for stateless, multi-replica `agistack-host --profile cloud` clusters on Kubernetes.

## Architecture

- **Stateless Multi-Replica Host (`agistack-host --profile cloud`)**:
  - Every pod mounts an ephemeral `emptyDir` for `--data-dir` and `--workspace` and shares state exclusively via PostgreSQL (`identity`, encrypted `plugin_encrypted_secrets`, `client_asset_tickets`, `client_ui_leases`, knowledge graph `graph_entities`/`graph_edges`, sessions, and `LISTEN`/`NOTIFY` device tunnel relay) and S3-compatible object storage.
  - No sticky sessions are required behind Kubernetes Services, Ingress, ALB, or Gateway API.
  - `GET /health` serves zero-I/O liveness checks; `GET /ready` gates on graceful drain state, default plugin bootstrap completion, and PostgreSQL connectivity; internal Prometheus metrics run on an isolated port (`--metrics-bind 0.0.0.0:9090`) that is never exposed by Ingress.
- **Rust `kube-rs` Operator (`apps/operator`)**:
  - Manages three namespaced CRDs under `agistack.io/v1alpha1`:
    - `AgiStackCluster` (`agic`): Reconciles Deployment, ClusterIP Service (`8000` + `9090`), Ingress (`8000` only), HorizontalPodAutoscaler, PodDisruptionBudget, NetworkPolicy, ServiceMonitor, serialized migration Jobs, and scheduled backup retention.
    - `AgiStackBackup` (`agib`): Runs `agistack-operator backup-exec` inside a `batch/v1 Job` (`pg_dump --format=custom --no-owner --no-privileges`, S3 artifact copy, SHA-256 checksums, one-way `vaultKeyFingerprint`, and `manifest.json`), with finalizer-managed S3 cleanup for retention-pruned backups.
    - `AgiStackRestore` (`agir`): Validates manifest checksums and `vaultKeyFingerprint`, acquires a mutual-exclusion maintenance lock on the target `AgiStackCluster`, quiesces HPA and scales replicas to `0`, restores PostgreSQL (filtering `EXTENSION` TOC lines for managed non-superuser databases) and S3 artifacts, runs post-restore migrations, and resumes serving only after readiness checks pass.
  - Supports active-passive HA via `coordination.k8s.io/v1 Lease` leader election and exposes `:8081/healthz` (process liveness), `:8081/readyz` (200 for healthy leader and standby replicas so HA rollouts, PDBs, and Prometheus scraping work cleanly; 503 during shutdown or lease loss), `:8081/leaderz` (200 strictly on the active leader replica; 503 on standby or during shutdown), and `:8081/metrics`.

## Installing the Operator via Helm

Install the thin Helm chart (`charts/agistack-operator/`), which ships CRDs under `crds/`, least-privilege RBAC, hardened non-root Deployment defaults (`uid/gid 10001`, `allowPrivilegeEscalation: false`, `capabilities.drop: ["ALL"]`, `seccompProfile: RuntimeDefault`), Service, and optional PDB and ServiceMonitor.

### Cluster-Wide Mode (Default)

Watches `agistack.io/v1alpha1` resources across all namespaces using a `ClusterRole`/`ClusterRoleBinding` plus a release-namespace `Role`/`RoleBinding` for `coordination.k8s.io/leases` (`get`, `create`, `update`, emitted when `leaderElection.enabled=true`):

```bash
helm upgrade --install agistack-operator charts/agistack-operator \
  --namespace agistack-system \
  --create-namespace \
  --set replicaCount=2 \
  --set pdb.enabled=true
```

### Single-Namespace Watch Mode

Restricts controller RBAC to a single namespace (`Role`/`RoleBinding` in `watchNamespace`) with no `ClusterRole` created:

```bash
helm upgrade --install agistack-operator charts/agistack-operator \
  --namespace agistack-system \
  --create-namespace \
  --set watchNamespace=agistack-prod
```

Verify rollout, readiness, active leadership, and metrics:

```bash
kubectl -n agistack-system rollout status deployment/agistack-operator
kubectl -n agistack-system port-forward svc/agistack-operator 8081:8081
curl -s http://127.0.0.1:8081/healthz
curl -s http://127.0.0.1:8081/readyz
curl -s http://127.0.0.1:8081/leaderz
curl -s http://127.0.0.1:8081/metrics
```

## Deploying an `AgiStackCluster`

### Production (External PostgreSQL, S3, and CubeSandbox)

1. Pre-create the required Secrets in the target namespace (`agistack-prod-auth`, `agistack-prod-postgres`, `agistack-prod-s3`, `agistack-prod-backup-s3`, `agistack-prod-llm`, `agistack-prod-sandbox`).
   - `vaultMasterKey` must be a non-zero 32-byte key encoded as 64 hex characters or base64 (for example, `openssl rand -hex 32`). Store a secure offline copy: encrypted plugin credentials cannot be decrypted without this key.
   - `secretKey` must be a strong random signing secret (at least 32 characters).
2. Customize and apply [cluster-production.yaml](../deploy/examples/cluster-production.yaml):

```bash
kubectl create namespace agistack
kubectl apply -n agistack -f deploy/examples/cluster-production.yaml
kubectl -n agistack get agic -w
```

### Local Evaluation (Kind / Minikube)

Use the development-only single-node PostgreSQL 16 + MinIO stack ([dev-backing-services.yaml](../deploy/examples/dev-backing-services.yaml)) with [cluster-dev.yaml](../deploy/examples/cluster-dev.yaml):

```bash
kubectl create namespace agistack-dev
kubectl apply -n agistack-dev -f deploy/examples/dev-backing-services.yaml
kubectl apply -n agistack-dev -f deploy/examples/cluster-dev.yaml
kubectl -n agistack-dev get agic -w
```

To run the automated end-to-end Kind walkthrough (requires Docker, Kind, Helm, kubectl, curl, and jq):

```bash
./scripts/test-k8s-kind.sh
```

## Controlled Upgrades

Updating `spec.image` triggers the operator upgrade state machine:

1. `PreUpgradeBackup` (when `spec.upgrade.backupBeforeUpgrade: true`): spawns an `AgiStackBackup` CR and blocks rollout until it succeeds.
2. `Migrating` (when `spec.upgrade.runMigrationJob: true`): runs a serialized `agistack-host migrate` Job against PostgreSQL using the target image while existing pods continue serving.
3. `RollingOut` and `Verifying`: updates the Deployment image (`maxUnavailable: 0`, `maxSurge: 1`) with `AGISTACK_SKIP_AUTO_MIGRATE=1` and decoupled `preDrainSeconds` + `preStop` draining so kube-proxy removes terminating pods before WebSockets close.
4. Returns to `upgradePhase: Idle` and updates `status.currentImage` once all updated replicas pass `/ready`.

If a migration Job fails, the Deployment remains untouched on the previous image. If rollout exceeds `spec.upgrade.progressDeadlineSeconds`, set `spec.upgrade.autoRollbackOnRolloutFailure: true` to revert the Deployment image automatically, or update `spec.image` to a fixed release to retry.

## Scheduled and Ad-Hoc Backups

- **Scheduled Backups**: Configure `spec.backup.schedule` using standard 5-field Kubernetes cron syntax (for example, `"0 2 * * *"`). The cluster controller creates owned `AgiStackBackup` CRs with `deleteRemoteOnDelete: true` and prunes completed scheduled backups exceeding `retention.maxBackups` or `retention.maxAgeDays`.
- **Ad-Hoc Backups**: Apply [backup-adhoc.yaml](../deploy/examples/backup-adhoc.yaml):

```bash
kubectl apply -n agistack -f deploy/examples/backup-adhoc.yaml
kubectl -n agistack get agib -w
```

- **Streaming Transfer Limits**: `backup-exec` and `restore-exec` stream PostgreSQL dumps to/from S3 via bounded multipart transfers (`AGISTACK_BACKUP_MAX_DUMP_BYTES`, default `8 GiB`) and enforce symmetric per-object caps (`AGISTACK_BACKUP_MAX_OBJECT_BYTES`, default `512 MiB`) before publishing `manifest.json`, preventing unrestorable backups from succeeding or triggering retention cleanup of older restorable backups.

Note: Optional external Neo4j graph databases are not backed up by `AgiStackBackup`; back up Neo4j out of band with native Neo4j/AuraDB tooling.

## Safe Quiesced Restore and Disaster Recovery

Apply [restore.yaml](../deploy/examples/restore.yaml) to restore from an existing `AgiStackBackup` CR:

```bash
kubectl apply -n agistack -f deploy/examples/restore.yaml
kubectl -n agistack get agir -w
```

The restore state machine enforces safety invariants:

- **Mutual Exclusion**: Waits in `Pending` if an upgrade is active, and blocks new upgrades while `status.maintenanceOwner` is set.
- **Pre-Mutation Validation**: Runs `agistack-operator restore-exec --validate-only` before scaling pods down to verify every SHA-256 checksum and confirm `vaultKeyFingerprint` matches the target cluster's `AGISTACK_VAULT_MASTER_KEY` (override only intentionally with `ignoreVaultKeyMismatch: true`).
- **Quiesce Before Mutate**: When `suspendClusterDuringRestore: true` (default), pauses HPA and scales the Deployment to `0` until `readyReplicas == 0` before running `pg_restore` and S3 artifact restore. When a PostgreSQL 17+ backup runner client restores a compatible backup into a PostgreSQL 16 (or older) server, `restore-exec` detects the client and target `server_version_num` and streams TOC-filtered SQL through `psql -v ON_ERROR_STOP=1`, stripping only the single generated `SET transaction_timeout = 0;` statement in the `pg_restore` session preamble and passing all post-preamble DDL, multiline metadata, function bodies, `COPY` rows, and `\restrict`/`\unrestrict` guards through untouched. This is not general major-version SQL downgrading: any server-incompatible DDL or runtime error still fails closed and keeps the cluster in `Maintenance`.
- **Safe S3 Merge Default**: `purgeS3PrefixBeforeRestore` defaults to `false` (upsert/merge). Setting `true` is rejected unless `spec.storage.s3.keyPrefix` is non-empty and strictly disjoint from the backup destination prefix.
- **Cross-Cluster Disaster Recovery**: Omit `spec.backupRef` and set `spec.externalSource` (`destination` + `manifestKey`) to restore directly from S3 into a newly provisioned cluster.

## Recovering from a Failed Restore (`forceResumeToken`)

If a restore fails during `Restoring` or `PostRestoreMigrate`, the database or S3 prefix may be in a partially restored state. Deleting the failed `AgiStackRestore` CR intentionally does **not** automatically unquiesce the cluster; the cluster remains safely at `replicas: 0` with `status.phase: Maintenance` to prevent split-brain writes.

You have two recovery paths:

1. **Retry with another restore**: Create a new `AgiStackRestore` CR targeting the same cluster (for example, pointing at an earlier backup). The new restore automatically preempts the failed `maintenanceOwner` while keeping the cluster quiesced.
2. **Resume after manual repair**: After repairing PostgreSQL/S3 manually, set a fresh unique token on `spec.maintenance.forceResumeToken` (no manual `/status` edits required):

```bash
kubectl -n agistack patch agistackcluster agistack-prod --type=merge \
  -p '{"spec":{"maintenance":{"paused":false,"forceResumeToken":"resume-2026-12-22-01"}}}'
```

The cluster controller records the token in `status.acknowledgedResumeToken`, clears `status.maintenanceOwner`, restores HPA/replicas, and resumes normal reconciliation.

## HPA, NetworkPolicy, and Prometheus Metrics

- **HPA Compatibility**: When `spec.autoscaling.enabled: true`, the operator omits `spec.replicas` from Deployment Server-Side Apply patches (except during quiesced maintenance), preventing SSA/HPA fights. Configure optional `targetActiveWsPerPod` when Prometheus Adapter exposes `agistack_active_ws_connections`.
- **Host Metrics (`:9090/metrics`)**: Exposes `agistack_up`, `agistack_ready`, `agistack_active_ws_connections`, `agistack_active_sse_connections`, `agistack_http_requests_total`, `agistack_active_plugins`, and `agistack_uptime_seconds`. Enable `spec.monitoring.serviceMonitor.enabled: true` for Prometheus Operator discovery.
- **Operator Metrics (`:8081/metrics`)**: Exposes `agistack_operator_reconciles_total`, `agistack_operator_reconcile_errors_total`, `agistack_operator_leader`, and `agistack_operator_uptime_seconds`.
- **NetworkPolicy**: Set `spec.networkPolicy.enabled: true`. Default `egressMode: RestrictedPublicHttps` allows DNS (53) and public HTTPS (443) while blocking RFC 1918 ranges, link-local ranges, and cloud IMDS (`169.254.169.254/32`), plus any explicit `extraEgressRules` (for PostgreSQL, S3/MinIO, or CubeSandbox). Use `egressMode: DenyAllExceptExtra` for air-gapped clusters.

## Air-Gapped Seed Plugins

By default, fresh pods bootstrap signed plugins before `GET /ready` returns `200` (paired with a 180-second `startupProbe`). For air-gapped or deterministic multi-replica clusters without outbound internet access:

1. Package verified `.agipkg` seed files into a container image at `/seed-plugins/` (or a `ReadOnlyMany` PVC).
2. Configure `spec.plugins.seedImage` (or `spec.plugins.seedVolumeClaimName`, mutually exclusive) on `AgiStackCluster`.
3. Optionally set `spec.plugins.disableExternalPlugins: true` and `spec.networkPolicy.egressMode: DenyAllExceptExtra`.

The operator mounts the seed directory read-only at `/var/lib/agistack/seed-plugins` and sets `AGISTACK_SEED_PLUGINS_DIR` so every replica boots deterministically from identical verified packages.

## Developer Validation Commands

```bash
make build-operator   # Build agistack-operator binary
make generate-crds    # Regenerate charts/agistack-operator/crds/*.yaml from Rust CRDs
make test-k8s         # Run byte-for-byte CRD parity, example validation, chart checks, and helm lint/template matrix
```
